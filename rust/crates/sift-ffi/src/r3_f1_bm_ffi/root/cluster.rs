//! Format 1 zone clustering & key_cut advice (`src/col/f1/cluster.c` cutover).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::{SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::r3_f1_bm_ffi::abi::{SIFT_COLK_SCALAR, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::root::{SiftClusterZoneC, SiftLeafClustC};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;
use crate::r3_f1_bm_ffi::{check_host_st, invalid_err};

/// GUC variable `sift.cluster_advice`.
#[unsafe(no_mangle)]
pub static sift_cluster_advice: AtomicBool = AtomicBool::new(true);

unsafe extern "C" {
    fn sift_r3_clust_leaf_clustering(
        za: *mut SiftClusterZoneC,
        n: i64,
        nbad: i64,
        width: f64,
        out: *mut SiftLeafClustC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_clust_emit_row(
        rsi: *mut c_void,
        index: *mut c_void,
        c: c_int,
        def: *const SiftColDef,
        units: i64,
        lc: *const SiftLeafClustC,
        scored: bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_clust_dir_read(
        index: *mut c_void,
        out_snap: *mut *mut c_void,
        out_segs: *mut *const SiftSegEntry,
        out_n: *mut c_int,
        out_schema: *mut *const SiftColSchema,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_clust_stat_distinct(
        index: *mut c_void,
        attno: i16,
        out_found: *mut bool,
        out_nd: *mut f64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_clust_key_cut_setup(
        index: *mut c_void,
        out_skip: *mut bool,
        out_cx: *mut *mut HostMemCtx,
        out_schema: *mut *const SiftColSchema,
        out_cand_mask: *mut bool,
        out_snap: *mut *mut c_void,
        out_segs: *mut *const SiftSegEntry,
        out_nsegs: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_clust_key_cut_finish(
        index: *mut c_void,
        cx: *mut HostMemCtx,
        snap: *mut c_void,
        key_attno: i16,
        out_name: *mut *mut c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
}

fn leaf_clustering_impl(
    segs: &[*mut SiftColSegmentC],
    c: c_int,
    units: i64,
    width: f64,
) -> Result<SiftLeafClustC, SiftError> {
    let mut za: Vec<SiftClusterZoneC> = Vec::with_capacity(units.max(0) as usize);
    let mut nbad: i64 = 0;
    for &seg in segs {
        // SAFETY: `seg` is a valid open `SiftColSegmentC`.
        let nsb = unsafe { (*seg).nsb };
        // SAFETY: `sbdir` has `nsb` entries.
        let sbdir = unsafe { (*seg).sbdir };
        for u in 0..nsb {
            let mut z = SiftCZoneC::default();
            crate::guard::host_try(|eb_z| {
                // SAFETY: `seg` is valid and `u < nsb`.
                unsafe { sift_rs_cseg_zone(seg, c, u, &mut z, eb_z) }
            })?;
            if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
                nbad += 1;
            } else if z.nnull < z.nvals {
                // SAFETY: `u < nsb`.
                let id = unsafe { (*sbdir.add(u as usize)).id };
                za.push(SiftClusterZoneC {
                    order: u64::from(id),
                    lo: z.min as f64,
                    hi: z.max as f64,
                });
            }
        }
    }
    let mut out = SiftLeafClustC::default();
    crate::guard::host_try(|eb| {
        // SAFETY: `za` buffer is valid for `za.len()` items.
        unsafe {
            sift_r3_clust_leaf_clustering(
                za.as_mut_ptr(),
                za.len() as i64,
                nbad,
                width,
                &mut out,
                eb,
            )
        }
    })?;
    Ok(out)
}

fn leaf_rows_per_value_impl(index: *mut c_void, attno: i16, rows: f64) -> Result<f64, SiftError> {
    let mut found = false;
    let mut nd = 0.0f64;
    crate::guard::host_try(|eb| {
        // SAFETY: `index` is valid.
        unsafe { sift_r3_clust_stat_distinct(index, attno, &mut found, &mut nd, eb) }
    })?;
    if !found {
        return Ok(0.0);
    }
    if nd < 0.0 {
        nd = -nd * rows;
    }
    Ok(if nd > 0.0 { rows / nd } else { 0.0 })
}

fn verdict_is_scattered(v: *const c_char) -> bool {
    if v.is_null() {
        return false;
    }
    // SAFETY: `verdict` is a static NUL-terminated string from `sift_col_leaf_clustering`.
    unsafe { CStr::from_ptr(v) }.to_bytes() == b"scattered"
}

/// # Safety
/// `segs_ptr`, `point_out`, `ok_out`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_zone_point(
    segs_ptr: *const *mut SiftColSegmentC,
    nseg: c_int,
    c: c_int,
    units: i64,
    point_out: *mut f64,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: caller guarantees `segs_ptr` holds `nseg as usize` readable elements when non-null.
        let segs = unsafe { crate::guard::opt_slice(segs_ptr, nseg as usize) };
        let lc = leaf_clustering_impl(segs, c, units, 0.01)?;
        if lc.has_range {
            // SAFETY: `point_out` and `ok_out` are non-null.
            unsafe {
                *point_out = lc.point;
                *ok_out = true;
            }
        } else {
            // SAFETY: `ok_out` is non-null.
            unsafe { *ok_out = false };
        }
        Ok(())
    })
}

/// # Safety
/// `index`, `rsi`, `cur_mcxt`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_f1_clustering(
    index: *mut c_void,
    rsi: *mut c_void,
    cur_mcxt: *mut HostMemCtx,
    width_pct: f64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let width = width_pct / 100.0;
        if !(0.0..=1.0).contains(&width) {
            return Err(invalid_err("width_pct must be between 0 and 100"));
        }
        let mut snap: *mut c_void = ptr::null_mut();
        let mut entries_ptr: *const SiftSegEntry = ptr::null();
        let mut nentries: c_int = 0;
        let mut sc_ptr: *const SiftColSchema = ptr::null();
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe {
                sift_r3_clust_dir_read(
                    index,
                    &mut snap,
                    &mut entries_ptr,
                    &mut nentries,
                    &mut sc_ptr,
                    heb,
                )
            }
        })?;

        let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
        let res: Result<(), SiftError> = (|| {
            // SAFETY: caller guarantees `entries_ptr` holds `nentries as usize` readable elements when non-null.
            let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
            let mut units: i64 = 0;
            for e in entries {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    // SAFETY: `index`, `e`, `cur_mcxt` are valid.
                    let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cur_mcxt)? };
                    // SAFETY: `seg` is valid.
                    units += i64::from(unsafe { (*seg).nsb });
                    open_segs.push(seg);
                }
            }
            // SAFETY: `sc_ptr` is valid.
            let sc = unsafe { &*sc_ptr };
            let ncols = sc.ncols as usize;
            for c in 0..ncols {
                // SAFETY: `c < ncols`.
                let def = unsafe { &*sc.cols.add(c) };
                let scored = def.store == SIFT_COLS_INT
                    && def.kind == SIFT_COLK_SCALAR
                    && def.lane == 0
                    && units > 0;
                let lc = if scored {
                    leaf_clustering_impl(&open_segs, c as c_int, units, width)?
                } else {
                    SiftLeafClustC::default()
                };
                crate::guard::host_try(|heb_e| {
                    // SAFETY: `rsi`, `index`, `def`, `lc` are valid.
                    unsafe {
                        sift_r3_clust_emit_row(
                            rsi,
                            index,
                            c as c_int,
                            def as *const SiftColDef,
                            units,
                            &lc,
                            scored,
                            heb_e,
                        )
                    }
                })?;
            }
            Ok(())
        })();

        for seg in open_segs {
            // SAFETY: `seg` was opened by `cseg_open_impl`.
            let _ = unsafe { cseg_close_impl(seg) };
        }
        if !snap.is_null() {
            // SAFETY: `snap` was returned by `sift_r3_clust_dir_read`.
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        res
    })
}

