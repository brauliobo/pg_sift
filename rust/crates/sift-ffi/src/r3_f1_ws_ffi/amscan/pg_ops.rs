//! `SIFT_HOST_TRY`-guarded PG leaf adapters and public C AM-scan entrypoints for
//! Format 1 (`src/host_pg/f1_leaf_a1.c` op 0 + `f1_leaf_a3.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColDef;
use crate::am_table_ffi::f1_gorder_meta::sift_cgord_str_order;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip7_core_root::col_types::{sift_col_key_numeric, sift_col_nan_numeric};
use crate::r3_ajsp_ffi::quar_orch::sift_index_known_out;
use crate::r3_core_ffi::errctx_extlock::{CErrCtx, sift_errctx_pop, sift_errctx_push};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, f1a1_try, f1a3_try, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, NO_LOCK, call3, call3_infallible, mcxt_reset, mcxt_switch, palloc_cur,
    pfree, rel_meta_info, repalloc, table_close, table_open,
};
use crate::r3_f1_bm_ffi::root::tomblog::sift_rs_col_log;
use crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_own;
use crate::r3_f1_ct_ffi::core_f1_eng_tbl::{sift_col_key_range, sift_col_maint_tick};
use crate::r3_f1_ct_ffi::core_tomb_runtime::sift_tomb_empty;
use crate::r3_f1_ct_ffi::f1_tomb_entry_ffi::sift_tomb_find;
use crate::r3_f1_ws_ffi::abi::{SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::r3_f1_ws_ffi::amscan::amscan_core::{
    sift_rs_col_ambeginscan, sift_rs_col_amcanreturn, sift_rs_col_amendscan, sift_rs_col_ammarkpos,
    sift_rs_col_amrescan, sift_rs_col_amrestrpos, sift_rs_col_getbitmap_inner,
    sift_rs_col_gettuple_inner,
};
use crate::r3_f1_ws_ffi::amscan::ordered::sift_col_ordered_type;
use crate::r3_f1_ws_ffi::amscan::{
    COL_LAZY_MAX, ColScanOpaqueC, INDEX_MAX_KEYS, SiftOrdMergeC, key_to_tid_d, tid_to_key_d,
};
use crate::r3_f1_ws_ffi::scan::point_scope::{
    sift_col_point_lazy, sift_col_point_tids, sift_col_wbuf_lookup_ok, sift_rs_col_wbuf_lookup,
};
use crate::r3_f1_ws_ffi::scan::read::ops::{sift_rs_col_read, sift_rs_col_read_text};
use crate::r3_f1_ws_ffi::scan::source::ops::{
    sift_col_covers, sift_rs_col_close, sift_rs_col_current, sift_rs_col_open,
};
use crate::r3_tbl2_ffi::col_am_preds::sift_col_preds_keep;

use sift_abi::pg::{DATEOID, INT2OID, INT4OID, TEXTOID, UUIDOID, VARCHAROID};

pub(super) use crate::abi::consts::UUID_LEN;
pub(super) use crate::r3_f1_bm_ffi::track::SIFT_TOMB_LOCK;
pub(super) use crate::r3_f1_ws_ffi::abi::{BT_EQUAL_STRATEGY, SK_ISNULL};
pub(super) use crate::r3_f1_ws_ffi::scan::{
    SIFT_COLO_NOCHECKS, SIFT_COLO_NOWBUF, SIFT_COLO_POINT_LAZY, SIFT_COLO_POINT_TIDS,
    SIFT_COLO_POINTS,
};
pub(super) const SIFT_TOMB_DELETES: i32 = 1;

#[inline]
pub(crate) unsafe fn call1(op: u32, r: &mut SiftF1APgReq) -> Result<(), SiftError> {
    // SAFETY: `f1a1_try` wraps PG calls inside `SIFT_HOST_TRY`.
    unsafe { f1a1_try(op, r) }
}

#[inline]
pub(crate) unsafe fn call1_infallible(op: u32, r: &mut SiftF1APgReq) {
    // SAFETY: used only for infallible PG read-only / cleanup leaf calls.
    let _ = unsafe { f1a1_try(op, r) };
}

#[inline]
pub(crate) fn status_from_res(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, { res })
}

