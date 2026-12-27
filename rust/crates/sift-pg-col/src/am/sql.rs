//! SQL entry-point dispatcher for col admin, connection, and inspection SQL functions.

use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::admin::{
    sift_rs_cache_stats, sift_rs_col_projection_filter_served, sift_rs_col_projection_index_sql,
    sift_rs_shared_memory,
};
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FMT_KNOWN,
    SIFT_FORMAT_MAJOR, cm_in_service_major, cm_peek_format, cm_rel_info, sift_cpg_arg_bool,
    sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_rel_close,
    sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put,
    sift_cpg_table_close, sift_cpg_table_open, sift_r3_conn_specs_try,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_unlock_oid_try, sift_r3_raise_err_try,
    sift_r3_require_stats_reader,
};
use crate::am::tramps::col_track_entry_try;
use crate::host::agg::sift_rs_col_sql_resolve_major;
use crate::host::f1::sift_conn_why_name;
use crate::host::table::{
    sift_rs_col_build_lock, sift_rs_col_oid_format, sift_rs_col_ops_of_major,
    sift_rs_col_sql_requires_maintain, sift_rs_conn_serving_index,
};

use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};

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

unsafe fn sql_table_major(relid: u32, err: *mut SiftErrBuf) -> Result<u16, SiftStatus> {
    let mut oc_res = ptr::null_mut();
    let st = unsafe {
        access::sift_cm_try_open(relid as u64, ACCESS_SHARE_LOCK as i64, &mut oc_res, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let rel = oc_res;
    if rel.is_null() {
        return Ok(0);
    }
    let mut major = 0u16;
    let mut res_st = SiftStatus::Ok;
    if unsafe { sift_cpg_rel_kind(rel.cast()) } as u8 != b'i' {
        let mut tc_res: bool = false;
        res_st = unsafe { access::sift_cm_is_table(rel, &mut tc_res, err) };
        if res_st == SiftStatus::Ok && tc_res {
            let mut mc_res: u64 = 0;
            res_st = unsafe { access::sift_cm_major(rel, &mut mc_res, err) };
            if res_st == SiftStatus::Ok {
                major = mc_res as u16;
            }
        }
    }
    unsafe { sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK) };
    if res_st != SiftStatus::Ok {
        Err(res_st)
    } else {
        Ok(major)
    }
}

pub unsafe fn sql_resolve_major(indexoid: u32, err: *mut SiftErrBuf) -> Result<u16, SiftStatus> {
    let mut amc_b0: bool = false;
    let mut amc_u1: u64 = 0;
    let st = unsafe { access::sift_cm_derived_am(indexoid as u64, &mut amc_u1, &mut amc_b0, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let derived = amc_b0;
    let mut idx_maj = 0u16;
    if !derived {
        let st = unsafe {
            crate::guard::run_ffi(err, || {
                sift_rs_col_oid_format(indexoid, false, &mut idx_maj)
            })
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    let tbl_maj = if !derived && idx_maj == 0 {
        unsafe { sql_table_major(indexoid, err) }?
    } else {
        0
    };
    Ok(sift_rs_col_sql_resolve_major(
        derived,
        idx_maj,
        tbl_maj,
        SIFT_FORMAT_MAJOR as u16,
        COL_FORMAT2_MAJOR,
    ))
}

unsafe fn sql_require_acl(relid: u32, sql_fn: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        access::sift_cm_check_acl(relid as u64, sift_rs_col_sql_requires_maintain(sql_fn), err)
    }
}

unsafe fn sql_dispatch(
    sql_fn: c_int,
    fcinfo: *mut HostCallInfo,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    crate::try_status!(unsafe { sql_require_acl(relid, sql_fn, err) });
    let major = if sql_fn == COL_SQL_SECTIONS {
        let mut amc_b0: bool = false;
        let mut amc_u1: u64 = 0;
        crate::try_status!(unsafe {
            access::sift_cm_derived_am(relid as u64, &mut amc_u1, &mut amc_b0, err)
        });
        if amc_b0 {
            COL_FORMAT2_MAJOR
        } else {
            match unsafe { sql_resolve_major(relid, err) } {
                Ok(m) => m,
                Err(s) => return s,
            }
        }
    } else {
        match unsafe { sql_resolve_major(relid, err) } {
            Ok(m) => m,
            Err(s) => return s,
        }
    };
    let mut sc_res: u64 = 0;
    let st = unsafe {
        access::sift_cm_sql_callback(
            false,
            relid as u64,
            major as u64,
            sql_fn as i64,
            fcinfo.cast(),
            &mut sc_res,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *out = sc_res as usize;
    }
    st
}

unsafe fn sql_dispatch_stored(
    sql_fn: c_int,
    fcinfo: *mut HostCallInfo,
    out: &mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let relid = sift_cpg_arg_oid(fcinfo, 0);
        let st = sql_require_acl(relid, sql_fn, err);
        sift_pg_base::try_status!(st);
        let open_locked = || -> Result<*mut c_void, SiftStatus> {
            let r = match crate::common::try_open_rel_op(relid, NO_LOCK, err) {
                Ok(r) => r,
                Err(st) => {
                    let _ = sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err);
                    return Err(st);
                }
            };
            if r.is_null() {
                let _ = sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err);
            }
            Ok(r)
        };
        let mut rel = ptr::null_mut();
        if sql_fn == COL_SQL_CHOICES {
            let st = access::sift_cm_lock_oid(relid as u64, ACCESS_SHARE_LOCK as i64, err);
            sift_pg_base::try_status!(st);
            rel = match open_locked() {
                Ok(r) => r,
                Err(st) => return st,
            };
        } else {
            let mut got = false;
            let st = sift_r3_lock_conditional_oid_try(relid, ACCESS_SHARE_LOCK, &mut got, err);
            sift_pg_base::try_status!(st);
            if got {
                rel = match open_locked() {
                    Ok(r) => r,
                    Err(st) => return st,
                };
            }
        }
        if rel.is_null() && sql_fn != COL_SQL_CHOICES {
            let ec_heapallindexed: bool = false;
            let ec_p0: *mut c_void = ptr::null_mut();
            let ec_p1: *mut c_void = ptr::null_mut();
            crate::try_status!(access::sift_cm_check_relation(
                relid as u64,
                ec_p1,
                false,
                ec_p0,
                ec_heapallindexed,
                err,
            ));
            *isnull = true;
            return SiftStatus::Ok;
        }
        let mut major = SIFT_FORMAT_MAJOR as u16;
        if !rel.is_null() {
            let mut ac_b0: bool = false;
            let mut ac_b1: bool = false;
            let mut ac_b2: bool = false;
            let mut ac_p1 = ptr::null_mut();
            let st = access::sift_cm_storage_info(
                rel, &mut ac_b0, &mut ac_b1, &mut ac_b2, &mut ac_p1, err,
            );
            if st != SiftStatus::Ok {
                sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
                return st;
            }
            if ac_b0 {
                if sql_fn == COL_SQL_CHOICES && ac_b1 {
                    let rname =
                        core::ffi::CStr::from_ptr(sift_cpg_rel_name(rel.cast())).to_string_lossy();
                    let aname = core::ffi::CStr::from_ptr(ac_p1.cast()).to_string_lossy();
                    let msg =
                        std::ffi::CString::new(std::format!("\"{rname}\" is a {aname} index"))
                            .unwrap();
                    sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
                    return sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null(), err);
                }
                if ac_b2 {
                    match cm_peek_format(rel.cast(), err) {
                        Ok((status, m, _)) => {
                            if status == SIFT_FMT_KNOWN as u64 {
                                major = m;
                            }
                        }
                        Err(s) => {
                            sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
                            return s;
                        }
                    }
                }
            }
            sift_cpg_rel_close(rel.cast(), ACCESS_SHARE_LOCK);
        }
        let mut sc_res: u64 = 0;
        let st = access::sift_cm_sql_callback(
            true,
            u64::from(relid),
            u64::from(major),
            i64::from(sql_fn),
            fcinfo.cast(),
            &mut sc_res,
            err,
        );
        if st == SiftStatus::Ok {
            *out = sc_res as usize;
        }
        st
    }
}

pub unsafe fn conn_fill_none_try(
    idx: *mut sift_abi::HostRel,
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    crate::try_status!(unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) });
    let mut sp = ptr::null_mut();
    crate::try_status!(unsafe { sift_r3_conn_specs_try(idx, &mut sp, err) });
    if !sp.is_null() {
        let n = unsafe { (*sp).n } as usize;
        for c in 0..n {
            let v: [usize; 3] = [c + 1, 0, 0];
            let nl = [false; 3];
            crate::try_status!(unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), err) });
        }
    }
    SiftStatus::Ok
}

