use crate::admin::{
    sift_rs_cache_stats, sift_rs_col_projection_filter_served, sift_rs_col_projection_index_sql,
    sift_rs_shared_memory,
};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FMT_KNOWN,
    SIFT_FORMAT_MAJOR, cm_in_service_major, cm_peek_format, cm_rel_info, sift_cpg_arg_bool,
    sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_rel_close,
    sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_result_row, sift_cpg_srf_put,
    sift_cpg_table_close, sift_cpg_table_open, sift_r3_conn_specs_try,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_unlock_oid_try, sift_r3_raise_err_try,
    sift_r3_require_stats_reader,
};
use crate::am::tramps::col_track_entry_try;
use crate::host::f1::sift_conn_why_name;
use crate::host::table::{
    sift_rs_col_build_lock, sift_rs_col_oid_format, sift_rs_col_ops_of_major,
    sift_rs_col_sql_requires_maintain, sift_rs_conn_serving_index,
};
use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;

const COL_SQL_SPACE: c_int = 0;
const COL_SQL_EXTENTS: c_int = 1;
const COL_SQL_SHRINK_HISTORY: c_int = 2;
const COL_SQL_INDEX_INFO: c_int = 3;
const COL_SQL_SEGMENTS: c_int = 4;
const COL_SQL_LEAVES: c_int = 5;
const COL_SQL_SECTIONS: c_int = 6;
const COL_SQL_VERIFY: c_int = 7;
const COL_SQL_MAINTAIN: c_int = 8;
const COL_SQL_MAINTENANCE_DUE: c_int = 9;
const COL_SQL_MAINTENANCE_STATUS: c_int = 10;
const COL_SQL_TRACKING: c_int = 11;
const COL_SQL_WORKER_STATE: c_int = 12;
const COL_SQL_WORKER_HISTORY: c_int = 13;
const COL_SQL_REFRESH: c_int = 14;
const COL_SQL_CLUSTERING: c_int = 15;
const COL_SQL_CHOICES: c_int = 16;

unsafe fn cstr_text(s: *const c_char) -> Result<usize, SiftError> {
    host_out(0usize, |out, eb| unsafe {
        crate::pg_prim::cstr_to_text_z(s, out, eb)
    })
}

fn sql_table_major(relid: u32) -> Result<u16, SiftError> {
    unsafe {
        let rel = host_out(ptr::null_mut(), |out, eb| {
            access::sift_cm_try_open(u64::from(relid), i64::from(ACCESS_SHARE_LOCK), out, eb)
        })?;
        if rel.is_null() {
            return Ok(0);
        }
        let res = (|| -> Result<u16, SiftError> {
            if sift_cpg_rel_kind(rel.cast()) as u8 != b'i'
                && host_out(false, |out, eb| access::sift_cm_is_table(rel, out, eb))?
            {
                return Ok(host_out(0u64, |out, eb| access::sift_cm_major(rel, out, eb))? as u16);
            }
            Ok(0)
        })();
        sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
        res
    }
}

fn sql_derived_am(relid: u32) -> Result<bool, SiftError> {
    let (mut u1, mut derived) = (0u64, false);
    unsafe {
        host_result!(access::sift_cm_derived_am(
            u64::from(relid),
            &mut u1,
            &mut derived
        ))?;
    }
    Ok(derived)
}

fn sql_resolve_major(indexoid: u32) -> Result<u16, SiftError> {
    unsafe {
        let derived = sql_derived_am(indexoid)?;
        let mut idx_maj = 0u16;
        if !derived {
            sift_rs_col_oid_format(indexoid, false, &mut idx_maj)?;
        }
        let tbl_maj = if !derived && idx_maj == 0 {
            sql_table_major(indexoid)?
        } else {
            0
        };
        Ok(sift_col_am::am_orch::resolve_sql_major(
            derived,
            idx_maj,
            tbl_maj,
            SIFT_FORMAT_MAJOR as u16,
            COL_FORMAT2_MAJOR,
        ))
    }
}

fn sql_require_acl(relid: u32, sql_fn: c_int) -> Result<(), SiftError> {
    unsafe {
        host_result!(access::sift_cm_check_acl(
            u64::from(relid),
            sift_rs_col_sql_requires_maintain(sql_fn)
        ))
    }
}

