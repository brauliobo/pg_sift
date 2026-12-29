use crate::am::index_maintenance::{cm_peek_format, sift_r3_lock_rel_name_try};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_OK, SIFT_FMT_KNOWN, SIFT_FORMAT_MAJOR,
    SIFT_META_QUARANTINED, attribute_info, cm_opt_str_raw, cm_pstrdup, cm_rel_info,
    sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_pfree, sift_cpg_rel_kind,
    sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
};
use crate::host::table::sift_rs_col_ops_of_major;
use crate::host::types::{CJrnlCoversInfo, CServingCandInfo, CSiftConnSpec, CSiftConnSpecs};
use crate::leaves::access;
use crate::scope::journal::SiftConnStampC;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;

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

unsafe fn col_ops_res(idx: *mut HostRel) -> Result<*const c_void, SiftError> {
    let mut eb = SiftErrBuf::default();
    unsafe { cm_col_ops(idx, &mut eb) }.map_err(|st| SiftError::from_err_buf(st, &eb))
}

pub unsafe fn sift_r3_conn_jrnl_covers_info_try(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<CJrnlCoversInfo, SiftError> {
    unsafe {
        let mut out = CJrnlCoversInfo::default();
        let info = cm_rel_info(index);
        out.index_ready = info.ready_and_live;
        out.indisvalid = info.valid;
        out.indislive = info.ready_and_live;
        out.is_col_index = info.is_col;
        if !(info.ready_and_live && info.valid && info.is_col) {
            return Ok(out);
        }
        out.is_partial = host_out(false, |o, eb| {
            access::sift_cm_has_predicate(index.cast(), o, eb)
        })?;
        if out.is_partial {
            return Ok(out);
        }
        out.jrnl_on = host_out(false, |o, eb| sift_r3_conn_jrnl_on_try(index, o, eb))?;
        if !out.jrnl_on {
            return Ok(out);
        }
        let ops = col_ops_res(index)?;
        let flags = access::sift_cm_format_flags(ops.cast_mut());
        let major = flags.major as u16;
        let (rk_p, _) = cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        let tctid = crate::host::agg::sift_rs_col_track_ctid(flags.tracks_addresses, rk);
        out.format_major = major;
        out.track_ctid = tctid;
        if major != COL_FORMAT2_MAJOR && !tctid {
            let key = crate::host::f1::row_key_attno_impl(index, heap)?;
            if key > 0 && attribute_info(cm_rel_info(heap).desc, key).not_null {
                out.key_not_null_validated = host_out(false, |o, eb| {
                    access::sift_cm_not_null(
                        u64::from(sift_cpg_rel_oid(heap)),
                        i64::from(key),
                        o,
                        eb,
                    )
                })?;
            }
        }
        Ok(out)
    }
}

pub unsafe fn sift_r3_conn_snap_xmin(snap: *mut HostSnap) -> u32 {
    unsafe { access::sift_cm_snapshot(snap.cast()).xmin as u32 }
}

pub unsafe fn sift_r3_conn_rel_is_f1_index_try(rel: *mut HostRel) -> Result<bool, SiftError> {
    unsafe {
        if sift_cpg_rel_kind(rel) as u8 != b'i' {
            return Ok(false);
        }
        let ops = col_ops_res(rel)?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16 != COL_FORMAT2_MAJOR)
    }
}

pub unsafe fn sift_r3_conn_jrnl_changed_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
    cap: u32,
    heap_rows: bool,
    out_keys: *mut c_void,
) -> Result<c_int, SiftError> {
    let c_res = unsafe {
        host_out(0i64, |res_out, eb| {
            access::sift_cm_journal_changed(
                index.cast(),
                heap.cast(),
                stamp.cast_mut().cast(),
                snap.cast(),
                u64::from(cap),
                heap_rows,
                out_keys,
                res_out,
                eb,
            )
        })
    }?;
    Ok(c_res as c_int)
}

