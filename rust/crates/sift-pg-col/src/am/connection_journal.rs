use crate::am::index_maintenance::{cm_peek_format, sift_r3_lock_rel_name_try};
use crate::am::relation_access::attribute_info;
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR,
    SIFT_META_QUARANTINED, cm_opt_str_raw, cm_pstrdup, cm_rel_info, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_create, sift_cpg_mcxt_current,
    sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_rel_kind, sift_cpg_rel_oid,
    sift_cpg_table_close, sift_cpg_table_open,
};
use crate::host::table::sift_rs_col_ops_of_major;
use crate::host::types::{CJrnlCoversInfo, CServingCandInfo, CSiftConnSpec, CSiftConnSpecs};
use crate::leaves::access;
use crate::scope::journal::SiftConnStampC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
pub unsafe fn cm_in_service_major(
    idx: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<u16, SiftStatus> {
    unsafe {
        let info = cm_rel_info(idx);
        if !info.is_col || crate::host::agg::sift_index_quarantined(idx) {
            return Ok(0);
        }
        let (status, major, flags) = cm_peek_format(idx, err)?;
        Ok(
            if status == SIFT_FMT_KNOWN as u64 && (flags & u64::from(SIFT_META_QUARANTINED)) == 0 {
                major
            } else {
                0
            },
        )
    }
}
pub unsafe fn cm_col_ops(
    idx: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<*const c_void, SiftStatus> {
    unsafe {
        let info = cm_rel_info(idx);
        if !info.cache.is_null() {
            return Ok(*(info.cache.cast::<*const c_void>()));
        }
        crate::common::col_ops_for_index(idx, err)
    }
}
pub unsafe fn sift_r3_conn_jrnl_covers_info_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    out: &mut CJrnlCoversInfo,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        ptr::write_bytes(out, 0, 1);
        let info = cm_rel_info(index);
        let (is_col, ready, valid) = (info.is_col, info.ready_and_live, info.valid);
        (*out).index_ready = ready;
        (*out).indisvalid = valid;
        (*out).indislive = ready;
        (*out).is_col_index = is_col;
        if !(ready && valid && is_col) {
            return SiftStatus::Ok;
        }
        let mut pc_res: bool = false;
        crate::try_status!(access::sift_cm_has_predicate(
            index.cast(),
            &mut pc_res,
            err
        ));
        (*out).is_partial = pc_res;
        if pc_res {
            return SiftStatus::Ok;
        }
        let mut jon = false;
        let st = sift_r3_conn_jrnl_on_try(index, &mut jon, err);
        sift_pg_base::try_status!(st);
        (*out).jrnl_on = jon;
        if !jon {
            return SiftStatus::Ok;
        }
        let ops = sift_pg_base::try_status!(value, cm_col_ops(index, err));
        let format_flags = access::sift_cm_format_flags(ops as *mut c_void);
        let major = format_flags.major as u16;
        let (rk_p, _) = cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        let tctid = crate::host::agg::sift_rs_col_track_ctid(format_flags.tracks_addresses, rk);
        (*out).format_major = major;
        (*out).track_ctid = tctid;
        if major != COL_FORMAT2_MAJOR && !tctid {
            let mut key = 0i16;
            crate::try_status!({
                let _f = || {
                    key = crate::host::f1::row_key_attno_impl(index, heap)?;
                    Ok(())
                };
                crate::guard::run_ffi(err, _f)
            });
            if key > 0 {
                let hinfo = cm_rel_info(heap);
                let aq = attribute_info(hinfo.desc, key);
                if aq.not_null {
                    let mut vc_res: bool = false;
                    crate::try_status!(access::sift_cm_not_null(
                        { sift_cpg_rel_oid(heap) } as u64,
                        key as i64,
                        &mut vc_res,
                        err,
                    ));
                    (*out).key_not_null_validated = vc_res;
                }
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_conn_snap_xmin(snap: *mut HostSnap) -> u32 {
    let c_snapshot = unsafe { access::sift_cm_snapshot(snap.cast()) };
    c_snapshot.xmin as u32
}
pub unsafe fn sift_r3_conn_rel_is_f1_index_try(
    rel: *mut HostRel,
    out_is_f1_index: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let is_f1 = if sift_cpg_rel_kind(rel) as u8 != b'i' {
            false
        } else {
            let ops = sift_pg_base::try_status!(value, cm_col_ops(rel, err));
            let format_flags = access::sift_cm_format_flags(ops.cast_mut());
            format_flags.major as u16 != COL_FORMAT2_MAJOR
        };
        *out_is_f1_index = is_f1;
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftR3ConnJrnlChangedTryArgs<'a0, 'a1> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub stamp: *const SiftConnStampC,
    pub snap: *mut HostSnap,
    pub cap: u32,
    pub heap_rows: bool,
    pub out_keys: *mut c_void,
    pub out_why: &'a0 mut c_int,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_r3_conn_jrnl_changed_try(
    SiftR3ConnJrnlChangedTryArgs {
        heap,
        index,
        stamp,
        snap,
        cap,
        heap_rows,
        out_keys,
        out_why,
        err,
    }: SiftR3ConnJrnlChangedTryArgs<'_, '_>,
) -> SiftStatus {
    let mut c_res = 0i64;
    let st = unsafe {
        access::sift_cm_journal_changed(
            index.cast(),
            heap.cast(),
            stamp as *mut c_void,
            snap.cast(),
            cap as u64,
            heap_rows,
            out_keys,
            &mut c_res,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *out_why = c_res as i32;
    }
    st
}
pub unsafe fn sift_r3_conn_jrnl_unchanged_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut c_b0: bool = false;
        let mut c_b1: bool = false;
        crate::try_status!(access::sift_cm_unchanged(
            index.cast(),
            heap.cast(),
            stamp as *mut c_void,
            snap.cast(),
            &mut c_b1,
            &mut c_b0,
            err,
        ));
        if c_b1 {
            *out_ok = c_b0;
            return SiftStatus::Ok;
        }
        let mut cx = ptr::null_mut();
        crate::try_status!(sift_cpg_mcxt_create(
            sift_cpg_mcxt_current(),
            c"sift dimension journal".as_ptr(),
            true,
            &mut cx,
            err,
        ));
        let old = sift_cpg_mcxt_switch(cx);
        let (mut ok, mut why) = (false, 0);
        let mut st = crate::guard::run_ffi(err, || {
            crate::host::table::sift_rs_jrnl_vouches(heap, index, stamp.cast(), snap, &mut why)
        });
        if st == SiftStatus::Ok && why == SIFT_CONN_OK {
            let mut ins = 0u64;
            st = crate::guard::run_ffi(err, || {
                crate::host::table::sift_rs_jrnl_inserted_rows(
                    heap,
                    index,
                    stamp.cast(),
                    snap,
                    &mut ins,
                )
            });
            if st == SiftStatus::Ok && ins == 0 {
                let mut keys = crate::scope::journal::SiftConnKeysC::default();
                st = crate::guard::run_ffi(err, || {
                    crate::host::table::sift_rs_jrnl_changed(
                        heap,
                        index,
                        stamp.cast(),
                        snap,
                        0,
                        true,
                        (&raw mut keys).cast(),
                        &mut why,
                    )
                });
                if st == SiftStatus::Ok {
                    ok = why == SIFT_CONN_OK;
                }
            }
        }
        sift_cpg_mcxt_switch(old);
        let mut deb = SiftErrBuf::default();
        let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
        if st == SiftStatus::Ok {
            *out_ok = ok;
        }
        st
    }
}
pub unsafe fn sift_r3_conn_collect_serving_cands_try(
    parent: *mut c_void,
    key: i16,
    out_cands: &mut *mut CServingCandInfo,
    out_n: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (oids, n) =
            sift_pg_base::try_status!(value, crate::common::rel_index_oids(parent.cast(), err));
        let arr = if n > 0 {
            match crate::common::palloc_array::<CServingCandInfo>(n, true, err) {
                Ok(p) => p.cast::<c_void>(),
                Err(st) => {
                    sift_cpg_pfree(oids.cast());
                    return st;
                }
            }
        } else {
            ptr::null_mut()
        };
        let mut deaf_str = ptr::null();
        let st = crate::guard::run_ffi(err, || {
            crate::track::swap::sift_rs_col_track_deaf(parent.cast(), &mut deaf_str)
        });
        if st != SiftStatus::Ok {
            if !oids.is_null() {
                sift_cpg_pfree(oids.cast());
            }
            return st;
        }
        let deaf = !deaf_str.is_null();
        let cands = arr.cast::<CServingCandInfo>();
        for i in 0..n {
            let ioid = *oids.add(i);
            let mut idx = ptr::null_mut();
            let st = sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, &mut idx, err);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(oids.cast());
                return st;
            }
            let info = cm_rel_info(idx);
            let cand = &mut *cands.add(i);
            cand.index_oid = ioid;
            cand.is_sift_col = info.is_col;
            cand.is_ready = info.ready_and_live;
            cand.is_valid = info.valid;
            cand.parent_track_deaf = deaf;
            let mut loop_st = SiftStatus::Ok;
            if cand.is_sift_col && cand.is_ready && cand.is_valid {
                let (rk_p, _) = cm_opt_str_raw(idx, 21);
                let rk = if rk_p.is_null() {
                    c"auto".as_ptr()
                } else {
                    rk_p
                };
                let auto_or_off = crate::host::agg::sift_rs_col_conn_rk_auto_or_off(rk);
                match cm_pstrdup(rk, err) {
                    Ok(p) => cand.track_changes = p,
                    Err(s) => loop_st = s,
                }
                if loop_st == SiftStatus::Ok {
                    if !auto_or_off {
                        let (nkey, indkeys) = (info.nkeys as usize, info.keys);
                        for k in 0..nkey {
                            let aq = attribute_info(info.desc, (k + 1) as i16);
                            if core::ffi::CStr::from_ptr(aq.name).to_bytes()
                                == core::ffi::CStr::from_ptr(rk).to_bytes()
                            {
                                cand.tracks_key = *indkeys.add(k) == key;
                                break;
                            }
                        }
                    }
                    let mut ic_res: i64 = key as i64;
                    loop_st = access::sift_cm_index_column(idx.cast(), &mut ic_res, err);
                    if loop_st == SiftStatus::Ok {
                        cand.covers_key_col = ic_res != 0;
                    }
                }
                if loop_st == SiftStatus::Ok && auto_or_off && !deaf {
                    match crate::host::f2_store::resolve_identity(parent.cast(), idx, key, false) {
                        Ok(res) => cand.f2_jid_uninspected_ok = res.status == 0,
                        Err(e) => {
                            loop_st = crate::guard::run_ffi(err, || Err(e));
                        }
                    }
                }
                if loop_st == SiftStatus::Ok
                    && crate::host::agg::sift_rs_col_conn_cand_wants_major(
                        auto_or_off,
                        cand.f2_jid_uninspected_ok,
                        rk,
                        cand.covers_key_col,
                        cand.tracks_key,
                    )
                {
                    match cm_in_service_major(idx, err) {
                        Ok(maj) => {
                            cand.in_service_major = maj;
                            if maj != 0 {
                                let mut ops = ptr::null();
                                loop_st = sift_rs_col_ops_of_major(maj, &mut ops, err);
                                if loop_st == SiftStatus::Ok {
                                    let format_flags =
                                        access::sift_cm_format_flags(ops as *mut c_void);
                                    cand.accepts_auto_key = format_flags.auto_key;
                                    if maj == COL_FORMAT2_MAJOR {
                                        match crate::host::f2_store::resolve_identity(
                                            parent.cast(),
                                            idx,
                                            key,
                                            true,
                                        ) {
                                            Ok(res) => cand.f2_jid_inspected_ok = res.status == 0,
                                            Err(e) => {
                                                loop_st = crate::guard::run_ffi(err, || Err(e));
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
            sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
            if loop_st != SiftStatus::Ok {
                sift_cpg_pfree(oids.cast());
                return loop_st;
            }
        }
        if !oids.is_null() {
            sift_cpg_pfree(oids.cast());
        }
        *out_cands = cands;
        *out_n = n as i32;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_conn_resolve_parent_rel_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: &CSiftConnSpec,
    parent_out: *mut *mut c_void,
    key_out: &mut i16,
    err_kind: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let hoid = sift_cpg_rel_oid(heap);
        let poid = match crate::common::resolve_scope_rel(
            hoid,
            spec.parent_schema,
            spec.parent_table,
            ACCESS_SHARE_LOCK,
            false,
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let fk = sift_cpg_get_attnum(hoid, spec.fk);
        let mut fk_ok = false;
        if fk != 0 {
            let mut ic_res: i64 = fk as i64;
            crate::try_status!(access::sift_cm_index_column(index.cast(), &mut ic_res, err));
            fk_ok = ic_res != 0;
        }
        let fk_int = if fk_ok {
            let hinfo = cm_rel_info(heap);
            let aq = attribute_info(hinfo.desc, fk);
            crate::host::f1::sift_conn_integer_type(aq.type_oid)
        } else {
            false
        };
        let mut ek =
            crate::host::agg::sift_rs_col_conn_parent_err(fk_ok, fk_int, poid == hoid, true, true);
        if ek == 0 {
            let mut parent = ptr::null_mut();
            crate::try_status!(sift_cpg_table_open(
                poid,
                ACCESS_SHARE_LOCK,
                &mut parent,
                err
            ));
            *parent_out = parent.cast();
            let plain = cm_rel_info(parent).plain_heap;
            let mut key_ok = false;
            if plain {
                let k = sift_cpg_get_attnum(poid, spec.parent_key);
                *key_out = k;
                key_ok = k != 0;
            }
            ek = crate::host::agg::sift_rs_col_conn_parent_err(true, true, false, plain, key_ok);
        }
        *err_kind = ek;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_conn_table_close_nolock_try(rel: *mut HostRel) {
    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
}
pub unsafe fn sift_r3_conn_major_of_try(
    indexoid: u32,
    out_major: &mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut idx = ptr::null_mut();
        crate::try_status!(sift_cpg_index_open(
            indexoid,
            ACCESS_SHARE_LOCK,
            &mut idx,
            err
        ));
        let res = cm_peek_format(idx, err);
        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
        match res {
            Ok((status, major, _)) => {
                *out_major = if status == SIFT_FMT_KNOWN as u64 {
                    major
                } else {
                    0
                };
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}
pub unsafe fn sift_r3_conn_rel_name_try(
    oid: u32,
    out: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_rel_name_try(oid, out, err) }
}
pub unsafe fn sift_r3_conn_format_major_try(
    index: *mut HostRel,
    out_major: *mut u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ops = sift_pg_base::try_status!(value, cm_col_ops(index, err));
        let format_flags = access::sift_cm_format_flags(ops as *mut c_void);
        *out_major = format_flags.major as u16;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_conn_route_format1_precheck_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    out_f1: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (rk_p, _) = cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        let (cn_p, _) = cm_opt_str_raw(index, 8);
        let cn = if cn_p.is_null() { c"".as_ptr() } else { cn_p };
        let mut f1 = crate::host::agg::sift_rs_col_is_scope_journal(rk, cn);
        if !f1 {
            let (mut cc_i1, mut cc_p2, mut cc_u0) = (0i64, ptr::null_mut(), 0u64);
            crate::try_status!(access::sift_cm_children(
                heap.cast(),
                index.cast(),
                &mut cc_p2,
                &mut cc_i1,
                &mut cc_u0,
                err,
            ));
            let n = cc_i1 as usize;
            let arr = cc_p2.cast::<u32>();
            let origin = cc_u0 as u32;
            for i in 0..n {
                let child = *arr.add(i);
                let mut is_col = false;
                let oc_oc: *mut c_void;
                let mut oc_res = ptr::null_mut();
                let oc_child: u64 = child as u64;
                let st = access::sift_cm_get_relation(oc_child, &mut oc_res, err);
                if st != SiftStatus::Ok {
                    if !arr.is_null() {
                        sift_cpg_pfree(arr.cast());
                    }
                    return st;
                }
                if !oc_res.is_null() {
                    let rinfo = cm_rel_info(oc_res.cast());
                    is_col = rinfo.am != rinfo.sift_am && rinfo.is_col;
                    oc_oc = oc_res;
                    let _ = access::sift_cm_close_relation(oc_oc, err);
                }
                if is_col {
                    let mut m = 0u16;
                    let st = sift_r3_conn_major_of_try(child, &mut m, err);
                    if st != SiftStatus::Ok {
                        if !arr.is_null() {
                            sift_cpg_pfree(arr.cast());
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
                sift_cpg_pfree(arr.cast());
            }
            if !f1 && n > 0 {
                match crate::scope::tramps::scope_users_vec(origin, err) {
                    Ok(u) => f1 = !u.is_empty(),
                    Err(s) => return s,
                }
            }
        }
        *out_f1 = f1;
        SiftStatus::Ok
    }
}
unsafe extern "C" {
    pub fn sift_r3_conn_jrnl_on_try(
        index: *mut HostRel,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_conn_jrnl_inserted_rows_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        from: *const SiftConnStampC,
        out_rows: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_conn_journal_alter_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_r3_conn_jrnl_take_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        snap: *mut HostSnap,
        stamp: *mut SiftConnStampC,
        out_why: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_conn_jrnl_vouches_try(
        heap: *mut HostRel,
        index: *mut HostRel,
        stamp: *const SiftConnStampC,
        snap: *mut HostSnap,
        out_why: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_conn_specs_try(
        index: *mut HostRel,
        out_specs: *mut *mut CSiftConnSpecs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