unsafe fn sql_dispatch(sql_fn: c_int, fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let relid = sift_cpg_arg_oid(fcinfo, 0);
        sql_require_acl(relid, sql_fn)?;
        let major = if sql_fn == COL_SQL_SECTIONS && sql_derived_am(relid)? {
            COL_FORMAT2_MAJOR
        } else {
            sql_resolve_major(relid)?
        };
        let res = host_out(0u64, |out, eb| {
            access::sift_cm_sql_callback(
                false,
                u64::from(relid),
                u64::from(major),
                i64::from(sql_fn),
                fcinfo.cast(),
                out,
                eb,
            )
        })?;
        Ok(res as usize)
    }
}

unsafe fn sql_dispatch_stored(
    sql_fn: c_int,
    fcinfo: *mut HostCallInfo,
    isnull: *mut bool,
) -> Result<usize, SiftError> {
    unsafe {
        let relid = sift_cpg_arg_oid(fcinfo, 0);
        sql_require_acl(relid, sql_fn)?;
        let open_locked = || -> Result<*mut c_void, SiftError> {
            let mut eb = SiftErrBuf::default();
            match crate::common::try_open_rel_op(relid, NO_LOCK, &mut eb) {
                Ok(r) => {
                    if r.is_null() {
                        let _ = sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, &mut eb);
                    }
                    Ok(r)
                }
                Err(st) => {
                    let mut ueb = SiftErrBuf::default();
                    let _ = sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, &mut ueb);
                    Err(SiftError::from_err_buf(st, &eb))
                }
            }
        };
        let rel = if sql_fn == COL_SQL_CHOICES {
            host_result!(access::sift_cm_lock_oid(
                u64::from(relid),
                i64::from(ACCESS_SHARE_LOCK)
            ))?;
            open_locked()?
        } else if host_out(false, |out, eb| {
            sift_r3_lock_conditional_oid_try(relid, ACCESS_SHARE_LOCK, out, eb)
        })? {
            open_locked()?
        } else {
            ptr::null_mut()
        };
        if rel.is_null() && sql_fn != COL_SQL_CHOICES {
            host_result!(access::sift_cm_check_relation(
                u64::from(relid),
                ptr::null_mut(),
                false,
                ptr::null_mut(),
                false
            ))?;
            *isnull = true;
            return Ok(0);
        }
        let mut major = SIFT_FORMAT_MAJOR as u16;
        if !rel.is_null() {
            let inspect = (|| -> Result<(), SiftError> {
                let (mut b0, mut b1, mut b2, mut p1) = (false, false, false, ptr::null_mut());
                host_result!(access::sift_cm_storage_info(
                    rel, &mut b0, &mut b1, &mut b2, &mut p1
                ))?;
                if b0 {
                    if sql_fn == COL_SQL_CHOICES && b1 {
                        let rname = sift_pg_base::cstr::cstr_lossy(sift_cpg_rel_name(rel.cast()));
                        let aname = sift_pg_base::cstr::cstr_lossy(p1.cast());
                        let msg = std::ffi::CString::new(format!("\"{rname}\" is a {aname} index"))
                            .unwrap();
                        return host_result!(sift_r3_raise_err_try(
                            8,
                            msg.as_ptr(),
                            ptr::null(),
                            ptr::null()
                        ));
                    }
                    if b2 {
                        let mut eb = SiftErrBuf::default();
                        let (status, m, _) = cm_peek_format(rel.cast(), &mut eb)
                            .map_err(|s| SiftError::from_err_buf(s, &eb))?;
                        if status == SIFT_FMT_KNOWN as u64 {
                            major = m;
                        }
                    }
                }
                Ok(())
            })();
            sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
            inspect?;
        }
        let res = host_out(0u64, |out, eb| {
            access::sift_cm_sql_callback(
                true,
                u64::from(relid),
                u64::from(major),
                i64::from(sql_fn),
                fcinfo.cast(),
                out,
                eb,
            )
        })?;
        Ok(res as usize)
    }
}

pub unsafe fn conn_fill_none_try(
    idx: *mut sift_abi::HostRel,
    fcinfo: *mut HostCallInfo,
) -> Result<(), SiftError> {
    unsafe {
        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        let sp = host_out(ptr::null_mut(), |out, eb| {
            sift_r3_conn_specs_try(idx, out, eb)
        })?;
        if !sp.is_null() {
            let nl = [false; 3];
            for c in 0..((*sp).n as usize) {
                let v: [usize; 3] = [c + 1, 0, 0];
                host_result!(sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr()))?;
            }
        }
        Ok(())
    }
}

unsafe fn sql_open_inspect(oid: u32) -> Result<*mut c_void, SiftError> {
    host_out(ptr::null_mut(), |out, eb| unsafe {
        access::sift_cm_open_inspect(u64::from(oid), out, eb)
    })
}

