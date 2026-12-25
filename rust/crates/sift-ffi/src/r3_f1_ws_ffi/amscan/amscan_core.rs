//! `src/col/f1/amscan/amscan.c` live Rust implementation.

use crate::st_try;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CItemPointerData;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_check_interrupts;
use crate::r3_f1_ws_ffi::abi::{
    SiftColSelC, SiftColUnitC, r3_a_allocset_create, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
};
use crate::r3_f1_ws_ffi::amscan::ordered::{
    ordered_end_impl, ordered_next_impl, sift_col_ordered_mark, sift_col_ordered_restore,
};
use crate::r3_f1_ws_ffi::amscan::{
    COL_LAZY_FIRST, COL_LAZY_MAX, ColScanOpaqueC, key_to_tid_d, r3_d_ambeginscan_pg_try,
    r3_d_amcanreturn_pg_try, r3_d_amendscan_finish_pg_try, r3_d_amrescan_copy_keys,
    r3_d_emit_tuple_pg_try, r3_d_errctx_run_bitmap_try, r3_d_errctx_run_tuple_try,
    r3_d_fetch_end_pg, r3_d_fill_batch_itup_pg_try, r3_d_ord_snapshot, r3_d_ord_want_itup,
    r3_d_returns_str_pg, r3_d_scan_begin_pg_try, r3_d_scan_opaque, r3_d_tbm_add_tuples_try,
    r3_d_tomb_hides_pg_try,
};
use crate::r3_f1_ws_ffi::scan::filter::{sift_rs_col_filter_points, sift_rs_col_vet};
use crate::r3_f1_ws_ffi::scan::point_scope::sift_rs_col_point_next;
use crate::r3_f1_ws_ffi::scan::read::{sift_rs_col_row_tids, sift_rs_col_tids};
use crate::r3_f1_ws_ffi::scan::source::{
    sift_col_counters, sift_col_sel_count, sift_rs_col_close, sift_rs_col_next, sift_rs_col_sel_all,
};
use crate::r3_f1_ws_ffi::scan::{bit_clear, bit_test, check_status, palloc_try, repalloc_try};

unsafe extern "C" {
    fn r3_c_invariant_fail_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
}

unsafe fn col_scan_end_impl(
    so: *mut ColScanOpaqueC,
    keep: bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `so` is valid.
    unsafe {
        ordered_end_impl(so, err)?;
        r3_d_fetch_end_pg(so);
        if !(*so).src.is_null() && !keep {
            check_status(sift_rs_col_close((*so).src, err))?;
            (*so).src = ptr::null_mut();
            sift_r3_mcxt_reset((*so).scx);
        }
        sift_r3_mcxt_reset((*so).cxt);
        check_status(r3_a_allocset_create(
            (*so).cxt,
            c"sift_col scan batch".as_ptr(),
            &mut (*so).batch,
            err,
        ))?;
        (*so).started = false;
        (*so).unsat = false;
        (*so).recheck = false;
        (*so).n = 0;
        (*so).pos = 0;
        (*so).cap = 0;
        (*so).tids = ptr::null_mut();
        (*so).dtids = ptr::null_mut();
        (*so).ndtids = 0;
        (*so).ltids = ptr::null_mut();
        (*so).nlazy = 0;
        (*so).vals = ptr::null_mut();
        (*so).nulls = ptr::null_mut();
        (*so).itup = ptr::null_mut();
        (*so).fast = 0;
        (*so).ftup = ptr::null_mut();
        (*so).funit = false;
        Ok(())
    }
}

