//! Format 1 zone clustering & key_cut advice (`src/col/f1/cluster.c` cutover).

use crate::abi::pg_req::{RootArgument, RootCatalog, RootDescriptor, RootOpen, RootOptions};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_COLK_SCALAR, SIFT_SEG_IMMUTABLE};

use crate::bm25::SiftSegEntry;
use crate::common::invalid_err;
use crate::core::{SIFT_COLZ_OVERFLOW, SiftCZoneC};
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, cur_mcxt, dir_read_snap, mcxt_create, mcxt_delete, mcxt_switch,
    rel_meta_info,
};
use crate::root::{SiftClusterZoneC, SiftLeafClustC};
use crate::seg::SiftColSegmentC;
use crate::seg::core::cseg_close_impl;
use crate::seg::core::cseg_open_impl;
use crate::seg::zone_prune::sift_rs_cseg_zone;
use crate::table::col::api::{SIFT_COLS_INT, SiftColSchema};

/// GUC variable `sift.cluster_advice`.
#[unsafe(no_mangle)]
pub static sift_cluster_advice: AtomicBool = AtomicBool::new(true);

fn leaf_clustering_impl(
    segs: &[*mut SiftColSegmentC],
    c: c_int,
    units: i64,
    width: f64,
) -> Result<SiftLeafClustC, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut za: Vec<SiftClusterZoneC> = Vec::with_capacity(units.max(0) as usize);
        let mut nbad: i64 = 0;
        for &seg in segs {
            let (nsb, sbdir) = ((*seg).nsb, (*seg).sbdir);
            for u in 0..nsb {
                let z = sift_pg_base::guard::result_out(SiftCZoneC::default(), |output| {
                    sift_rs_cseg_zone(seg, c, u, output)
                })?;
                if (z.flags & SIFT_COLZ_OVERFLOW) != 0 {
                    nbad += 1;
                } else if z.nnull < z.nvals {
                    let id = (*sbdir.add(u as usize)).id;
                    za.push(SiftClusterZoneC {
                        order: u64::from(id),
                        lo: z.min as f64,
                        hi: z.max as f64,
                    });
                }
            }
        }
        let mut out = SiftLeafClustC::default();

        crate::host::sift_col_leaf_clustering(
            za.as_mut_ptr().cast(),
            za.len() as i64,
            nbad,
            width,
            (&raw mut out).cast(),
        );

        Ok(out)
    }
}

fn leaf_rows_per_value_impl(index: *mut HostRel, attno: i16, rows: f64) -> Result<f64, SiftError> {
    let meta = unsafe { rel_meta_info(index)? };
    // SAFETY: `attno` is 1-based index attno.
    let att = unsafe { *meta.indkey.add((attno - 1) as usize) };
    if att == 0 {
        return Ok(0.0);
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r =
        unsafe { pg_leaf!(RootCatalog; i32s_0: i32::from(att), u32s_0: meta.indrelid).try_run()? };
    if !r.b1 {
        return Ok(0.0);
    }
    let mut nd = r.f64s_0;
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
    point_out: &mut f64,
) -> Result<bool, SiftError> {
    let segs = unsafe { crate::guard::opt_slice(segs_ptr, nseg as usize) };
    let lc = leaf_clustering_impl(segs, c, units, 0.01)?;
    if lc.has_range {
        *point_out = lc.point;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Direct FFI helper `sift_rs_col_zone_point` (also called by `f1_tbl_dml_ffi`).
///
/// # Safety
/// `segs_ptr`, `point_out`, `ok_out`, `eb` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_col_zone_point(
    segs_ptr: *const *mut SiftColSegmentC,
    nseg: c_int,
    c: c_int,
    units: i64,
    point_out: &mut f64,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let ok = unsafe { col_zone_point_impl(segs_ptr, nseg, c, units, &mut *(point_out))? };
    *ok_out = ok;
    Ok(())
}

unsafe fn col_f1_clustering_impl(
    index: *mut HostRel,
    rsi: *mut c_void,
    cur_mcxt: *mut HostMemCtx,
    width_pct: f64,
) -> Result<(), SiftError> {
    let width = width_pct / 100.0;
    if !(0.0..=1.0).contains(&width) {
        return Err(invalid_err("width_pct must be between 0 and 100"));
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r_rel = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()? };
    let sc_ptr: *const SiftColSchema = r_rel.p3.cast();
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
        for (c, def) in unsafe { sift_pg_base::guard::opt_slice(sc.cols, ncols) }
            .iter()
            .enumerate()
        {
            let scored = def.store == SIFT_COLS_INT
                && def.kind == SIFT_COLK_SCALAR
                && def.lane == 0
                && units > 0;
            let lc = if scored {
                leaf_clustering_impl(&open_segs, c as c_int, units, width)?
            } else {
                SiftLeafClustC::default()
            };
            // SAFETY: caller upholds PG leaf call invariants.
            let _r_em = unsafe {
                pg_leaf!(RootArgument; i32s_0: 2, p0: rsi, p1: index, p2: core::ptr::from_ref(def).cast_mut(), p3: (&raw const lc).cast_mut(), i32s_2: c as c_int, i64s_0: units, b0: scored).try_run()?
            };
        }
        Ok(())
    })();

    for seg in open_segs {
        let _ = unsafe { cseg_close_impl(seg) };
    }
    if !snap.is_null() {
        unsafe { crate::execution_kernels::sift_dir_free(snap) };
    }
    res
}

