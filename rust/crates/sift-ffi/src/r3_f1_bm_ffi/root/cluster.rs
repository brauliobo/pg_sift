//! Format 1 zone clustering & key_cut advice (`src/col/f1/cluster.c` cutover).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SiftColDef, SiftColSchema};
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::pagg_types::SiftCPaggSpecC;
use crate::flip2_f1::{SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::r3_f1_bm_ffi::abi::{SIFT_COLK_SCALAR, SIFT_SEG_IMMUTABLE};
use crate::r3_f1_bm_ffi::invalid_err;
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, call3, call3_infallible, cur_mcxt, dir_read_snap, mcxt_create, mcxt_delete,
    mcxt_switch, rel_meta_info,
};
use crate::r3_f1_bm_ffi::root::{SiftClusterZoneC, SiftLeafClustC};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::seg_core::{cseg_close_impl, cseg_open_impl};
use crate::r3_f1_bm_ffi::seg::zone_prune::sift_rs_cseg_zone;

/// GUC variable `sift.cluster_advice`.
#[unsafe(no_mangle)]
pub static sift_cluster_advice: AtomicBool = AtomicBool::new(true);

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
    // SAFETY: `sift_col_leaf_clustering` is a pure Rust function in `flip7_core_root::col_cluster`.
    unsafe {
        crate::flip7_core_root::col_cluster::sift_col_leaf_clustering(
            za.as_mut_ptr().cast(),
            za.len() as i64,
            nbad,
            width,
            (&raw mut out).cast(),
        );
    }
    Ok(out)
}

fn leaf_rows_per_value_impl(index: *mut c_void, attno: i16, rows: f64) -> Result<f64, SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    // SAFETY: `attno` is 1-based index attno.
    let att = unsafe { *meta.indkey.add((attno - 1) as usize) };
    if att == 0 {
        return Ok(0.0);
    }
    let mut r = SiftF1APgReq::sub(i32::from(att)).u(0, meta.indrelid);
    unsafe { call3(3, &mut r)? };
    if !r.b[1] {
        return Ok(0.0);
    }
    let mut nd = r.f64s[0];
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

unsafe fn col_zone_point_impl(
    segs_ptr: *const *mut SiftColSegmentC,
    nseg: c_int,
    c: c_int,
    units: i64,
    point_out: *mut f64,
) -> Result<bool, SiftError> {
    let segs = unsafe { crate::guard::opt_slice(segs_ptr, nseg as usize) };
    let lc = leaf_clustering_impl(segs, c, units, 0.01)?;
    if lc.has_range {
        unsafe { *point_out = lc.point };
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Direct FFI helper `sift_rs_col_zone_point` (also called by `f1_tbl_dml_ffi`).
///
/// # Safety
/// `segs_ptr`, `point_out`, `ok_out`, `eb` must be valid per the C-ABI contract.
pub(crate) unsafe extern "C" fn sift_rs_col_zone_point(
    segs_ptr: *const *mut SiftColSegmentC,
    nseg: c_int,
    c: c_int,
    units: i64,
    point_out: *mut f64,
    ok_out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let ok = unsafe { col_zone_point_impl(segs_ptr, nseg, c, units, point_out)? };
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// Public C entrypoint `sift_col_zone_point`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_zone_point(
    segs_ptr: *const *mut SiftColSegmentC,
    nseg: c_int,
    c: c_int,
    units: i64,
    point_out: *mut f64,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                ok = col_zone_point_impl(segs_ptr, nseg, c, units, point_out)?;
                Ok(())
            })
        });
    }
    ok
}

unsafe fn col_f1_clustering_impl(
    index: *mut c_void,
    rsi: *mut c_void,
    cur_mcxt: *mut HostMemCtx,
    width_pct: f64,
) -> Result<(), SiftError> {
    let width = width_pct / 100.0;
    if !(0.0..=1.0).contains(&width) {
        return Err(invalid_err("width_pct must be between 0 and 100"));
    }
    let mut r_rel = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_rel)? };
    let sc_ptr: *const SiftColSchema = r_rel.p[3].cast();
    let (snap, entries_ptr, nentries, _, _, _, _, _, _) =
        unsafe { dir_read_snap(index, 1, false, false)? };

    let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
    let res: Result<(), SiftError> = (|| {
        let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
        let mut units: i64 = 0;
        for e in entries {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cur_mcxt)? };
                units += i64::from(unsafe { (*seg).nsb });
                open_segs.push(seg);
            }
        }
        let sc = unsafe { &*sc_ptr };
        let ncols = sc.ncols as usize;
        for c in 0..ncols {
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
            let mut r_em = SiftF1APgReq::sub(2)
                .p(0, rsi)
                .p(1, index)
                .p(2, (def as *const SiftColDef).cast_mut().cast())
                .p(3, (&raw const lc).cast_mut().cast())
                .i(2, c as c_int)
                .i64v(0, units)
                .b(0, scored);
            unsafe { call3(11, &mut r_em)? };
        }
        Ok(())
    })();

    for seg in open_segs {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    if !snap.is_null() {
        unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
    }
    res
}