unsafe fn col_tomb_keep(
    so: *mut ColScanOpaqueC,
    snap: *mut c_void,
    tids: *mut CItemPointerData,
    n: u32,
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        if (*so).log.is_null() {
            return Ok(n);
        }
        let mut m = 0u32;
        for i in 0..n {
            if !unit.is_null() {
                if !bit_test((*sel).bits, i) {
                    continue;
                }
                let mut tid = core::mem::zeroed::<CItemPointerData>();
                check_status(sift_rs_col_row_tids(unit, &i, 1, &mut tid, err))?;
                let mut hides = false;
                check_status(r3_d_tomb_hides_pg_try(so, snap, &tid, &mut hides, err))?;
                if hides {
                    bit_clear((*sel).bits, i);
                } else {
                    m += 1;
                }
            } else {
                let mut hides = false;
                check_status(r3_d_tomb_hides_pg_try(
                    so,
                    snap,
                    tids.add(i as usize),
                    &mut hides,
                    err,
                ))?;
                if !hides {
                    *tids.add(m as usize) = *tids.add(i as usize);
                    m += 1;
                }
            }
        }
        Ok(m)
    }
}

unsafe fn col_scan_unit(
    so: *mut ColScanOpaqueC,
    snap: *mut c_void,
    unit: *mut SiftColUnitC,
    sel: *mut SiftColSelC,
    vet: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        if (*so).unsat {
            return Ok(false);
        }
        loop {
            let mut has = false;
            check_status(sift_rs_col_next((*so).src, unit, &mut has, err))?;
            if !has {
                return Ok(false);
            }
            check_status(sift_host_check_interrupts(err))?;
            check_status(sift_rs_col_sel_all(unit, sel, err))?;
            let mut used = false;
            let mut kept = false;
            check_status(sift_rs_col_filter_points(
                unit,
                (*so).preds,
                (*so).npreds,
                sel,
                &mut used,
                &mut kept,
                err,
            ))?;
            if !kept || sift_col_sel_count(sel) == 0 {
                continue;
            }
            if vet {
                if !(*so).log.is_null() {
                    (*sel).count =
                        col_tomb_keep(so, snap, ptr::null_mut(), (*sel).n, unit, sel, err)?;
                    if (*sel).count == 0 {
                        continue;
                    }
                }
                let mut ok_vet = false;
                check_status(sift_rs_col_vet(unit, sel, &mut ok_vet, err))?;
                if !ok_vet {
                    continue;
                }
            }
            (*so).recheck |= used;
            return Ok(true);
        }
    }
}