unsafe fn sql_open_inspect_major(
    fcinfo: *mut HostCallInfo,
) -> Result<(*mut c_void, u16), SiftError> {
    unsafe {
        let idx = sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0))?;
        let mut eb = SiftErrBuf::default();
        match cm_in_service_major(idx.cast(), &mut eb) {
            Ok(m) => Ok((idx, m)),
            Err(st) => {
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                Err(SiftError::from_err_buf(st, &eb))
            }
        }
    }
}

unsafe fn sql_conn_state(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let (idx, major) = sql_open_inspect_major(fcinfo)?;
        let hoid = cm_rel_info(idx.cast()).heap_oid;
        let heap = match host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_table_open(hoid, ACCESS_SHARE_LOCK, out, eb)
        }) {
            Ok(h) => h,
            Err(e) => {
                sift_cpg_index_close(idx.cast(), NO_LOCK);
                return Err(e);
            }
        };
        let state = (|| -> Result<(u64, u64, i32, [bool; 3]), SiftError> {
            if major == 0 {
                return Ok((0, 0, SIFT_CONN_NO_JOURNAL, [true, true, false]));
            }
            let (mut b1, mut i1, mut u1, mut u2) = (false, 0i64, 0u64, 0u64);
            host_result!(access::sift_cm_journal_state(
                u64::from(major),
                idx,
                false,
                heap.cast(),
                &mut u1,
                &mut b1,
                &mut i1,
                &mut u2
            ))?;
            Ok((u1, u2, i1 as i32, [!b1, !b1, false]))
        })();
        sift_cpg_table_close(heap, NO_LOCK);
        sift_cpg_index_close(idx.cast(), NO_LOCK);
        let (lin, recs, why, nulls) = state?;
        let vals: [usize; 3] = [
            lin as usize,
            recs as usize,
            cstr_text(sift_conn_why_name(why))?,
        ];
        host_out(0usize, |out, eb| {
            sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), out, eb)
        })
    }
}

unsafe fn sql_conn_fill(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let (idx, major) = sql_open_inspect_major(fcinfo)?;
        let res = if major == 0 {
            conn_fill_none_try(idx.cast(), fcinfo).map(|()| 0)
        } else {
            let (mut b1, mut i1, mut u1, mut u2) = (false, 0i64, 0u64, 0u64);
            host_result!(access::sift_cm_journal_state(
                u64::from(major),
                idx,
                true,
                fcinfo.cast(),
                &mut u1,
                &mut b1,
                &mut i1,
                &mut u2
            ))
            .map(|()| u1 as usize)
        };
        sift_cpg_index_close(idx.cast(), NO_LOCK);
        res
    }
}

unsafe fn sql_conn_list(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let idx = sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0))?;
        let run = (|| -> Result<(), SiftError> {
            let rsi = crate::pg_prim::init_srf(fcinfo)?;
            let sp = host_out(ptr::null_mut(), |out, eb| {
                sift_r3_conn_specs_try(idx.cast(), out, eb)
            })?;
            if sp.is_null() {
                return Ok(());
            }
            let hoid = cm_rel_info(idx.cast()).heap_oid;
            let (n, auto) = ((*sp).n as usize, (*sp).automatic);
            for i in 0..n {
                let s = (*sp).c[i];
                let poid = host_out(0u64, |out, eb| {
                    access::sift_cm_relation_oid(
                        u64::from(hoid),
                        (*s).parent_schema.cast(),
                        (*s).parent_table.cast(),
                        i64::from(NO_LOCK),
                        true,
                        out,
                        eb,
                    )
                })? as u32;
                let mut eb = SiftErrBuf::default();
                let (st_k, m, _) = cm_peek_format(idx.cast(), &mut eb)
                    .map_err(|e| SiftError::from_err_buf(e, &eb))?;
                let maj = if st_k == SIFT_FMT_KNOWN as u64 { m } else { 0 };
                let mut pidx = 0u32;
                if poid != 0 && maj != 0 {
                    let parent = host_out(ptr::null_mut(), |out, eb| {
                        access::sift_cm_try_open(
                            u64::from(poid),
                            i64::from(ACCESS_SHARE_LOCK),
                            out,
                            eb,
                        )
                    })?;
                    if !parent.is_null() {
                        let srv = if cm_rel_info(parent.cast()).plain_heap {
                            let key = sift_cpg_get_attnum(poid, (*s).parent_key);
                            if key != 0 {
                                host_result!(sift_rs_conn_serving_index(
                                    parent.cast(),
                                    key,
                                    maj,
                                    &mut pidx
                                ))
                            } else {
                                Ok(())
                            }
                        } else {
                            Ok(())
                        };
                        sift_cpg_table_close(parent.cast(), NO_LOCK);
                        srv?;
                    }
                }
                let txt_p = host_out(ptr::null_mut(), |out, eb| {
                    access::sift_cm_connection_text(s.cast(), out, eb)
                })?;
                let v: [usize; 5] = [
                    i + 1,
                    cstr_text((*s).fk)?,
                    cstr_text(txt_p.cast())?,
                    pidx as usize,
                    auto as usize,
                ];
                let nl = [false, false, false, pidx == 0, false];
                host_result!(sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr()))?;
            }
            Ok(())
        })();
        sift_cpg_index_close(idx.cast(), NO_LOCK);
        run.map(|()| 0)
    }
}