unsafe fn sql_open_inspect(oid: u32, err: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    let mut c_res = ptr::null_mut();
    let st = unsafe { access::sift_cm_open_inspect(oid as u64, &mut c_res, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(c_res)
    }
}

unsafe fn sql_open_inspect_major(
    fcinfo: *mut HostCallInfo,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, u16), SiftStatus> {
    let idx = unsafe { sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0), err) }?;
    match unsafe { cm_in_service_major(idx.cast(), err) } {
        Ok(m) => Ok((idx, m)),
        Err(st) => {
            unsafe { sift_cpg_index_close(idx.cast(), NO_LOCK) };
            Err(st)
        }
    }
}

unsafe fn sql_conn_state(
    fcinfo: *mut HostCallInfo,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (idx, major) = match unsafe { sql_open_inspect_major(fcinfo, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let hoid = unsafe { cm_rel_info(idx.cast()) }.heap_oid;
    let mut heap = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE_LOCK, &mut heap, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_index_close(idx.cast(), NO_LOCK) };
        return st;
    }
    let mut nulls = [true, true, false];
    let (mut lin, mut recs) = (0u64, 0u64);
    let mut why = SIFT_CONN_NO_JOURNAL;
    let mut run_st = SiftStatus::Ok;
    if major != 0 {
        let mut jc_b1: bool = false;
        let mut jc_i1: i64 = 0;
        let mut jc_u1: u64 = 0;
        let mut jc_u2: u64 = 0;
        run_st = unsafe {
            access::sift_cm_journal_state(
                major as u64,
                idx,
                false,
                heap.cast(),
                &mut jc_u1,
                &mut jc_b1,
                &mut jc_i1,
                &mut jc_u2,
                err,
            )
        };
        if run_st == SiftStatus::Ok {
            nulls[0] = !jc_b1;
            nulls[1] = !jc_b1;
            why = jc_i1 as c_int;
            lin = jc_u1;
            recs = jc_u2;
        }
    }
    unsafe {
        sift_cpg_table_close(heap, NO_LOCK);
        sift_cpg_index_close(idx.cast(), NO_LOCK);
    }
    sift_pg_base::try_status!(run_st);
    let mut why_d = 0usize;
    let st = unsafe { crate::pg_prim::cstr_to_text_z(sift_conn_why_name(why), &mut why_d, err) };
    sift_pg_base::try_status!(st);
    let vals: [usize; 3] = [lin as usize, recs as usize, why_d];
    unsafe { sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), out, err) }
}