unsafe fn col_fill_batch(scan: *mut c_void, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: `scan` is valid.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        let mut unit = core::mem::zeroed::<SiftColUnitC>();
        let mut sel = core::mem::zeroed::<SiftColSelC>();
        if !col_scan_unit(
            so,
            r3_d_ord_snapshot(scan),
            &mut unit,
            &mut sel,
            r3_d_ord_want_itup(scan),
            err,
        )? {
            return Ok(false);
        }
        sift_r3_mcxt_reset((*so).batch);
        let old = sift_r3_mcxt_switch((*so).batch);
        let body = (|| -> Result<(), SiftStatus> {
            (*so).n = sel.count;
            (*so).pos = 0;
            (*so).funit = false;
            let mut tp = ptr::null_mut();
            check_status(palloc_try(
                (*so).n.max(1) as usize * size_of::<CItemPointerData>(),
                &mut tp,
                err,
            ))?;
            (*so).tids = tp as *mut CItemPointerData;
            check_status(sift_rs_col_tids(&unit, &sel, (*so).tids, err))?;
            if r3_d_ord_want_itup(scan) {
                check_status(r3_d_fill_batch_itup_pg_try(scan, so, &unit, &sel, err))?;
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        body?;
        Ok(true)
    }
}

pub(crate) unsafe fn unordered_batch_impl(
    scan: *mut c_void,
    n: *mut u32,
    tids: *mut *const CItemPointerData,
    vals: *mut *const i64,
    nulls: *mut *const u64,
    vals2: *mut *const i64,
    nulls2: *mut *const u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: Pointers are valid.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if !(*so).started {
            check_status(r3_d_scan_begin_pg_try(scan, true, err))?;
        }
        if !col_fill_batch(scan, err)? {
            return Ok(false);
        }
        let want_nfast = if !vals2.is_null() { 2 } else { 1 };
        if !(*so).funit || (*so).nfast != want_nfast {
            return Err(r3_c_invariant_fail_try(
                c"ordered scan expects fixed-size fast batch".as_ptr(),
                err,
            ));
        }
        *n = (*so).n;
        *tids = (*so).tids;
        *vals = (*so).fvec[0].i;
        *nulls = (*so).fvec[0].nulls;
        if !vals2.is_null() {
            *vals2 = (*so).fvec[1].i;
            *nulls2 = (*so).fvec[1].nulls;
        }
        (*so).pos = (*so).n;
        Ok(true)
    }
}

unsafe fn col_unordered_next(scan: *mut c_void, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    // SAFETY: `scan` is valid.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if !(*so).started {
            check_status(r3_d_scan_begin_pg_try(scan, true, err))?;
            (*so).tids = (*so).dtids;
            (*so).n = (*so).ndtids;
        }
        loop {
            while (*so).pos >= (*so).n {
                if !(*so).ltids.is_null() {
                    let mut ktids = [0u64; COL_LAZY_MAX as usize];
                    let want = COL_LAZY_MAX.min(COL_LAZY_FIRST.max((*so).nlazy.saturating_mul(2)));
                    let mut got = 0u32;
                    check_status(sift_rs_col_point_next(
                        (*so).src,
                        ktids.as_mut_ptr(),
                        want,
                        &mut got,
                        err,
                    ))?;
                    (*so).n = got;
                    (*so).pos = 0;
                    if got > 0 {
                        (*so).nlazy = got;
                        for (i, &k) in ktids[..got as usize].iter().enumerate() {
                            *(*so).ltids.add(i) = key_to_tid_d(k);
                        }
                        (*so).tids = (*so).ltids;
                        continue;
                    }
                    (*so).ltids = ptr::null_mut();
                }
                if !col_fill_batch(scan, err)? {
                    return Ok(false);
                }
            }
            if !(*so).log.is_null() {
                let mut hides = false;
                check_status(r3_d_tomb_hides_pg_try(
                    so,
                    r3_d_ord_snapshot(scan),
                    (*so).tids.add((*so).pos as usize),
                    &mut hides,
                    err,
                ))?;
                if hides {
                    (*so).pos += 1;
                    continue;
                }
            }
            break;
        }
        check_status(r3_d_emit_tuple_pg_try(scan, so, err))?;
        (*so).pos += 1;
        Ok(true)
    }
}

