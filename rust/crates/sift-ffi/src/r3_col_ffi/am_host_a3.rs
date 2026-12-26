//! Split submodule of `am_host_a`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use super::am_host_a::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR,
    SIFT_META_QUARANTINED, cm_op, cm_opt_str_raw, cm_pstrdup, cm_q, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc, sift_cpg_pfree,
    sift_cpg_rel_kind, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
};
use super::am_host_a2::{cm_peek_format, sift_r3_lock_rel_name_try};
use crate::r3_col_ffi::col_admin::{CR3CacheRow, CR3ShmNote, CSiftIxScan};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::abi::SiftConnStampC;
use crate::r3_f1_bm_ffi::conn::SiftConnSpecsC;
use crate::r3_f1_bm_ffi::conn::decl::{sift_conn_parse, sift_conn_specs_free};
use crate::r3_tbl2_ffi::col_am_conn::{
    CJrnlCoversInfo, CServingCandInfo, CSiftConnSpec, CSiftConnSpecs,
};
use crate::r3_tbl2_ffi::col_am_lock::{CParentKey, CVxidConflict};
use crate::r3_tbl2_ffi::col_am_router::{sift_rs_col_ops_for_build, sift_rs_col_ops_of_major};
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) unsafe fn cm_in_service_major(
    idx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<u16, SiftStatus> {
    let info = unsafe { cm_rel_info(idx) };
    if info.u[0] as u32 != info.u[2] as u32 {
        return Ok(0);
    }
    if unsafe { crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_index_quarantined(idx) } {
        return Ok(0);
    }
    let (status, major, flags) = unsafe { cm_peek_format(idx, err) }?;
    Ok(
        if status == SIFT_FMT_KNOWN as u64 && (flags & u64::from(SIFT_META_QUARANTINED)) == 0 {
            major
        } else {
            0
        },
    )
}

pub(crate) unsafe fn cm_col_ops(
    idx: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const c_void, SiftStatus> {
    let info = unsafe { cm_rel_info(idx) };
    if !info.p[3].is_null() {
        return Ok(unsafe { *(info.p[3].cast::<*const c_void>()) });
    }
    let mut c = CpgCall::default().i(0, 1).p(0, idx);
    let st = unsafe { cm_op(17, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut ops = ptr::null();
    let st = unsafe { sift_rs_col_ops_of_major(c.u[0] as u16, &mut ops, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(ops)
}

pub(crate) unsafe fn sift_r3_conn_jrnl_on_try(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 0).p(0, index);
    let st = unsafe { cm_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_jrnl_covers_info_try(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut CJrnlCoversInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ptr::write_bytes(out, 0, 1) };
    let info = unsafe { cm_rel_info(index) };
    let is_col = info.u[0] as u32 == info.u[2] as u32;
    let ready = info.b[2];
    let valid = info.b[1];
    unsafe {
        (*out).index_ready = ready;
        (*out).indisvalid = valid;
        (*out).indislive = ready;
        (*out).is_col_index = is_col;
    }
    if !(ready && valid && is_col) {
        return SiftStatus::Ok;
    }
    let mut pc = CpgCall::default().i(0, 8).p(0, index);
    let st = unsafe { cm_op(13, &mut pc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { (*out).is_partial = pc.b[0] };
    if pc.b[0] {
        return SiftStatus::Ok;
    }
    let mut jon = false;
    let st = unsafe { sift_r3_conn_jrnl_on_try(index, &mut jon, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { (*out).jrnl_on = jon };
    if !jon {
        return SiftStatus::Ok;
    }
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    let major = oq.u[0] as u16;
    let (rk_p, _) = unsafe { cm_opt_str_raw(index, 21) };
    let rk = if rk_p.is_null() {
        c"auto".as_ptr()
    } else {
        rk_p
    };
    let tctid = unsafe { crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_track_ctid(oq.b[1], rk) };
    unsafe {
        (*out).format_major = major;
        (*out).track_ctid = tctid;
    }
    if major != COL_FORMAT2_MAJOR && !tctid {
        let mut key: i16 = 0;
        let st = crate::ffi_guard!(err, {
            key = unsafe { crate::r3_f1_bm_ffi::root::rowkey::row_key_attno_impl(index, heap) }?;
            Ok(())
        });
        if st != SiftStatus::Ok {
            return st;
        }
        if key > 0 {
            let hinfo = unsafe { cm_rel_info(heap) };
            let mut aq = CpgCall::default().p(0, hinfo.p[1]).i(0, key as i64);
            unsafe { cm_q(20, &mut aq) };
            if aq.b[1] {
                let mut vc = CpgCall::default()
                    .i(0, 5)
                    .u(0, unsafe { sift_cpg_rel_oid(heap) } as u64)
                    .i(1, key as i64);
                let st = unsafe { cm_op(17, &mut vc, err) };
                if st != SiftStatus::Ok {
                    return st;
                }
                unsafe { (*out).key_not_null_validated = vc.b[0] };
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_jrnl_take_try(
    heap: *mut c_void,
    index: *mut c_void,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 1)
        .p(0, heap)
        .p(1, index)
        .p(2, snap)
        .p(3, stamp.cast());
    let st = unsafe { cm_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_why = c.i[1] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_jrnl_vouches_try(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .p(0, heap)
        .p(1, index)
        .p(2, stamp as *mut c_void)
        .p(3, snap);
    let st = unsafe { cm_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_why = c.i[1] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_snap_xmin(snap: *mut c_void) -> u32 {
    let mut c = CpgCall::default();
    c.p[0] = snap;
    unsafe { cm_q(9, &mut c) };
    c.u[2] as u32
}

pub(crate) unsafe fn sift_r3_conn_rel_is_f1_index_try(
    rel: *mut c_void,
    out_is_f1_index: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_cpg_rel_kind(rel) } as u8 != b'i' {
        unsafe { *out_is_f1_index = false };
        return SiftStatus::Ok;
    }
    let ops = match unsafe { cm_col_ops(rel, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    unsafe { *out_is_f1_index = oq.u[0] as u16 != COL_FORMAT2_MAJOR };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_jrnl_inserted_rows_try(
    heap: *mut c_void,
    index: *mut c_void,
    from: *const SiftConnStampC,
    out_rows: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 3)
        .p(0, heap)
        .p(1, index)
        .p(2, from as *mut c_void);
    let st = unsafe { cm_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_rows = c.u[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_conn_jrnl_changed_try(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    heap_rows: bool,
    out_keys: *mut c_void,
    out_why: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 4)
        .p(0, heap)
        .p(1, index)
        .p(2, stamp as *mut c_void)
        .p(3, snap)
        .u(0, cap as u64)
        .b(0, heap_rows)
        .p(4, out_keys);
    let st = unsafe { cm_op(13, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_why = c.i[1] as c_int };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_jrnl_unchanged_try(
    heap: *mut c_void,
    index: *mut c_void,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 5)
        .p(0, heap)
        .p(1, index)
        .p(2, stamp as *mut c_void)
        .p(3, snap);
    let st = unsafe { cm_op(13, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if c.b[1] {
        unsafe { *out_ok = c.b[0] };
        return SiftStatus::Ok;
    }
    let mut cx = ptr::null_mut();
    let st = unsafe {
        sift_cpg_mcxt_create(
            sift_cpg_mcxt_current(),
            c"sift dimension journal".as_ptr(),
            true,
            &mut cx,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let old = unsafe { sift_cpg_mcxt_switch(cx) };
    let mut ok = false;
    let mut why = 0;
    let mut st = unsafe {
        crate::r3_tbl2_ffi::col_am_conn::sift_rs_jrnl_vouches(
            heap,
            index,
            stamp.cast(),
            snap,
            &mut why,
            err,
        )
    };
    if st == SiftStatus::Ok && why == SIFT_CONN_OK {
        let mut ins = 0u64;
        st = unsafe {
            crate::r3_tbl2_ffi::col_am_conn::sift_rs_jrnl_inserted_rows(
                heap,
                index,
                stamp.cast(),
                snap,
                &mut ins,
                err,
            )
        };
        if st == SiftStatus::Ok && ins == 0 {
            let mut keys = crate::r3_f1_bm_ffi::conn::SiftConnKeysC::default();
            st = unsafe {
                crate::r3_tbl2_ffi::col_am_conn::sift_rs_jrnl_changed(
                    heap,
                    index,
                    stamp.cast(),
                    snap,
                    0,
                    true,
                    (&mut keys as *mut crate::r3_f1_bm_ffi::conn::SiftConnKeysC).cast(),
                    &mut why,
                    err,
                )
            };
            if st == SiftStatus::Ok {
                ok = why == SIFT_CONN_OK;
            }
        }
    }
    unsafe {
        sift_cpg_mcxt_switch(old);
        let mut deb = SiftErrBuf::default();
        let _ = crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_delete(cx.cast(), &mut deb);
    }
    if st == SiftStatus::Ok {
        unsafe { *out_ok = ok };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_collect_serving_cands_try(
    parent: *mut c_void,
    key: i16,
    out_cands: *mut *mut CServingCandInfo,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut lc = CpgCall::default().i(0, 7).p(0, parent);
    let st = unsafe { cm_op(13, &mut lc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = lc.i[1] as usize;
    let oids = lc.p[1].cast::<u32>();
    let mut arr = ptr::null_mut();
    if n > 0 {
        let st = unsafe {
            sift_cpg_palloc(
                sift_cpg_mcxt_current(),
                n * core::mem::size_of::<CServingCandInfo>(),
                true,
                &mut arr,
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(oids.cast()) };
            return st;
        }
    }
    let mut deaf_str: *const c_char = ptr::null();
    let st = unsafe {
        crate::r3_col_ffi::track_swap::sift_rs_col_track_deaf(parent, &mut deaf_str, err)
    };
    if st != SiftStatus::Ok {
        if !oids.is_null() {
            unsafe { sift_cpg_pfree(oids.cast()) };
        }
        return st;
    }
    let deaf = !deaf_str.is_null();
    let cands = arr.cast::<CServingCandInfo>();
    for i in 0..n {
        let ioid = unsafe { *oids.add(i) };
        let mut idx = ptr::null_mut();
        let st = unsafe { sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, &mut idx, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(oids.cast()) };
            return st;
        }
        let info = unsafe { cm_rel_info(idx) };
        let cand = unsafe { &mut *cands.add(i) };
        cand.index_oid = ioid;
        cand.is_sift_col = info.u[0] as u32 == info.u[2] as u32;
        cand.is_ready = info.b[2];
        cand.is_valid = info.b[1];
        cand.parent_track_deaf = deaf;
        let mut loop_st = SiftStatus::Ok;
        if cand.is_sift_col && cand.is_ready && cand.is_valid {
            let (rk_p, _) = unsafe { cm_opt_str_raw(idx, 21) };
            let rk = if rk_p.is_null() {
                c"auto".as_ptr()
            } else {
                rk_p
            };
            let auto_or_off =
                unsafe { crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_conn_rk_auto_or_off(rk) };
            match unsafe { cm_pstrdup(rk, err) } {
                Ok(p) => cand.track_changes = p,
                Err(s) => loop_st = s,
            }
            if loop_st == SiftStatus::Ok {
                if !auto_or_off {
                    let nkey = info.i[1] as usize;
                    let indkeys = info.p[2].cast::<i16>();
                    for k in 0..nkey {
                        let mut aq = CpgCall::default().p(0, info.p[1]).i(0, (k + 1) as i64);
                        unsafe { cm_q(20, &mut aq) };
                        if unsafe {
                            core::ffi::CStr::from_ptr(aq.p[2].cast()).to_bytes()
                                == core::ffi::CStr::from_ptr(rk).to_bytes()
                        } {
                            cand.tracks_key = unsafe { *indkeys.add(k) } == key;
                            break;
                        }
                    }
                }
                let mut ic = CpgCall::default().i(0, 4).p(0, idx).i(1, key as i64);
                loop_st = unsafe { cm_op(17, &mut ic, err) };
                if loop_st == SiftStatus::Ok {
                    cand.covers_key_col = ic.i[1] != 0;
                }
            }
            if loop_st == SiftStatus::Ok && auto_or_off && !deaf {
                match unsafe {
                    crate::f2d_storage_ffi::f2_journal_ffi::identity::resolve_identity(
                        parent, idx, key, false,
                    )
                } {
                    Ok(res) => cand.f2_jid_uninspected_ok = res.status == 0,
                    Err(e) => {
                        loop_st = unsafe { crate::guard::run_ffi(err, || Err(e)) };
                    }
                }
            }
            if loop_st == SiftStatus::Ok
                && unsafe {
                    crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_conn_cand_wants_major(
                        auto_or_off,
                        cand.f2_jid_uninspected_ok,
                        rk,
                        cand.covers_key_col,
                        cand.tracks_key,
                    )
                }
            {
                match unsafe { cm_in_service_major(idx, err) } {
                    Ok(maj) => {
                        cand.in_service_major = maj;
                        if maj != 0 {
                            let mut ops = ptr::null();
                            loop_st = unsafe { sift_rs_col_ops_of_major(maj, &mut ops, err) };
                            if loop_st == SiftStatus::Ok {
                                let mut oq = CpgCall::default();
                                oq.p[0] = ops as *mut c_void;
                                unsafe { cm_q(4, &mut oq) };
                                cand.accepts_auto_key = oq.b[3];
                                if maj == COL_FORMAT2_MAJOR {
                                    match unsafe {
                                        crate::f2d_storage_ffi::f2_journal_ffi::identity::resolve_identity(
                                            parent, idx, key, true,
                                        )
                                    } {
                                        Ok(res) => cand.f2_jid_inspected_ok = res.status == 0,
                                        Err(e) => {
                                            loop_st =
                                                unsafe { crate::guard::run_ffi(err, || Err(e)) };
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(s) => loop_st = s,
                }
            }
        }
        unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
        if loop_st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(oids.cast()) };
            return loop_st;
        }
    }
    if !oids.is_null() {
        unsafe { sift_cpg_pfree(oids.cast()) };
    }
    unsafe {
        *out_cands = cands;
        *out_n = n as c_int;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_resolve_parent_rel_try(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut c_void,
    key_out: *mut i16,
    err_kind: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let mut rc = CpgCall::default()
        .i(0, 18)
        .u(0, hoid as u64)
        .p(0, unsafe { (*spec).parent_schema }.cast())
        .p(1, unsafe { (*spec).parent_table }.cast())
        .i(1, ACCESS_SHARE_LOCK as i64)
        .b(0, false);
    let st = unsafe { cm_op(12, &mut rc, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let poid = rc.u[1] as u32;
    let fk = unsafe { sift_cpg_get_attnum(hoid, (*spec).fk) };
    let mut fk_ok = false;
    if fk != 0 {
        let mut ic = CpgCall::default().i(0, 4).p(0, index).i(1, fk as i64);
        let st = unsafe { cm_op(17, &mut ic, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        fk_ok = ic.i[1] != 0;
    }
    let fk_int = if fk_ok {
        let hinfo = unsafe { cm_rel_info(heap) };
        let mut aq = CpgCall::default().p(0, hinfo.p[1]).i(0, fk as i64);
        unsafe { cm_q(20, &mut aq) };
        crate::r3_f1_bm_ffi::conn::decl::sift_conn_integer_type(aq.u[0] as u32)
    } else {
        false
    };
    let mut ek = crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_conn_parent_err(
        fk_ok,
        fk_int,
        poid == hoid,
        true,
        true,
    );
    if ek == 0 {
        let mut parent = ptr::null_mut();
        let st = unsafe { sift_cpg_table_open(poid, ACCESS_SHARE_LOCK, &mut parent, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *parent_out = parent };
        let plain = unsafe { cm_rel_info(parent) }.b[0];
        let mut key_ok = false;
        if plain {
            let k = unsafe { sift_cpg_get_attnum(poid, (*spec).parent_key) };
            unsafe { *key_out = k };
            key_ok = k != 0;
        }
        ek = crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_conn_parent_err(
            true, true, false, plain, key_ok,
        );
    }
    unsafe { *err_kind = ek };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_table_close_nolock_try(
    rel: *mut c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_major_of_try(
    indexoid: u32,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut idx = ptr::null_mut();
    let st = unsafe { sift_cpg_index_open(indexoid, ACCESS_SHARE_LOCK, &mut idx, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let res = unsafe { cm_peek_format(idx, err) };
    unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
    match res {
        Ok((status, major, _)) => {
            unsafe {
                *out_major = if status == SIFT_FMT_KNOWN as u64 {
                    major
                } else {
                    0
                }
            };
            SiftStatus::Ok
        }
        Err(s) => s,
    }
}

pub(crate) unsafe fn sift_r3_conn_rel_name_try(
    oid: u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_rel_name_try(oid, out, err) }
}

pub(crate) unsafe fn sift_r3_conn_format_major_try(
    index: *mut c_void,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ops = match unsafe { cm_col_ops(index, err) } {
        Ok(o) => o,
        Err(st) => return st,
    };
    let mut oq = CpgCall::default();
    oq.p[0] = ops as *mut c_void;
    unsafe { cm_q(4, &mut oq) };
    unsafe { *out_major = oq.u[0] as u16 };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_specs_try(
    index: *mut c_void,
    out_specs: *mut *mut CSiftConnSpecs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 7).p(0, index);
    let st = unsafe { cm_op(17, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_specs = c.p[1].cast() };
    }
    st
}

pub(crate) unsafe fn sift_r3_conn_route_format1_precheck_try(
    heap: *mut c_void,
    index: *mut c_void,
    out_f1: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (rk_p, _) = unsafe { cm_opt_str_raw(index, 21) };
    let rk = if rk_p.is_null() {
        c"auto".as_ptr()
    } else {
        rk_p
    };
    let (cn_p, _) = unsafe { cm_opt_str_raw(index, 8) };
    let cn = if cn_p.is_null() { c"".as_ptr() } else { cn_p };
    let mut f1 = unsafe { crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_is_scope_journal(rk, cn) };
    if !f1 {
        let mut cc = CpgCall::default().i(0, 15).p(0, heap).p(1, index);
        let st = unsafe { cm_op(17, &mut cc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let n = cc.i[1] as usize;
        let arr = cc.p[2].cast::<u32>();
        let origin = cc.u[0] as u32;
        for i in 0..n {
            let child = unsafe { *arr.add(i) };
            let mut is_col = false;
            let mut oc = CpgCall::default().i(0, 10).u(0, child as u64).b(0, false);
            let st = unsafe { cm_op(16, &mut oc, err) };
            if st != SiftStatus::Ok {
                if !arr.is_null() {
                    unsafe { sift_cpg_pfree(arr.cast()) };
                }
                return st;
            }
            if !oc.p[1].is_null() {
                let rinfo = unsafe { cm_rel_info(oc.p[1]) };
                is_col = rinfo.u[0] != rinfo.u[4] && rinfo.u[0] == rinfo.u[2];
                oc.b[0] = true;
                oc.p[0] = oc.p[1];
                let _ = unsafe { cm_op(16, &mut oc, err) };
            }
            if is_col {
                let mut m = 0u16;
                let st = unsafe { sift_r3_conn_major_of_try(child, &mut m, err) };
                if st != SiftStatus::Ok {
                    if !arr.is_null() {
                        unsafe { sift_cpg_pfree(arr.cast()) };
                    }
                    return st;
                }
                if m == SIFT_FORMAT_MAJOR as u16 {
                    f1 = true;
                    break;
                }
            }
        }
        if !arr.is_null() {
            unsafe { sift_cpg_pfree(arr.cast()) };
        }
        if !f1 && n > 0 {
            match unsafe { crate::r3_col_ffi::scope_tramps::scope_users_vec(origin, err) } {
                Ok(u) => f1 = !u.is_empty(),
                Err(s) => return s,
            }
        }
    }
    unsafe { *out_f1 = f1 };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_conn_journal_alter_try(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 6).p(0, heap).p(1, index);
    unsafe { cm_op(13, &mut c, err) }
}