unsafe fn sql_proj_index_sql(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        for (i, nm) in [(0, "index"), (1, "source"), (2, "leaves"), (5, "conc")] {
            if sift_cpg_arg_isnull(fcinfo, i) {
                let msg = std::ffi::CString::new(format!(
                    "sift._projection_index_sql: the argument {nm} must not be NULL"
                ))
                .unwrap();
                host_result!(sift_r3_raise_err_try(
                    20,
                    msg.as_ptr(),
                    ptr::null(),
                    ptr::null()
                ))?;
            }
        }
        let arr_d = access::sift_cm_call_info(fcinfo.cast(), 2).argument as usize;
        let (mut elemtype, mut elems, mut nulls, mut n) =
            (0u32, ptr::null_mut(), ptr::null_mut(), 0);
        host_result!(
            crate::am::index_options::sift_r3_pred_deconstruct_array_try(
                arr_d,
                &mut elemtype,
                &mut elems,
                &mut nulls,
                &mut n
            )
        )?;
        let leaves = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_palloc(
                sift_cpg_mcxt_current().cast(),
                (n.max(1) as usize) * core::mem::size_of::<*const c_char>(),
                false,
                out,
                eb,
            )
        })?
        .cast::<*const c_char>();
        for i in 0..n as usize {
            if *nulls.add(i) {
                *leaves.add(i) = c"".as_ptr();
            } else {
                let (ptr_s, len_s) =
                    crate::am::index_options::sift_r3_pred_text_datum_bytes_try(*elems.add(i))?;
                let buf = host_out(ptr::null_mut(), |out, eb| {
                    sift_cpg_palloc(
                        sift_cpg_mcxt_current().cast(),
                        len_s as usize + 1,
                        false,
                        out,
                        eb,
                    )
                })?;
                sift_pg_base::guard::copy_opt(
                    ptr_s.cast::<u8>(),
                    buf.cast::<u8>(),
                    len_s.max(0) as usize,
                );
                *buf.cast::<u8>().add(len_s as usize) = 0;
                *leaves.add(i) = buf.cast();
            }
        }
        let idx_name = host_out(ptr::null_mut(), |out, eb| {
            sift_cpg_arg_cstr(fcinfo, 0, out, eb)
        })?;
        let mut eb = SiftErrBuf::default();
        let opt_s = crate::common::arg_cstr_opt(fcinfo, 3, &mut eb)
            .map_err(|s| SiftError::from_err_buf(s, &eb))?;
        let flt_s = crate::common::arg_cstr_opt(fcinfo, 4, &mut eb)
            .map_err(|s| SiftError::from_err_buf(s, &eb))?;
        let leaf_slice = sift_pg_base::guard::opt_slice(leaves, n.max(0) as usize);
        let out_sql = sift_rs_col_projection_index_sql(
            idx_name,
            sift_cpg_arg_oid(fcinfo, 1),
            leaf_slice,
            opt_s,
            flt_s,
            sift_cpg_arg_bool(fcinfo, 5),
        )?;
        cstr_text(out_sql)
    }
}