unsafe fn sql_conn_fill(
    fcinfo: *mut HostCallInfo,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (idx, major) = match unsafe { sql_open_inspect_major(fcinfo, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = if major == 0 {
        *out = 0;
        unsafe { conn_fill_none_try(idx.cast(), fcinfo, err) }
    } else {
        let mut jc_b1: bool = false;
        let mut jc_i1: i64 = 0;
        let mut jc_u1: u64 = 0;
        let mut jc_u2: u64 = 0;
        let s = unsafe {
            access::sift_cm_journal_state(
                major as u64,
                idx,
                true,
                fcinfo.cast(),
                &mut jc_u1,
                &mut jc_b1,
                &mut jc_i1,
                &mut jc_u2,
                err,
            )
        };
        if s == SiftStatus::Ok {
            *out = jc_u1 as usize;
        }
        s
    };
    unsafe { sift_cpg_index_close(idx.cast(), NO_LOCK) };
    st
}

unsafe fn sql_conn_list(
    fcinfo: *mut HostCallInfo,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let idx = match sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0), err) {
            Ok(r) => r,
            Err(st) => return st,
        };
        let mut rsi = ptr::null_mut();
        let st = sift_cpg_srf_init(fcinfo, &mut rsi, err);
        if st != SiftStatus::Ok {
            sift_cpg_index_close(idx.cast(), NO_LOCK);
            return st;
        }
        let mut sp = ptr::null_mut();
        let st = sift_r3_conn_specs_try(idx.cast(), &mut sp, err);
        if st != SiftStatus::Ok {
            sift_cpg_index_close(idx.cast(), NO_LOCK);
            return st;
        }
        let hoid = cm_rel_info(idx.cast()).heap_oid;
        let mut run_st = SiftStatus::Ok;
        if !sp.is_null() {
            let n = (*sp).n as usize;
            let auto = (*sp).automatic;
            for i in 0..n {
                let s = (*sp).c[i];
                let mut rc_res: u64 = 0;
                run_st = access::sift_cm_relation_oid(
                    hoid as u64,
                    { (*s).parent_schema }.cast(),
                    { (*s).parent_table }.cast(),
                    NO_LOCK as i64,
                    true,
                    &mut rc_res,
                    err,
                );
                if run_st != SiftStatus::Ok {
                    break;
                }
                let poid = rc_res as u32;
                let mut pidx = 0u32;
                let maj = match cm_peek_format(idx.cast(), err) {
                    Ok((st_k, m, _)) => {
                        if st_k == SIFT_FMT_KNOWN as u64 {
                            m
                        } else {
                            0
                        }
                    }
                    Err(e) => {
                        run_st = e;
                        break;
                    }
                };
                if poid != 0 && maj != 0 {
                    let mut oc_res = ptr::null_mut();
                    run_st = access::sift_cm_try_open(
                        poid as u64,
                        ACCESS_SHARE_LOCK as i64,
                        &mut oc_res,
                        err,
                    );
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    if !oc_res.is_null() {
                        let parent = oc_res;
                        if cm_rel_info(parent.cast()).plain_heap {
                            let key = sift_cpg_get_attnum(poid, (*s).parent_key);
                            if key != 0 {
                                run_st =
                                    sift_rs_conn_serving_index(parent, key, maj, &mut pidx, err);
                            }
                        }
                        sift_cpg_table_close(parent.cast(), NO_LOCK);
                        if run_st != SiftStatus::Ok {
                            break;
                        }
                    }
                }
                let mut tc_res = ptr::null_mut();
                run_st = access::sift_cm_connection_text(s.cast(), &mut tc_res, err);
                if run_st != SiftStatus::Ok {
                    break;
                }
                let (mut fk_d, mut txt_d) = (0usize, 0usize);
                run_st = crate::pg_prim::cstr_to_text_z((*s).fk, &mut fk_d, err);
                if run_st != SiftStatus::Ok {
                    break;
                }
                run_st = crate::pg_prim::cstr_to_text_z(tc_res.cast(), &mut txt_d, err);
                if run_st != SiftStatus::Ok {
                    break;
                }
                let v: [usize; 5] = [i + 1, fk_d, txt_d, pidx as usize, auto as usize];
                let nl = [false, false, false, pidx == 0, false];
                run_st = sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), err);
                if run_st != SiftStatus::Ok {
                    break;
                }
            }
        }

        sift_cpg_index_close(idx.cast(), NO_LOCK);
        *out = 0;

        run_st
    }
}