/// # Safety
/// `index`, `out_name`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_cut_note(
    index: *mut c_void,
    out_name: *mut *mut c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: `out_name` is non-null.
        unsafe { *out_name = ptr::null_mut() };
        if !sift_cluster_advice.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut skip = false;
        let mut cx: *mut HostMemCtx = ptr::null_mut();
        let mut sc_ptr: *const SiftColSchema = ptr::null();
        let mut cand_mask = [false; crate::r3_f1_bm_ffi::abi::SIFT_COL_MAX_COLS];
        let mut snap: *mut c_void = ptr::null_mut();
        let mut entries_ptr: *const SiftSegEntry = ptr::null();
        let mut nentries: c_int = 0;
        crate::guard::host_try(|heb| {
            // SAFETY: `index` is valid.
            unsafe {
                sift_r3_clust_key_cut_setup(
                    index,
                    &mut skip,
                    &mut cx,
                    &mut sc_ptr,
                    cand_mask.as_mut_ptr(),
                    &mut snap,
                    &mut entries_ptr,
                    &mut nentries,
                    heb,
                )
            }
        })?;
        if skip {
            return Ok(());
        }

        let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
        let mut key_attno: i16 = 0;
        let body_res: Result<(), SiftError> = (|| {
            // SAFETY: caller guarantees `entries_ptr` holds `nentries as usize` readable elements when non-null.
            let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
            let mut units: i64 = 0;
            let mut rows: f64 = 0.0;
            for e in entries {
                if e.kind == SIFT_SEG_IMMUTABLE {
                    // SAFETY: `index`, `e`, `cx` are valid.
                    let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                    // SAFETY: `seg` is valid.
                    units += i64::from(unsafe { (*seg).nsb });
                    rows += e.ndocs as f64;
                    open_segs.push(seg);
                }
            }
            if units < 16 {
                return Ok(());
            }
            // SAFETY: `sc_ptr` is valid.
            let sc = unsafe { &*sc_ptr };
            let ncols = sc.ncols as usize;
            let mut key: i32 = -1;
            let mut best_point: f64 = 0.0;

            for (c, &is_cand) in cand_mask.iter().enumerate().take(ncols) {
                // SAFETY: `c < ncols`.
                let def = unsafe { &*sc.cols.add(c) };
                if def.store != SIFT_COLS_INT
                    || def.kind != SIFT_COLK_SCALAR
                    || def.lane != 0
                    || !is_cand
                {
                    continue;
                }
                let lc = leaf_clustering_impl(&open_segs, c as c_int, units, 0.01)?;
                if lc.has_range && verdict_is_scattered(lc.verdict) && lc.point > best_point {
                    let rpv = leaf_rows_per_value_impl(index, def.attno, rows)?;
                    if rpv == 0.0 || rpv >= 2.0 {
                        key = c as i32;
                        best_point = lc.point;
                    }
                }
            }
            if key >= 0 {
                let mut competing = false;
                for c in 0..ncols {
                    if c as i32 == key {
                        continue;
                    }
                    // SAFETY: `c < ncols`.
                    let def = unsafe { &*sc.cols.add(c) };
                    if def.store != SIFT_COLS_INT || def.kind != SIFT_COLK_SCALAR || def.lane != 0 {
                        continue;
                    }
                    let lc = leaf_clustering_impl(&open_segs, c as c_int, units, 0.01)?;
                    if lc.has_range && !verdict_is_scattered(lc.verdict) {
                        competing = true;
                        break;
                    }
                }
                if !competing {
                    // SAFETY: `key < ncols`.
                    key_attno = unsafe { (*sc.cols.add(key as usize)).attno };
                }
            }
            Ok(())
        })();

        for seg in open_segs {
            // SAFETY: `seg` was opened by `cseg_open_impl`.
            let _ = unsafe { cseg_close_impl(seg) };
        }
        let mut heb_f = SiftErrBuf::default();
        // SAFETY: restores memory context, duplicates name if `key_attno > 0`, frees `snap` and `cx`.
        let fin_st = unsafe {
            sift_r3_clust_key_cut_finish(
                index,
                cx,
                snap,
                if body_res.is_ok() { key_attno } else { 0 },
                out_name,
                &mut heb_f,
            )
        };
        body_res?;
        check_host_st(fin_st, &heb_f)
    })
}