unsafe fn sql_track_old_rows(fcinfo: *mut HostCallInfo) -> Result<usize, SiftError> {
    unsafe {
        let info = access::sift_cm_trigger_info(fcinfo.cast());
        let mut ops = if info.trigger {
            let mut eb = SiftErrBuf::default();
            let e = col_track_entry_try(info.trigger_oid as u32, &mut eb)
                .map_err(|s| SiftError::from_err_buf(s, &eb))?;
            (*e).ops
        } else {
            info.format_one
        };
        if ops.is_null() {
            let maj = if info.row {
                COL_FORMAT2_MAJOR
            } else {
                SIFT_FORMAT_MAJOR as u16
            };
            host_result!(sift_rs_col_ops_of_major(maj, &mut ops))?;
        }
        let res = host_out(0u64, |out, eb| {
            access::sift_cm_track_trigger(ops.cast_mut(), fcinfo.cast(), out, eb)
        })?;
        Ok(res as usize)
    }
}

fn dispatch_sql_fn(id: i32) -> Option<c_int> {
    Some(match id {
        20 => COL_SQL_TRACKING,
        22 => COL_SQL_CLUSTERING,
        25 => COL_SQL_SECTIONS,
        27 => COL_SQL_SPACE,
        28 => COL_SQL_EXTENTS,
        29 => COL_SQL_SHRINK_HISTORY,
        30 => COL_SQL_INDEX_INFO,
        31 => COL_SQL_SEGMENTS,
        32 => COL_SQL_LEAVES,
        33 => COL_SQL_VERIFY,
        34 => COL_SQL_MAINTAIN,
        35 => COL_SQL_MAINTENANCE_DUE,
        36 => COL_SQL_MAINTENANCE_STATUS,
        _ => return None,
    })
}

pub unsafe extern "C" fn sift_rs_col_am_sql_dispatch(
    id: i32,
    fcinfo: *mut HostCallInfo,
    out: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = 0;
        *isnull = false;
        if (40..=46).contains(&id) {
            return crate::guard::run_ffi(err, || {
                crate::names::names_sql_dispatch(id, fcinfo, out, isnull)
            });
        }
        if id == 7 {
            *isnull = true;
            return sift_rs_col_build_lock(fcinfo, err);
        }
        crate::guard::run_ffi(err, || {
            match id {
                1 => {
                    let scope =
                        host_out(ptr::null_mut(), |o, eb| sift_cpg_arg_cstr(fcinfo, 0, o, eb))?;
                    sift_rs_cache_stats(fcinfo, scope)?;
                }
                2 => sift_rs_shared_memory(fcinfo)?,
                3 => {
                    host_result!(sift_r3_require_stats_reader(
                        c"sift.shared_memory_pools()".as_ptr()
                    ))?;
                    crate::pg_prim::init_srf(fcinfo)?;
                }
                4 => {
                    crate::pg_prim::init_srf(fcinfo)?;
                }
                5 => {
                    let flt =
                        host_out(ptr::null_mut(), |o, eb| sift_cpg_arg_cstr(fcinfo, 1, o, eb))?;
                    let mut res = false;
                    sift_rs_col_projection_filter_served(
                        sift_cpg_arg_oid(fcinfo, 0),
                        flt,
                        sift_cpg_arg_oid(fcinfo, 2),
                        &mut res,
                    )?;
                    *out = res as usize;
                }
                6 => *out = sql_proj_index_sql(fcinfo)?,
                8 => *out = sql_conn_state(fcinfo)?,
                9 => *out = sql_conn_fill(fcinfo)?,
                10 => *out = sql_conn_list(fcinfo)?,
                21 => {
                    if sift_cpg_arg_isnull(fcinfo, 0) {
                        *isnull = true;
                    } else {
                        *out = sql_dispatch(COL_SQL_REFRESH, fcinfo)?;
                    }
                }
                23 => *out = sql_dispatch_stored(COL_SQL_CHOICES, fcinfo, isnull)?,
                24 => *out = sql_track_old_rows(fcinfo)?,
                26 => {
                    if sift_cpg_arg_isnull(fcinfo, 0) || sift_cpg_arg_oid(fcinfo, 0) == 0 {
                        *isnull = true;
                    } else if sql_derived_am(sift_cpg_arg_oid(fcinfo, 0))? {
                        *out = sql_dispatch_stored(COL_SQL_WORKER_STATE, fcinfo, isnull)?;
                    } else {
                        *out = sql_dispatch(COL_SQL_WORKER_STATE, fcinfo)?;
                    }
                }
                37 => *out = sql_dispatch_stored(COL_SQL_WORKER_HISTORY, fcinfo, isnull)?,
                _ => {
                    let Some(sql_fn) = dispatch_sql_fn(id) else {
                        return Err(SiftError::invalid("unknown sift_col sql dispatch id"));
                    };
                    *out = sql_dispatch(sql_fn, fcinfo)?;
                }
            }
            Ok(())
        })
    }
}