#[inline]
pub(super) fn inv_err(msg: &str) -> SiftError {
    SiftError::Invariant { msg: msg.into() }
}

#[inline]
pub(super) unsafe fn scan_fields(
    scan: *const c_void,
) -> (
    *mut ColScanOpaqueC,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    i32,
    bool,
    bool,
) {
    let mut r = SiftF1APgReq::sub(1).i(1, 1).p(0, scan.cast_mut());
    // SAFETY: reads `IndexScanDesc` fields via `f1_leaf_a1.c`.
    unsafe { call1_infallible(0, &mut r) };
    (
        r.p[1].cast(),
        r.p[2],
        r.p[3],
        r.p[4],
        r.p[5],
        r.i32s[2],
        r.b[0],
        r.b[1],
    )
}

#[inline]
pub(super) unsafe fn tdesc_attr(
    desc: *const c_void,
    att_idx: i32,
    align_off: usize,
) -> (u32, i32, bool, usize) {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 1)
        .p(0, desc.cast_mut())
        .i(2, att_idx)
        .u64v(0, align_off as u64);
    // SAFETY: reads `TupleDescAttr(desc, att_idx)` via `f1_leaf_a1.c`.
    unsafe { call1_infallible(0, &mut r) };
    (r.u32s[0], r.i32s[3], r.b[0], r.u64s[1] as usize)
}

#[inline]
pub(super) unsafe fn form_index_tuple(
    desc: *mut c_void,
    vals: *const usize,
    nulls: *const bool,
) -> Result<(*mut c_void, usize, usize), SiftError> {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 0)
        .p(0, desc)
        .p(1, vals.cast_mut().cast())
        .p(2, nulls.cast_mut().cast());
    // SAFETY: invokes `index_form_tuple` under `SIFT_HOST_TRY`.
    unsafe { call1(0, &mut r)? };
    Ok((r.p[3], r.u64s[0] as usize, r.u64s[1] as usize))
}

#[inline]
unsafe fn int_key_pg(typid: u32, datum: usize) -> Result<i64, SiftError> {
    let mut r = SiftF1APgReq::sub(2)
        .i(1, 4)
        .i(2, 2)
        .u(0, typid)
        .u64v(0, datum as u64);
    // SAFETY: invokes `sift_int_key` under `SIFT_HOST_TRY`.
    unsafe { call1(0, &mut r)? };
    Ok(r.i64s[0])
}

#[inline]
fn int_datum_of(otype: u32, v: i64) -> usize {
    match otype {
        INT2OID => (v as i16) as u16 as usize,
        INT4OID | DATEOID => (v as i32) as u32 as usize,
        _ => v as usize,
    }
}

#[inline]
unsafe fn ord_key_put(otype: u32, dst: *mut u8, key: i64) {
    // SAFETY: caller guarantees `dst` has room for `otype`'s fixed-width representation.
    unsafe {
        match otype {
            INT2OID => {
                let x = key as i16;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i16>());
            }
            INT4OID | DATEOID => {
                let x = key as i32;
                ptr::copy_nonoverlapping(ptr::from_ref(&x).cast::<u8>(), dst, size_of::<i32>());
            }
            _ => {
                ptr::copy_nonoverlapping(ptr::from_ref(&key).cast::<u8>(), dst, size_of::<i64>());
            }
        }
    }
}

#[inline]
pub(super) fn test_flag(which: i32, arg: u64, rel: *mut c_void) -> bool {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 6)
        .i(2, which)
        .u64v(0, arg)
        .p(0, rel);
    // SAFETY: reads/updates testing flag under `SIFT_HOST_TRY`.
    unsafe { call1_infallible(0, &mut r) };
    r.b[0]
}