pub unsafe fn sift_r3_conn_jrnl_unchanged_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut has_fn, mut unchanged) = (false, false);
        host_result!(access::sift_cm_unchanged(
            index.cast(),
            heap.cast(),
            stamp.cast_mut().cast(),
            snap.cast(),
            &mut has_fn,
            &mut unchanged
        ))?;
        if has_fn {
            return Ok(unchanged);
        }
        let cx = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_mcxt_create(
                sift_cpg_mcxt_current(),
                c"sift dimension journal".as_ptr(),
                true,
                o,
                eb,
            )
        })?;
        let old = sift_cpg_mcxt_switch(cx);
        let res = (|| -> Result<bool, SiftError> {
            let mut why = 0;
            crate::host::table::sift_rs_jrnl_vouches(heap, index, stamp.cast(), snap, &mut why)?;
            if why != SIFT_CONN_OK {
                return Ok(false);
            }
            let mut ins = 0u64;
            crate::host::table::sift_rs_jrnl_inserted_rows(
                heap,
                index,
                stamp.cast(),
                snap,
                &mut ins,
            )?;
            if ins != 0 {
                return Ok(false);
            }
            let mut keys = crate::scope::journal::SiftConnKeysC::default();
            crate::host::table::sift_rs_jrnl_changed(
                heap,
                index,
                stamp.cast(),
                snap,
                0,
                true,
                (&raw mut keys).cast(),
                &mut why,
            )?;
            Ok(why == SIFT_CONN_OK)
        })();
        sift_cpg_mcxt_switch(old);
        let mut deb = SiftErrBuf::default();
        let _ = crate::pg_prim::sift_host_pg_mcxt_delete(cx, &mut deb);
        res
    }
}

pub unsafe fn sift_r3_conn_collect_serving_cands_try(
    parent: *mut HostRel,
    key: i16,
) -> Result<(*mut CServingCandInfo, c_int), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let (oids, n) = crate::common::rel_index_oids(parent, &mut eb)
            .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let run = (|| -> Result<*mut CServingCandInfo, SiftError> {
            let cands = if n > 0 {
                crate::common::palloc_array::<CServingCandInfo>(n, true, &mut eb)
                    .map_err(|st| SiftError::from_err_buf(st, &eb))?
            } else {
                ptr::null_mut()
            };
            let mut deaf_str = ptr::null();
            crate::track::swap::sift_rs_col_track_deaf(parent, &mut deaf_str)?;
            let deaf = !deaf_str.is_null();
            for i in 0..n {
                let ioid = *oids.add(i);
                let idx = host_out(ptr::null_mut(), |o, eb| {
                    sift_cpg_index_open(ioid, ACCESS_SHARE_LOCK, o, eb)
                })?;
                let per_idx = (|| -> Result<(), SiftError> {
                    let info = cm_rel_info(idx);
                    let cand = &mut *cands.add(i);
                    cand.index_oid = ioid;
                    cand.is_sift_col = info.is_col;
                    cand.is_ready = info.ready_and_live;
                    cand.is_valid = info.valid;
                    cand.parent_track_deaf = deaf;
                    if !(cand.is_sift_col && cand.is_ready && cand.is_valid) {
                        return Ok(());
                    }
                    let (rk_p, _) = cm_opt_str_raw(idx, 21);
                    let rk = if rk_p.is_null() {
                        c"auto".as_ptr()
                    } else {
                        rk_p
                    };
                    let auto_or_off = crate::host::agg::sift_rs_col_conn_rk_auto_or_off(rk);
                    cand.track_changes =
                        cm_pstrdup(rk, &mut eb).map_err(|s| SiftError::from_err_buf(s, &eb))?;
                    if !auto_or_off {
                        for k in 0..info.nkeys as usize {
                            let aq = attribute_info(info.desc, (k + 1) as i16);
                            if core::ffi::CStr::from_ptr(aq.name).to_bytes()
                                == core::ffi::CStr::from_ptr(rk).to_bytes()
                            {
                                cand.tracks_key = *info.keys.add(k) == key;
                                break;
                            }
                        }
                    }
                    let mut ic_res = i64::from(key);
                    host_result!(access::sift_cm_index_column(idx.cast(), &mut ic_res))?;
                    cand.covers_key_col = ic_res != 0;
                    if auto_or_off && !deaf {
                        cand.f2_jid_uninspected_ok =
                            crate::host::f2_store::resolve_identity(parent, idx, key, false)?
                                .status
                                == 0;
                    }
                    if crate::host::agg::sift_rs_col_conn_cand_wants_major(
                        auto_or_off,
                        cand.f2_jid_uninspected_ok,
                        rk,
                        cand.covers_key_col,
                        cand.tracks_key,
                    ) {
                        let maj = cm_in_service_major(idx, &mut eb)
                            .map_err(|s| SiftError::from_err_buf(s, &eb))?;
                        cand.in_service_major = maj;
                        if maj != 0 {
                            let ops = host_out(ptr::null(), |o, eb| {
                                sift_rs_col_ops_of_major(maj, o, eb)
                            })?;
                            cand.accepts_auto_key =
                                access::sift_cm_format_flags(ops.cast_mut()).auto_key;
                            if maj == COL_FORMAT2_MAJOR {
                                cand.f2_jid_inspected_ok = crate::host::f2_store::resolve_identity(
                                    parent, idx, key, true,
                                )?
                                .status
                                    == 0;
                            }
                        }
                    }
                    Ok(())
                })();
                sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                per_idx?;
            }
            Ok(cands)
        })();
        if !oids.is_null() {
            sift_cpg_pfree(oids.cast());
        }
        run.map(|cands| (cands, n as c_int))
    }
}