unsafe fn sql_proj_index_sql(
    fcinfo: *mut HostCallInfo,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        for (i, nm) in [(0, "index"), (1, "source"), (2, "leaves"), (5, "conc")] {
            if sift_cpg_arg_isnull(fcinfo, i) {
                let msg = std::ffi::CString::new(std::format!(
                    "sift._projection_index_sql: the argument {nm} must not be NULL"
                ))
                .unwrap();
                return sift_r3_raise_err_try(20, msg.as_ptr(), ptr::null(), ptr::null(), err);
            }
        }

        let call_info = access::sift_cm_call_info(fcinfo.cast(), 2);
        let arr_d = call_info.argument as usize;
        let mut elemtype = 0u32;
        let mut elems = ptr::null_mut();
        let mut nulls = ptr::null_mut();
        let mut n = 0;
        crate::try_status!(
            crate::am::index_options::sift_r3_pred_deconstruct_array_try(
                arr_d,
                &mut elemtype,
                &mut elems,
                &mut nulls,
                &mut n,
                err,
            )
        );
        let mut leaves_p = ptr::null_mut();
        crate::try_status!(sift_cpg_palloc(
            sift_cpg_mcxt_current().cast(),
            (n.max(1) as usize) * core::mem::size_of::<*const c_char>(),
            false,
            &mut leaves_p,
            err,
        ));
        let leaves = leaves_p.cast::<*const c_char>();
        for i in 0..n as usize {
            if *nulls.add(i) {
                *leaves.add(i) = c"".as_ptr();
            } else {
                let mut ptr_s = ptr::null();
                let mut len_s = 0;
                crate::try_status!(crate::am::index_options::sift_r3_pred_text_datum_bytes_try(
                    *elems.add(i),
                    &mut ptr_s,
                    &mut len_s,
                    err,
                ));
                let mut buf = ptr::null_mut();
                crate::try_status!(sift_cpg_palloc(
                    sift_cpg_mcxt_current().cast(),
                    len_s as usize + 1,
                    false,
                    &mut buf,
                    err,
                ));

                ptr::copy_nonoverlapping(ptr_s.cast::<u8>(), buf.cast::<u8>(), len_s as usize);
                *buf.cast::<u8>().add(len_s as usize) = 0;
                *leaves.add(i) = buf.cast();
            }
        }
        let mut idx_name = ptr::null_mut();
        let st = sift_cpg_arg_cstr(fcinfo, 0, &mut idx_name, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let opt_s = match crate::common::arg_cstr_opt(fcinfo, 3, err) {
            Ok(s) => s,
            Err(st) => return st,
        };
        let flt_s = match crate::common::arg_cstr_opt(fcinfo, 4, err) {
            Ok(s) => s,
            Err(st) => return st,
        };
        let mut out_sql = ptr::null_mut();
        crate::try_status!(sift_rs_col_projection_index_sql(
            idx_name,
            sift_cpg_arg_oid(fcinfo, 1),
            leaves,
            n,
            opt_s,
            flt_s,
            sift_cpg_arg_bool(fcinfo, 5),
            &mut out_sql,
            err,
        ));
        crate::pg_prim::cstr_to_text_z(out_sql, out, err)
    }
}