#[inline]
pub(super) unsafe fn col_rel_scan_info(
    index: *mut c_void,
) -> Result<
    (
        *const SiftColDef,
        *const c_int,
        *const c_int,
        *const bool,
        *const bool,
        c_int,
        c_int,
        bool,
    ),
    SiftError,
> {
    let mut r = SiftF1APgReq::sub(4).p(0, index);
    // SAFETY: calls `sift_col_rel` under `SIFT_HOST_TRY` in `f1_leaf_a3.c`.
    unsafe { call3(5, &mut r)? };
    Ok((
        r.p[1].cast(),
        r.p[2].cast(),
        r.p[3].cast(),
        r.p[4].cast(),
        r.p[5].cast(),
        r.i32s[2],
        r.i32s[3],
        r.b[0],
    ))
}

pub(crate) unsafe fn r3_d_gbuf_register() {
    let mut r = SiftF1APgReq::sub(0).i(1, 0);
    // SAFETY: registers `f1a1_gbuf_kind` with cache budget.
    unsafe { call1_infallible(0, &mut r) };
}

pub(crate) unsafe fn r3_d_ordm_register_release_try(
    cxt: *mut HostMemCtx,
    g: *mut SiftOrdMergeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(0).i(1, 3).p(0, cxt.cast()).p(1, g.cast());
    // SAFETY: registers `sift_rs_ordm_release` callback on `cxt`.
    status_from_res(unsafe { call1(0, &mut r) }, err)
}

pub(crate) unsafe fn r3_d_noskip_enabled() -> bool {
    test_flag(0, 0, ptr::null_mut())
}

pub(crate) unsafe fn r3_d_gdead_stat_add(delta: u64) {
    let _ = test_flag(1, delta, ptr::null_mut());
}