pub unsafe fn sift_r3_conn_resolve_parent_rel_try(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftConnSpec,
    parent_out: *mut *mut HostRel,
    key_out: *mut i16,
) -> Result<c_int, SiftError> {
    unsafe {
        let hoid = sift_cpg_rel_oid(heap);
        let mut eb = SiftErrBuf::default();
        let poid = crate::common::resolve_scope_rel(
            hoid,
            (*spec).parent_schema,
            (*spec).parent_table,
            ACCESS_SHARE_LOCK,
            false,
            &mut eb,
        )
        .map_err(|st| SiftError::from_err_buf(st, &eb))?;
        let fk = sift_cpg_get_attnum(hoid, (*spec).fk);
        let fk_ok = if fk != 0 {
            let mut ic_res = i64::from(fk);
            host_result!(access::sift_cm_index_column(index.cast(), &mut ic_res))?;
            ic_res != 0
        } else {
            false
        };
        let fk_int = fk_ok
            && crate::host::f1::sift_conn_integer_type(
                attribute_info(cm_rel_info(heap).desc, fk).type_oid,
            );
        let mut ek =
            crate::host::agg::sift_rs_col_conn_parent_err(fk_ok, fk_int, poid == hoid, true, true);
        if ek == 0 {
            let parent = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_table_open(poid, ACCESS_SHARE_LOCK, o, eb)
            })?;
            *parent_out = parent;
            let plain = cm_rel_info(parent).plain_heap;
            let key_ok = if plain {
                let k = sift_cpg_get_attnum(poid, (*spec).parent_key);
                *key_out = k;
                k != 0
            } else {
                false
            };
            ek = crate::host::agg::sift_rs_col_conn_parent_err(true, true, false, plain, key_ok);
        }
        Ok(ek)
    }
}

pub unsafe fn sift_r3_conn_table_close_nolock_try(rel: *mut HostRel) {
    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
}