/// Public C entrypoint `sift_col_f1_clustering(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_clustering(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    unsafe {
        pg_result(ptr::null_mut(), || {
            let r_arg =
                pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b0: true, b2: true).try_run()?;
            let idxoid = r_arg.u32s_0;
            let width_pct = r_arg.f64s_0;
            let r_op = pg_leaf!(RootOpen; i32s_0: 0, u32s_0: idxoid).try_run()?;
            let index = r_op.p0;
            let res = (|| -> Result<(), SiftError> {
                if !(0.0..=1.0).contains(&(width_pct / 100.0)) {
                    return Err(invalid_err("width_pct must be between 0 and 100"));
                }
                let r_srf = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b5: true).try_run()?;
                col_f1_clustering_impl(index.cast(), r_srf.p1, cur_mcxt(), width_pct)
            })();
            let mut r_cl = pg_leaf!(RootOpen; i32s_0: 6, p0: index, i32s_2: ACCESS_SHARE_LOCK);
            let _ = r_cl.try_call();
            res
        });
    }
    0
}

pub(crate) unsafe fn col_key_cut_note_impl(index: *mut HostRel) -> Result<*mut c_char, SiftError> {
    if !sift_cluster_advice.load(Ordering::Relaxed) {
        return Ok(ptr::null_mut());
    }
    // SAFETY: caller upholds PG leaf call invariants.
    let r_opt = unsafe { pg_leaf!(RootOptions; i32s_0: 0, p0: index).try_run()? };
    // SAFETY: caller upholds PG leaf call invariants.
    let r_rel0 = unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index).try_run()? };
    if !r_opt.b1 || r_rel0.b5 {
        return Ok(ptr::null_mut());
    }
    let cx = unsafe { mcxt_create(ptr::null_mut(), c"sift_col key_cut report", false)? };
    let old_cx = unsafe { mcxt_switch(cx) };
    let mut snap = ptr::null_mut();
    let mut open_segs: Vec<*mut SiftColSegmentC> = Vec::new();
    let mut key_attno: i16 = 0;

    let body_res: Result<(), SiftError> = (|| {
        // SAFETY: caller upholds PG leaf call invariants.
        let r_rel =
            unsafe { pg_leaf!(RootOptions; i32s_0: 2, p0: index, p1: cx, b0: true).try_run()? };
        let sc_ptr: *const SiftColSchema = r_rel.p3.cast();
        let pagg = unsafe { &*(r_rel.p4.cast::<SiftCPaggSpecC>()) };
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
        let mut r_at = pg_leaf!(RootDescriptor; i32s_0: i32::from(key_attno), p0: index, b2: true);
        let ar = unsafe { r_at.try_call() };
        if !snap.is_null() {
            unsafe { crate::execution_kernels::sift_dir_free(snap) };
        }
        unsafe { mcxt_delete(cx) };
        ar?;
        r_at.p1.cast()
    } else {
        if !snap.is_null() {
            unsafe { crate::execution_kernels::sift_dir_free(snap) };
        }
        unsafe { mcxt_delete(cx) };
        ptr::null_mut()
    };
    body_res?;
    Ok(out_name)
}