pub(crate) unsafe fn r3_d_cgord_str_order_try(
    a: *const c_char,
    alen: u32,
    b: *const c_char,
    blen: u32,
    collid: u32,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_cgord_str_order` is a Rust helper in `am_table_ffi::f1_gorder_meta`.
    unsafe { *out = sift_cgord_str_order(a.cast(), alen, b.cast(), blen, collid) };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_d_ord_tuples_pg_try(
    scan: *mut c_void,
    pair: bool,
    out_type: *mut u32,
    out_gtype: *mut u32,
    out_ktup: *mut *mut c_void,
    out_ntup: *mut *mut c_void,
    out_koff: *mut usize,
    out_goff: *mut usize,
    out_goffn: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, _, _, desc, _, _, _, _) = unsafe { scan_fields(scan) };
        let (otype, attlen, _, _) = unsafe { tdesc_attr(desc, i32::from(pair), 0) };
        let mut vals = [0usize; INDEX_MAX_KEYS];
        let mut nulls = [true; INDEX_MAX_KEYS];
        let probe: i64 = 0x0102_0304_0506_0708;
        let gprobe: i64 = 0x1112_1314_1516_1718;
        let d = int_datum_of(otype, probe);
        // SAFETY: caller provides valid output pointers.
        unsafe { *out_type = otype };
        if pair {
            let (gtype, gattlen, _, _) = unsafe { tdesc_attr(desc, 0, 0) };
            // SAFETY: `out_gtype` is valid.
            unsafe { *out_gtype = gtype };
            nulls[0] = false;
            vals[0] = int_datum_of(gtype, gprobe);
            let (ntup, goffn, _) =
                unsafe { form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())? };
            nulls[1] = false;
            vals[1] = d;
            let (ktup, goff, ksz) =
                unsafe { form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())? };
            let (_, _, _, koff) = unsafe { tdesc_attr(desc, 1, goff + gattlen as usize) };
            let mut chk = vec![0u8; ksz];
            // SAFETY: `ktup` has `ksz` readable bytes; `goff`/`koff` lie within `ksz`.
            unsafe {
                ptr::copy_nonoverlapping(ktup.cast::<u8>(), chk.as_mut_ptr(), ksz);
                ptr::write_bytes(chk.as_mut_ptr().add(goff), 0, koff - goff + attlen as usize);
                ord_key_put(gtype, chk.as_mut_ptr().add(goff), gprobe);
                ord_key_put(otype, chk.as_mut_ptr().add(koff), probe);
                if core::slice::from_raw_parts(ktup.cast::<u8>(), ksz) != chk.as_slice() {
                    return Err(inv_err(
                        "the index tuple of an ordered pair scan has its values elsewhere",
                    ));
                }
                *out_ktup = ktup;
                *out_ntup = ntup;
                *out_koff = koff;
                *out_goff = goff;
                *out_goffn = goffn;
            }
        } else {
            let (ntup, _, _) = unsafe { form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())? };
            nulls[0] = false;
            vals[0] = d;
            let (ktup, koff, ksz) =
                unsafe { form_index_tuple(desc, vals.as_ptr(), nulls.as_ptr())? };
            let mut chk = vec![0u8; ksz];
            // SAFETY: `ktup` has `ksz` readable bytes; `koff` lies within `ksz`.
            unsafe {
                ptr::copy_nonoverlapping(ktup.cast::<u8>(), chk.as_mut_ptr(), ksz);
                ptr::write_bytes(chk.as_mut_ptr().add(koff), 0, attlen as usize);
                ord_key_put(otype, chk.as_mut_ptr().add(koff), probe);
                if core::slice::from_raw_parts(ktup.cast::<u8>(), ksz) != chk.as_slice() {
                    return Err(inv_err(
                        "the index tuple of an ordered scan has its first value elsewhere",
                    ));
                }
                *out_ktup = ktup;
                *out_ntup = ntup;
                *out_koff = koff;
                *out_goff = 0;
                *out_goffn = 0;
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_ord_open_heap_first_pg_try(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, idx, _, _, _, _, _, _) = unsafe { scan_fields(scan) };
        let rm = unsafe { rel_meta_info(idx)? };
        // SAFETY: `so` is valid.
        unsafe {
            if (*so).heap.is_null() {
                (*so).heap = table_open(rm.indrelid, ACCESS_SHARE_LOCK)?;
            }
            if (*so).first.is_null() {
                let (_, first, _, _, _, natts, _, _) = col_rel_scan_info(idx)?;
                let n = (natts + 1) as usize;
                let old = mcxt_switch((*so).cxt);
                let mem_res = palloc_cur(n * size_of::<c_int>(), false);
                mcxt_switch(old);
                let dst = mem_res?.cast::<c_int>();
                ptr::copy_nonoverlapping(first, dst, n);
                (*so).first = dst;
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(super) unsafe fn ensure_fetch_impl(so: *mut ColScanOpaqueC) -> Result<(), SiftError> {
    // SAFETY: `so` is valid and `so->heap` is open.
    unsafe {
        if (*so).fetch.is_null() {
            let old = mcxt_switch((*so).cxt);
            let res = (|| -> Result<(), SiftError> {
                let mut rf = SiftF1APgReq::sub(8).p(0, (*so).heap);
                call3(20, &mut rf)?;
                (*so).fetch = rf.p[1];
                let mut rs = SiftF1APgReq::sub(8).p(0, (*so).heap).b(1, true);
                call3(20, &mut rs)?;
                (*so).slot = rs.p[1];
                Ok(())
            })();
            mcxt_switch(old);
            res?;
        }
    }
    Ok(())
}

/// Public C entrypoint `sift_f1_amscan_ensure_fetch`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` locals on the stack.
pub unsafe extern "C" fn sift_f1_amscan_ensure_fetch(so: *mut ColScanOpaqueC) {
    // SAFETY: `pg_rs_call` catches/raises errors after dropping Rust locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { ensure_fetch_impl(so) })
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_d_ord_heap_key_pg_try(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    pair: bool,
    otype: u32,
    gtype: u32,
    gcur: i64,
    tid: *const CItemPointerData,
    key: *mut i64,
    isnull: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, idx, snap, _, _, _, _, _) = unsafe { scan_fields(scan) };
        let rm = unsafe { rel_meta_info(idx)? };
        unsafe { ensure_fetch_impl(so)? };
        let t = unsafe { &*tid };
        let blk = ((t.bi_hi as u32) << 16) | (t.bi_lo as u32);
        let mut rf = SiftF1APgReq::sub(9)
            .p(0, unsafe { (*so).fetch })
            .p(1, snap)
            .p(2, unsafe { (*so).slot })
            .u(0, blk)
            .u(1, u32::from(t.ip_posid));
        // SAFETY: invokes `table_index_fetch_tuple` under `SIFT_HOST_TRY`.
        unsafe { call3(20, &mut rf)? };
        if !rf.b[0] {
            // SAFETY: `out` is writable.
            unsafe { *out = false };
            return Ok(());
        }
        let mut ok = true;
        if pair {
            let att0 = unsafe { *rm.indkey } as i32;
            let mut rg = SiftF1APgReq::sub(10).p(0, unsafe { (*so).slot }).i(2, att0);
            // SAFETY: reads `slot_getattr` under `SIFT_HOST_TRY`.
            unsafe { call3(20, &mut rg)? };
            if rg.b[0] || unsafe { int_key_pg(gtype, rg.u64s[0] as usize)? } != gcur {
                ok = false;
            }
        }
        if ok {
            let att = unsafe { *rm.indkey.add(usize::from(pair)) } as i32;
            let mut rg = SiftF1APgReq::sub(10).p(0, unsafe { (*so).slot }).i(2, att);
            // SAFETY: reads `slot_getattr` under `SIFT_HOST_TRY`.
            unsafe { call3(20, &mut rg)? };
            let isn = rg.b[0];
            // SAFETY: `isnull` and `key` are writable.
            unsafe {
                *isnull = isn;
                *key = if isn {
                    0
                } else {
                    int_key_pg(otype, rg.u64s[0] as usize)?
                };
            }
        }
        // SAFETY: `out` is writable.
        unsafe { *out = ok };
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_ord_work_mem_kb() -> usize {
    let mut r = SiftF1APgReq::sub(0).i(1, 5);
    // SAFETY: reads `work_mem` GUC via `f1_leaf_a1.c`.
    unsafe { call1_infallible(0, &mut r) };
    r.u64s[0] as usize
}

pub(crate) unsafe fn r3_d_ord_spill_visit() {
    let mut r = SiftF1APgReq::sub(0).i(1, 2);
    // SAFETY: records spill phase visit.
    unsafe { call1_infallible(0, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_d_ord_sort_begin_pg_try(
    cxt: *mut HostMemCtx,
    desc: bool,
    pair: bool,
    mem_kb: usize,
    sort_out: *mut *mut c_void,
    sput_out: *mut *mut c_void,
    sget_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(3)
        .i(1, 0)
        .p(0, cxt.cast())
        .b(0, desc)
        .b(1, pair)
        .u64v(0, mem_kb as u64);
    let res = unsafe { call1(0, &mut r) };
    if res.is_ok() {
        // SAFETY: output pointers are valid.
        unsafe {
            *sort_out = r.p[1];
            *sput_out = r.p[2];
            *sget_out = r.p[3];
        }
    }
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_ord_sort_put_pg_try(
    sort: *mut c_void,
    sput: *mut c_void,
    g: i64,
    k: i64,
    knull: bool,
    tid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(3)
        .i(1, 1)
        .p(0, sort)
        .p(1, sput)
        .i64v(0, g)
        .i64v(1, k)
        .b(0, knull)
        .u64v(0, tid);
    // SAFETY: invokes `tuplesort_puttupleslot` under `SIFT_HOST_TRY`.
    status_from_res(unsafe { call1(0, &mut r) }, err)
}

pub(crate) unsafe fn r3_d_ord_sort_perform_pg_try(
    sort: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(3).i(1, 3).p(0, sort).b(0, false);
    // SAFETY: invokes `tuplesort_performsort` under `SIFT_HOST_TRY`.
    status_from_res(unsafe { call1(0, &mut r) }, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_d_ord_sort_next_pg_try(
    sort: *mut c_void,
    sget: *mut c_void,
    g: *mut i64,
    k: *mut i64,
    knull: *mut bool,
    tid: *mut CItemPointerData,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(3).i(1, 2).p(0, sort).p(1, sget);
    let res = unsafe { call1(0, &mut r) };
    if res.is_ok() {
        // SAFETY: output pointers are valid.
        unsafe {
            *out = r.b[0];
            if r.b[0] {
                *g = r.i64s[0];
                *knull = r.b[1];
                *k = r.i64s[1];
                *tid = key_to_tid_d(r.u64s[0]);
            }
        }
    }
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_ord_sort_end_pg(sort: *mut c_void, sput: *mut c_void, sget: *mut c_void) {
    let mut r1 = SiftF1APgReq::sub(3).i(1, 3).p(0, sort).b(0, true);
    let mut r2 = SiftF1APgReq::sub(7).p(0, sput).b(1, true);
    let mut r3 = SiftF1APgReq::sub(7).p(0, sget).b(1, true);
    // SAFETY: releases tuplesort and both tuple table slots.
    unsafe {
        call1_infallible(0, &mut r1);
        call3_infallible(20, &mut r2);
        call3_infallible(20, &mut r3);
    }
}

pub(crate) unsafe fn r3_d_ord_pair_key_pg_try(
    scan: *mut c_void,
    gtype: u32,
    has_key: *mut bool,
    is_null: *mut bool,
    only: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, _, _, _, _, nkeys, _, _) = unsafe { scan_fields(scan) };
        // SAFETY: output pointers are valid.
        unsafe {
            *has_key = nkeys > 0;
            *is_null = false;
            *only = 0;
        }
        if nkeys > 0 {
            let mut r = SiftF1APgReq::sub(2).i(1, 2).p(0, scan).i(2, 0);
            // SAFETY: reads `scan->keyData[0]`.
            unsafe { call1_infallible(0, &mut r) };
            let (attno, strat, flags, arg) = (r.i32s[3], r.i32s[4], r.i32s[5], r.u64s[0] as usize);
            if nkeys != 1
                || attno != 1
                || strat != i32::from(BT_EQUAL_STRATEGY)
                || (flags & !SK_ISNULL) != 0
            {
                return Err(inv_err(
                    "an ordered pair scan with a condition that is not g = value",
                ));
            }
            if (flags & SK_ISNULL) != 0 {
                // SAFETY: `is_null` is writable.
                unsafe { *is_null = true };
            } else {
                let v = unsafe { int_key_pg(gtype, arg)? };
                // SAFETY: `only` is writable.
                unsafe { *only = v };
            }
        }
        Ok(())
    })();
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_ord_check_open_pg_try(
    scan: *mut c_void,
    ordpair: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, _, _, desc, _, nkeys, _, _) = unsafe { scan_fields(scan) };
    let (typid, _, _, _) = unsafe { tdesc_attr(desc, 0, 0) };
    let ok = (nkeys == 0 || (ordpair && nkeys == 1)) && unsafe { sift_col_ordered_type(typid) };
    if !ok {
        return status_from_res(
            Err(inv_err(
                "an ordered scan with an index condition or a column it cannot order",
            )),
            err,
        );
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_d_ord_fill_pg(
    scan: *mut c_void,
    ktup: *mut c_void,
    ntup: *mut c_void,
    otype: u32,
    gtype: u32,
    koff: usize,
    goff: usize,
    goffn: usize,
    pair: bool,
    g: i64,
    key: i64,
    isnull: bool,
    tid: *const CItemPointerData,
) {
    let t = if isnull { ntup } else { ktup };
    // SAFETY: `t` has valid offsets `koff`/`goff`/`goffn` computed by `r3_d_ord_tuples_pg_try`.
    unsafe {
        if !isnull {
            ord_key_put(otype, t.cast::<u8>().add(koff), key);
        }
        if pair {
            ord_key_put(
                gtype,
                t.cast::<u8>().add(if isnull { goffn } else { goff }),
                g,
            );
        }
        let td = &*tid;
        let blk = ((td.bi_hi as u32) << 16) | (td.bi_lo as u32);
        let mut r = SiftF1APgReq::sub(1)
            .i(1, 3)
            .p(0, scan)
            .p(1, t)
            .u(0, blk)
            .u(1, u32::from(td.ip_posid))
            .b(0, false)
            .b(1, true);
        call1_infallible(0, &mut r);
    }
}

pub(crate) unsafe fn r3_d_ord_want_itup(scan: *const c_void) -> bool {
    unsafe { scan_fields(scan).6 }
}

pub(crate) unsafe fn r3_d_ord_index_rel(scan: *const c_void) -> *mut c_void {
    unsafe { scan_fields(scan).1 }
}

pub(crate) unsafe fn r3_d_ord_snapshot(scan: *const c_void) -> *mut c_void {
    unsafe { scan_fields(scan).2 }
}

pub(crate) unsafe fn r3_d_scan_opaque(scan: *const c_void) -> *mut ColScanOpaqueC {
    unsafe { scan_fields(scan).0 }
}

pub(crate) unsafe fn r3_d_ambeginscan_pg_try(
    index: *mut c_void,
    nkeys: c_int,
    norderbys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 0)
        .p(0, index)
        .i(2, nkeys)
        .i(3, norderbys);
    let res = unsafe { call1(0, &mut r) };
    if res.is_ok() {
        // SAFETY: `out` is valid.
        unsafe { *out = r.p[1] };
    }
    status_from_res(res, err)
}

pub(crate) unsafe fn r3_d_fetch_end_pg(so: *mut ColScanOpaqueC) {
    // SAFETY: `so` is valid; drops slot and ends table fetch if present.
    unsafe {
        if !(*so).slot.is_null() {
            let mut r = SiftF1APgReq::sub(7).p(0, (*so).slot).b(1, true);
            call3_infallible(20, &mut r);
            (*so).slot = ptr::null_mut();
        }
        if !(*so).fetch.is_null() {
            let mut r = SiftF1APgReq::sub(7).p(0, (*so).fetch).b(0, true);
            call3_infallible(20, &mut r);
            (*so).fetch = ptr::null_mut();
        }
    }
}

pub(crate) unsafe fn r3_d_amrescan_copy_keys(scan: *mut c_void, keys: *const c_void) {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 2)
        .p(0, scan)
        .p(1, keys.cast_mut());
    // SAFETY: copies `ScanKeyData` array into `scan->keyData`.
    unsafe { call1_infallible(0, &mut r) };
}

pub(crate) unsafe fn r3_d_amendscan_finish_pg_try(
    scan: *mut c_void,
    so: *mut ColScanOpaqueC,
    dirty_rows: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        let (_, idx, _, _, _, _, _, _) = unsafe { scan_fields(scan) };
        let rm = unsafe { rel_meta_info(idx)? };
        // SAFETY: closes heap and deletes scan contexts before ticking maintenance.
        unsafe {
            let scx = (*so).scx;
            let cxt = (*so).cxt;
            if !(*so).heap.is_null() {
                table_close((*so).heap, NO_LOCK)?;
            }
            crate::r3_f1_bm_ffi::root::a3_ops::mcxt_delete(scx);
            crate::r3_f1_bm_ffi::root::a3_ops::mcxt_delete(cxt);
            sift_col_maint_tick(rm.oid, dirty_rows);
        }
        Ok(())
    })();
    status_from_res(res, err)
}