pub unsafe fn sift_r3_conn_major_of_try(indexoid: u32) -> Result<u16, SiftError> {
    unsafe {
        let idx = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_index_open(indexoid, ACCESS_SHARE_LOCK, o, eb)
        })?;
        let mut eb = SiftErrBuf::default();
        let res = cm_peek_format(idx, &mut eb);
        sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
        let (status, major, _) = res.map_err(|s| SiftError::from_err_buf(s, &eb))?;
        Ok(if status == SIFT_FMT_KNOWN as u64 {
            major
        } else {
            0
        })
    }
}

pub unsafe fn sift_r3_conn_rel_name_try(
    oid: u32,
    out: &mut *mut c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_lock_rel_name_try(oid, out, err) }
}

pub unsafe fn sift_r3_conn_format_major_try(index: *mut HostRel) -> Result<u16, SiftError> {
    unsafe {
        let ops = col_ops_res(index)?;
        Ok(access::sift_cm_format_flags(ops.cast_mut()).major as u16)
    }
}

pub unsafe fn sift_r3_conn_route_format1_precheck_try(
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<bool, SiftError> {
    unsafe {
        let (rk_p, _) = cm_opt_str_raw(index, 21);
        let rk = if rk_p.is_null() {
            c"auto".as_ptr()
        } else {
            rk_p
        };
        let (cn_p, _) = cm_opt_str_raw(index, 8);
        let cn = if cn_p.is_null() { c"".as_ptr() } else { cn_p };
        if crate::host::agg::sift_rs_col_is_scope_journal(rk, cn) {
            return Ok(true);
        }
        let (mut cc_i1, mut cc_p2, mut cc_u0) = (0i64, ptr::null_mut(), 0u64);
        host_result!(access::sift_cm_children(
            heap.cast(),
            index.cast(),
            &mut cc_p2,
            &mut cc_i1,
            &mut cc_u0
        ))?;
        let (n, arr, origin) = (cc_i1 as usize, cc_p2.cast::<u32>(), cc_u0 as u32);
        let found = (|| -> Result<bool, SiftError> {
            for i in 0..n {
                let child = *arr.add(i);
                let rel = host_out(ptr::null_mut(), |o, eb| {
                    access::sift_cm_get_relation(u64::from(child), o, eb)
                })?;
                let mut is_col = false;
                if !rel.is_null() {
                    let rinfo = cm_rel_info(rel.cast());
                    is_col = rinfo.am != rinfo.sift_am && rinfo.is_col;
                    let mut eb = SiftErrBuf::default();
                    let _ = access::sift_cm_close_relation(rel, &mut eb);
                }
                if is_col && sift_r3_conn_major_of_try(child)? == SIFT_FORMAT_MAJOR as u16 {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        if !arr.is_null() {
            sift_cpg_pfree(arr.cast());
        }
        if found? {
            return Ok(true);
        }
        if n > 0 {
            let mut eb = SiftErrBuf::default();
            let u = crate::scope::tramps::scope_users_vec(origin, &mut eb)
                .map_err(|s| SiftError::from_err_buf(s, &eb))?;
            return Ok(!u.is_empty());
        }
        Ok(false)
    }
}

sift_pg_base::pg_status! {
    pub fn sift_r3_conn_jrnl_on_try(index: *mut HostRel, out: *mut bool);
    pub fn sift_r3_conn_jrnl_inserted_rows_try(heap: *mut HostRel, index: *mut HostRel, from: *const SiftConnStampC, out_rows: *mut u64);
    pub fn sift_r3_conn_journal_alter_try(heap: *mut HostRel, index: *mut HostRel);
    pub fn sift_r3_conn_jrnl_take_try(heap: *mut HostRel, index: *mut HostRel, snap: *mut HostSnap, stamp: *mut SiftConnStampC, out_why: *mut c_int);
    pub fn sift_r3_conn_jrnl_vouches_try(heap: *mut HostRel, index: *mut HostRel, stamp: *const SiftConnStampC, snap: *mut HostSnap, out_why: *mut c_int);
    pub fn sift_r3_conn_specs_try(index: *mut HostRel, out_specs: *mut *mut CSiftConnSpecs);
}