unsafe fn sql_track_old_rows(
    fcinfo: *mut HostCallInfo,
    out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let trigger_info = unsafe { access::sift_cm_trigger_info(fcinfo.cast()) };
    let mut ops = if trigger_info.trigger {
        match unsafe { col_track_entry_try(trigger_info.trigger_oid as u32, err) } {
            Ok(e) => unsafe { (*e).ops },
            Err(st) => return st,
        }
    } else {
        trigger_info.format_one
    };
    if ops.is_null() {
        let maj = if trigger_info.row {
            COL_FORMAT2_MAJOR
        } else {
            SIFT_FORMAT_MAJOR as u16
        };
        crate::try_status!(unsafe { sift_rs_col_ops_of_major(maj, &mut ops, err) });
    }
    let mut c_res: u64 = 0;
    let st = unsafe {
        access::sift_cm_track_trigger(ops as *mut c_void, fcinfo.cast(), &mut c_res, err)
    };
    if st == SiftStatus::Ok {
        *out = c_res as usize;
    }
    st
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_am_sql_dispatch(
    id: i32,
    fcinfo: *mut HostCallInfo,
    out: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out = 0;
        *isnull = false;

        match id {
            1 => {
                let mut scope = ptr::null_mut();
                crate::try_status!(sift_cpg_arg_cstr(fcinfo, 0, &mut scope, err));
                crate::guard::run_ffi(err, || sift_rs_cache_stats(fcinfo, scope))
            }
            2 => crate::guard::run_ffi(err, || sift_rs_shared_memory(fcinfo)),
            3 => {
                crate::try_status!(sift_r3_require_stats_reader(
                    c"sift.shared_memory_pools()".as_ptr(),
                    err
                ));
                let mut rsi = ptr::null_mut();
                sift_cpg_srf_init(fcinfo, &mut rsi, err)
            }
            4 => {
                let mut rsi = ptr::null_mut();
                sift_cpg_srf_init(fcinfo, &mut rsi, err)
            }
            5 => {
                let mut flt = ptr::null_mut();
                crate::try_status!(sift_cpg_arg_cstr(fcinfo, 1, &mut flt, err));
                let mut res = false;
                let st = crate::guard::run_ffi(err, || {
                    sift_rs_col_projection_filter_served(
                        sift_cpg_arg_oid(fcinfo, 0),
                        flt,
                        sift_cpg_arg_oid(fcinfo, 2),
                        &mut res,
                    )
                });
                if st == SiftStatus::Ok {
                    *out = res as usize;
                }
                st
            }
            6 => sql_proj_index_sql(fcinfo, out, err),
            7 => {
                *isnull = true;
                sift_rs_col_build_lock(fcinfo, err)
            }
            8 => sql_conn_state(fcinfo, out, err),
            9 => sql_conn_fill(fcinfo, &mut *(out), err),
            10 => sql_conn_list(fcinfo, &mut *(out), err),
            20 => sql_dispatch(COL_SQL_TRACKING, fcinfo, &mut *(out), err),
            21 => {
                if sift_cpg_arg_isnull(fcinfo, 0) {
                    *isnull = true;
                    SiftStatus::Ok
                } else {
                    sql_dispatch(COL_SQL_REFRESH, fcinfo, &mut *(out), err)
                }
            }
            22 => sql_dispatch(COL_SQL_CLUSTERING, fcinfo, &mut *(out), err),
            23 => sql_dispatch_stored(COL_SQL_CHOICES, fcinfo, &mut *(out), isnull, err),
            24 => sql_track_old_rows(fcinfo, &mut *(out), err),
            25 => sql_dispatch(COL_SQL_SECTIONS, fcinfo, &mut *(out), err),
            26 => {
                if sift_cpg_arg_isnull(fcinfo, 0) || sift_cpg_arg_oid(fcinfo, 0) == 0 {
                    *isnull = true;
                    return SiftStatus::Ok;
                }
                let oid = sift_cpg_arg_oid(fcinfo, 0);
                let mut amc_b0: bool = false;
                let mut amc_u1: u64 = 0;
                crate::try_status!(access::sift_cm_derived_am(
                    oid as u64,
                    &mut amc_u1,
                    &mut amc_b0,
                    err
                ));
                if amc_b0 {
                    sql_dispatch_stored(COL_SQL_WORKER_STATE, fcinfo, &mut *(out), isnull, err)
                } else {
                    sql_dispatch(COL_SQL_WORKER_STATE, fcinfo, &mut *(out), err)
                }
            }
            27 => sql_dispatch(COL_SQL_SPACE, fcinfo, &mut *(out), err),
            28 => sql_dispatch(COL_SQL_EXTENTS, fcinfo, &mut *(out), err),
            29 => sql_dispatch(COL_SQL_SHRINK_HISTORY, fcinfo, &mut *(out), err),
            30 => sql_dispatch(COL_SQL_INDEX_INFO, fcinfo, &mut *(out), err),
            31 => sql_dispatch(COL_SQL_SEGMENTS, fcinfo, &mut *(out), err),
            32 => sql_dispatch(COL_SQL_LEAVES, fcinfo, &mut *(out), err),
            33 => sql_dispatch(COL_SQL_VERIFY, fcinfo, &mut *(out), err),
            34 => sql_dispatch(COL_SQL_MAINTAIN, fcinfo, &mut *(out), err),
            35 => sql_dispatch(COL_SQL_MAINTENANCE_DUE, fcinfo, &mut *(out), err),
            36 => sql_dispatch(COL_SQL_MAINTENANCE_STATUS, fcinfo, &mut *(out), err),
            37 => sql_dispatch_stored(COL_SQL_WORKER_HISTORY, fcinfo, &mut *(out), isnull, err),
            40..=46 => crate::names_host::names_sql_dispatch(id, fcinfo, out, isnull, err),
            _ => SiftStatus::ErrInvalidParam,
        }
    }
}