/// Public C entrypoint `sift_col_f1_clustering(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_clustering(fcinfo: *mut c_void) -> u64 {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r_arg = SiftF1APgReq::sub(0).p(0, fcinfo).b(0, true).b(2, true);
                call3(11, &mut r_arg)?;
                let idxoid = r_arg.u32s[0];
                let width_pct = r_arg.f64s[0];
                let mut r_op = SiftF1APgReq::sub(0).u(0, idxoid);
                call3(8, &mut r_op)?;
                let index = r_op.p[0];
                let res = (|| -> Result<(), SiftError> {
                    if !(0.0..=1.0).contains(&(width_pct / 100.0)) {
                        return Err(invalid_err("width_pct must be between 0 and 100"));
                    }
                    let mut r_srf = SiftF1APgReq::sub(0).p(0, fcinfo).b(5, true);
                    call3(11, &mut r_srf)?;
                    col_f1_clustering_impl(index, r_srf.p[1], cur_mcxt(), width_pct)
                })();
                let mut r_cl = SiftF1APgReq::sub(6).p(0, index).i(2, ACCESS_SHARE_LOCK);
                call3_infallible(8, &mut r_cl);
                res
            })
        });
    }
    0
}

pub(crate) unsafe fn col_key_cut_note_impl(index: *mut c_void) -> Result<*mut c_char, SiftError> {
    if !sift_cluster_advice.load(Ordering::Relaxed) {
        return Ok(ptr::null_mut());
    }
    let mut r_opt = SiftF1APgReq::sub(0).p(0, index);
    unsafe { call3(5, &mut r_opt)? };
    let mut r_rel0 = SiftF1APgReq::sub(2).p(0, index);
    unsafe { call3(5, &mut r_rel0)? };
    if !r_opt.b[1] || r_rel0.b[5] {
        return Ok(ptr::null_mut());
    }
    let cx = unsafe { mcxt_create(ptr::null_mut(), c"sift_col key_cut report", false)? };
    let old_cx = unsafe { mcxt_switch(cx) };
    let mut snap = ptr::null_mut();
    let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
    let mut key_attno: i16 = 0;

    let body_res: Result<(), SiftError> = (|| {
        let mut r_rel = SiftF1APgReq::sub(2).p(0, index).p(1, cx.cast()).b(0, true);
        unsafe { call3(5, &mut r_rel)? };
        let sc_ptr: *const SiftColSchema = r_rel.p[3].cast();
        let pagg = unsafe { &*(r_rel.p[4].cast::<SiftCPaggSpecC>()) };
        let (sp, entries_ptr, nentries, _, _, _, _, _, _) =
            unsafe { dir_read_snap(index, 1, false, false)? };
        snap = sp;
        let entries = unsafe { crate::guard::opt_slice(entries_ptr, nentries as usize) };
        let mut units: i64 = 0;
        let mut rows: f64 = 0.0;
        for e in entries {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = unsafe { cseg_open_impl(index, e as *const SiftSegEntry, cx)? };
                units += i64::from(unsafe { (*seg).nsb });
                rows += e.ndocs as f64;
                open_segs.push(seg);
            }
        }
        if units < 16 {
            return Ok(());
        }
        let sc = unsafe { &*sc_ptr };
        let ncols = sc.ncols as usize;
        let mut key: i32 = -1;
        let mut best_point: f64 = 0.0;

        for c in 0..ncols {
            let is_cand = pagg.point_tid[c] || pagg.pres[c] || pagg.set[c];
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
                key_attno = unsafe { (*sc.cols.add(key as usize)).attno };
            }
        }
        Ok(())
    })();

    for seg in open_segs {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    unsafe { mcxt_switch(old_cx) };
    let out_name = if body_res.is_ok() && key_attno > 0 {
        let mut r_at = SiftF1APgReq::sub(i32::from(key_attno))
            .p(0, index)
            .b(2, true);
        let ar = unsafe { call3(4, &mut r_at) };
        if !snap.is_null() {
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        unsafe { mcxt_delete(cx) };
        ar?;
        r_at.p[1].cast()
    } else {
        if !snap.is_null() {
            unsafe { crate::r3_aex_ffi::sift_dir_free(snap) };
        }
        unsafe { mcxt_delete(cx) };
        ptr::null_mut()
    };
    body_res?;
    Ok(out_name)
}

/// Public C entrypoint `sift_col_key_cut_note`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_key_cut_note(index: *mut c_void) -> *mut c_char {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = col_key_cut_note_impl(index)?;
                Ok(())
            })
        });
    }
    out
}