/// # Safety
/// Called by the `sift_errctx_push` C wrapper for `amgetbitmap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_getbitmap_inner(
    scan: *mut c_void,
    tbm: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        let old = sift_r3_mcxt_switch((*so).cxt);
        let snap = r3_d_ord_snapshot(scan);
        let body = (|| -> Result<i64, SiftStatus> {
            check_status(r3_d_scan_begin_pg_try(scan, false, err))?;
            let mut ntids = 0i64;
            (*so).ndtids = col_tomb_keep(
                so,
                snap,
                (*so).dtids,
                (*so).ndtids,
                ptr::null(),
                ptr::null_mut(),
                err,
            )?;
            if (*so).ndtids > 0 {
                check_status(r3_d_tbm_add_tuples_try(
                    tbm,
                    (*so).dtids,
                    (*so).ndtids as c_int,
                    true,
                    err,
                ))?;
                ntids += (*so).ndtids as i64;
            }
            let mut unit = core::mem::zeroed::<SiftColUnitC>();
            let mut sel = core::mem::zeroed::<SiftColSelC>();
            while col_scan_unit(so, snap, &mut unit, &mut sel, false, err)? {
                if sel.count > (*so).cap {
                    (*so).cap = sel.count.max((*so).cap * 2);
                    let bytes = (*so).cap as usize * size_of::<CItemPointerData>();
                    let mut np = ptr::null_mut();
                    if (*so).tids.is_null() {
                        check_status(palloc_try(bytes, &mut np, err))?;
                    } else {
                        check_status(repalloc_try((*so).tids as *mut c_void, bytes, &mut np, err))?;
                    }
                    (*so).tids = np as *mut CItemPointerData;
                }
                check_status(sift_rs_col_tids(&unit, &sel, (*so).tids, err))?;
                sel.count = col_tomb_keep(
                    so,
                    snap,
                    (*so).tids,
                    sel.count,
                    ptr::null(),
                    ptr::null_mut(),
                    err,
                )?;
                if sel.count == 0 {
                    continue;
                }
                check_status(r3_d_tbm_add_tuples_try(
                    tbm,
                    (*so).tids,
                    sel.count as c_int,
                    (*so).recheck,
                    err,
                ))?;
                ntids += sel.count as i64;
            }
            Ok(ntids)
        })();
        sift_r3_mcxt_switch(old);
        match body {
            Ok(v) => {
                if let Err(st) = col_scan_end_impl(so, true, err) {
                    return st;
                }
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Called by the `sift_errctx_push` C wrapper for `amgettuple`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_gettuple_inner(
    scan: *mut c_void,
    dir: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        let res = if (*so).ordered {
            ordered_next_impl(scan, so, dir, err)
        } else {
            col_unordered_next(scan, err)
        };
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ambeginscan(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { r3_d_ambeginscan_pg_try(index, nkeys, norderbys, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amrescan(
    scan: *mut c_void,
    keys: *const c_void,
    _nkeys: c_int,
    _orderbys: *const c_void,
    _norderbys: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if let Err(st) = col_scan_end_impl(so, true, err) {
            return st;
        }
        r3_d_amrescan_copy_keys(scan, keys);
        SiftStatus::Ok
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amendscan(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if let Err(st) = ordered_end_impl(so, err) {
            return st;
        }
        let dirty = (*so).dirty_rows
            + if !(*so).src.is_null() {
                (*sift_col_counters((*so).src)).dirty_rows as i64
            } else {
                0
            };
        r3_d_fetch_end_pg(so);
        if !(*so).src.is_null() {
            st_try!(sift_rs_col_close((*so).src, err));
        }
        r3_d_amendscan_finish_pg_try(scan, so, dirty, err)
    }
}

/// # Safety
/// `desc` must be a valid `TupleDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_returns_str(
    desc: *const c_void,
    a: c_int,
    nleaves: c_int,
    json: bool,
) -> bool {
    // SAFETY: Delegates to PG helper.
    unsafe { r3_d_returns_str_pg(desc, a, nleaves, json) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amcanreturn(
    index: *mut c_void,
    attno: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { r3_d_amcanreturn_pg_try(index, attno, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_ammarkpos(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if !(*so).ordered {
            return r3_c_invariant_fail_try(c"only ordered scan marks position".as_ptr(), err);
        }
        sift_col_ordered_mark(so);
        SiftStatus::Ok
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amrestrpos(
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let so = r3_d_scan_opaque(scan);
        if !(*so).ordered {
            return r3_c_invariant_fail_try(c"only ordered scan restores position".as_ptr(), err);
        }
        sift_col_ordered_restore(so);
        SiftStatus::Ok
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amgetbitmap(
    scan: *mut c_void,
    tbm: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to errctx-wrapped PG hook calling `sift_rs_col_getbitmap_inner`.
    unsafe { r3_d_errctx_run_bitmap_try(scan, tbm, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_amgettuple(
    scan: *mut c_void,
    dir: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to errctx-wrapped PG hook calling `sift_rs_col_gettuple_inner`.
    unsafe { r3_d_errctx_run_tuple_try(scan, dir, out, err) }
}
