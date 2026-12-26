//! SQL entry-point dispatcher for col admin, connection, and inspection SQL functions.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::flip4_table_f2::col_am_opts::sift_rs_col_sql_requires_maintain;
use crate::r3_ajsp_ffi::col_am_orch::sift_rs_col_sql_resolve_major;
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, COL_FORMAT2_MAJOR, NO_LOCK, SIFT_CONN_NO_JOURNAL, SIFT_FMT_KNOWN,
    SIFT_FORMAT_MAJOR, cm_col_ops, cm_in_service_major, cm_op, cm_peek_format, cm_q, cm_rel_info,
    sift_cpg_arg_bool, sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_arg_oid,
    sift_cpg_cstr_to_text, sift_cpg_get_attnum, sift_cpg_index_close, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_kind, sift_cpg_rel_name,
    sift_cpg_rel_oid, sift_cpg_result_row, sift_cpg_srf_init, sift_cpg_srf_put,
    sift_cpg_table_close, sift_cpg_table_open, sift_cpg_xact_snap, sift_r3_conn_specs_try,
    sift_r3_lock_conditional_oid_try, sift_r3_lock_unlock_oid_try, sift_r3_raise_err_try,
    sift_r3_require_stats_reader,
};
use crate::r3_col_ffi::am_tramps::col_track_entry_try;
use crate::r3_col_ffi::col_admin::{
    sift_rs_cache_stats, sift_rs_col_projection_filter_served, sift_rs_col_projection_index_sql,
    sift_rs_shared_memory,
};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::conn::sift_conn_why_name;
use crate::r3_tbl2_ffi::col_am_conn::{CSiftConnSpecs, sift_rs_conn_serving_index};
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_build_lock;
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_oid_format;
use crate::r3_tbl2_ffi::col_am_router::sift_rs_col_ops_of_major;
use sift_abi::{SiftErrBuf, SiftStatus};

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
    let mut oc = CpgCall::default()
        .i(0, 15)
        .u(0, relid as u64)
        .i(1, ACCESS_SHARE_LOCK as i64);
    let st = unsafe { cm_op(12, &mut oc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let rel = oc.p[1];
    if rel.is_null() {
        return Ok(0);
    }
    let mut major = 0u16;
    let mut res_st = SiftStatus::Ok;
    if unsafe { sift_cpg_rel_kind(rel) } as u8 != b'i' {
        let mut tc = CpgCall::default().i(0, 10).p(0, rel);
        res_st = unsafe { cm_op(17, &mut tc, err) };
        if res_st == SiftStatus::Ok && tc.b[0] {
            let mut mc = CpgCall::default().i(0, 1).p(0, rel);
            res_st = unsafe { cm_op(17, &mut mc, err) };
            if res_st == SiftStatus::Ok {
                major = mc.u[0] as u16;
            }
        }
    }
    unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
    if res_st != SiftStatus::Ok {
        Err(res_st)
    } else {
        Ok(major)
    }
}

pub(crate) unsafe fn sql_resolve_major(
    indexoid: u32,
    err: *mut SiftErrBuf,
) -> Result<u16, SiftStatus> {
    let mut amc = CpgCall::default().i(0, 11).u(0, indexoid as u64);
    let st = unsafe { cm_op(17, &mut amc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let derived = amc.b[0];
    let mut idx_maj = 0u16;
    if !derived {
        let st = unsafe { sift_rs_col_oid_format(indexoid, false, &mut idx_maj, err) };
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
    let mut c = CpgCall::default()
        .i(0, 1)
        .u(0, relid as u64)
        .b(1, sift_rs_col_sql_requires_maintain(sql_fn));
    unsafe { cm_op(16, &mut c, err) }
}

unsafe fn sql_dispatch(
    sql_fn: c_int,
    fcinfo: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let st = unsafe { sql_require_acl(relid, sql_fn, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let major = if sql_fn == COL_SQL_SECTIONS {
        let mut amc = CpgCall::default().i(0, 11).u(0, relid as u64);
        let st = unsafe { cm_op(17, &mut amc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if amc.b[0] {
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
    let mut sc = CpgCall::default()
        .i(0, 2)
        .u(0, relid as u64)
        .u(1, major as u64)
        .i(1, sql_fn as i64)
        .p(0, fcinfo)
        .b(2, false);
    let st = unsafe { cm_op(16, &mut sc, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = sc.u[2] as usize };
    }
    st
}

unsafe fn sql_dispatch_stored(
    sql_fn: c_int,
    fcinfo: *mut c_void,
    out: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let relid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
    let st = unsafe { sql_require_acl(relid, sql_fn, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut rel = ptr::null_mut();
    if sql_fn == COL_SQL_CHOICES {
        let mut lc = CpgCall::default()
            .i(0, 5)
            .i(2, 1)
            .u(0, relid as u64)
            .i(1, ACCESS_SHARE_LOCK as i64);
        let st = unsafe { cm_op(12, &mut lc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut oc = CpgCall::default()
            .i(0, 15)
            .u(0, relid as u64)
            .i(1, NO_LOCK as i64);
        let st = unsafe { cm_op(12, &mut oc, err) };
        if st != SiftStatus::Ok {
            let _ = unsafe { sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err) };
            return st;
        }
        rel = oc.p[1];
        if rel.is_null() {
            let _ = unsafe { sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err) };
        }
    } else {
        let mut got = false;
        let st =
            unsafe { sift_r3_lock_conditional_oid_try(relid, ACCESS_SHARE_LOCK, &mut got, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if got {
            let mut oc = CpgCall::default()
                .i(0, 15)
                .u(0, relid as u64)
                .i(1, NO_LOCK as i64);
            let st = unsafe { cm_op(12, &mut oc, err) };
            if st != SiftStatus::Ok {
                let _ = unsafe { sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err) };
                return st;
            }
            rel = oc.p[1];
            if rel.is_null() {
                let _ = unsafe { sift_r3_lock_unlock_oid_try(relid, ACCESS_SHARE_LOCK, err) };
            }
        }
    }
    if rel.is_null() && sql_fn != COL_SQL_CHOICES {
        let mut ec = CpgCall::default().i(0, 4).u(0, relid as u64).b(1, false);
        let st = unsafe { cm_op(16, &mut ec, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        unsafe { *isnull = true };
        return SiftStatus::Ok;
    }
    let mut major = SIFT_FORMAT_MAJOR as u16;
    if !rel.is_null() {
        let mut ac = CpgCall::default().i(0, 3).p(0, rel);
        let st = unsafe { cm_op(16, &mut ac, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
            return st;
        }
        if ac.b[0] {
            if sql_fn == COL_SQL_CHOICES && ac.b[1] {
                let rname =
                    unsafe { core::ffi::CStr::from_ptr(sift_cpg_rel_name(rel)) }.to_string_lossy();
                let aname = unsafe { core::ffi::CStr::from_ptr(ac.p[1].cast()) }.to_string_lossy();
                let msg =
                    std::ffi::CString::new(std::format!("\"{rname}\" is a {aname} index")).unwrap();
                unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
                return unsafe {
                    sift_r3_raise_err_try(8, msg.as_ptr(), ptr::null(), ptr::null(), err)
                };
            }
            if ac.b[2] {
                match unsafe { cm_peek_format(rel, err) } {
                    Ok((status, m, _)) => {
                        if status == SIFT_FMT_KNOWN as u64 {
                            major = m;
                        }
                    }
                    Err(s) => {
                        unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
                        return s;
                    }
                }
            }
        }
        unsafe { sift_cpg_rel_close(rel, ACCESS_SHARE_LOCK) };
    }
    let mut sc = CpgCall::default()
        .i(0, 2)
        .u(0, relid as u64)
        .u(1, major as u64)
        .i(1, sql_fn as i64)
        .p(0, fcinfo)
        .b(2, true);
    let st = unsafe { cm_op(16, &mut sc, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = sc.u[2] as usize };
    }
    st
}

pub(crate) unsafe fn conn_fill_none_try(
    idx: *mut c_void,
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rsi = ptr::null_mut();
    let st = unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut sp: *mut CSiftConnSpecs = ptr::null_mut();
    let st = unsafe { sift_r3_conn_specs_try(idx, &mut sp, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if !sp.is_null() {
        let n = unsafe { (*sp).n } as usize;
        for c in 0..n {
            let v: [usize; 3] = [c + 1, 0, 0];
            let nl = [false; 3];
            let st = unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

unsafe fn sql_open_inspect(oid: u32, err: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    let mut c = CpgCall::default().i(0, 0).u(0, oid as u64);
    let st = unsafe { cm_op(16, &mut c, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(c.p[1])
    }
}

unsafe fn sql_open_inspect_major(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, u16), SiftStatus> {
    let idx = unsafe { sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0), err) }?;
    match unsafe { cm_in_service_major(idx, err) } {
        Ok(m) => Ok((idx, m)),
        Err(st) => {
            unsafe { sift_cpg_index_close(idx, NO_LOCK) };
            Err(st)
        }
    }
}

unsafe fn sql_conn_state(fcinfo: *mut c_void, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus {
    let (idx, major) = match unsafe { sql_open_inspect_major(fcinfo, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let hoid = unsafe { cm_rel_info(idx) }.u[1] as u32;
    let mut heap = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(hoid, ACCESS_SHARE_LOCK, &mut heap, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_index_close(idx, NO_LOCK) };
        return st;
    }
    let mut nulls = [true, true, false];
    let (mut lin, mut recs) = (0u64, 0u64);
    let mut why = SIFT_CONN_NO_JOURNAL;
    let mut run_st = SiftStatus::Ok;
    if major != 0 {
        let mut jc = CpgCall::default()
            .i(0, 9)
            .u(0, major as u64)
            .p(0, idx)
            .p(1, heap)
            .b(0, false);
        run_st = unsafe { cm_op(13, &mut jc, err) };
        if run_st == SiftStatus::Ok {
            nulls[0] = !jc.b[1];
            nulls[1] = !jc.b[1];
            why = jc.i[1] as c_int;
            lin = jc.u[1];
            recs = jc.u[2];
        }
    }
    unsafe {
        sift_cpg_table_close(heap, NO_LOCK);
        sift_cpg_index_close(idx, NO_LOCK);
    }
    if run_st != SiftStatus::Ok {
        return run_st;
    }
    let mut why_d = 0usize;
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::cstr_to_text_z(sift_conn_why_name(why), &mut why_d, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let vals: [usize; 3] = [lin as usize, recs as usize, why_d];
    unsafe { sift_cpg_result_row(fcinfo, vals.as_ptr(), nulls.as_ptr(), out, err) }
}

unsafe fn sql_conn_fill(fcinfo: *mut c_void, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus {
    let (idx, major) = match unsafe { sql_open_inspect_major(fcinfo, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let st = if major == 0 {
        unsafe { *out = 0 };
        unsafe { conn_fill_none_try(idx, fcinfo, err) }
    } else {
        let mut jc = CpgCall::default()
            .i(0, 9)
            .u(0, major as u64)
            .p(0, idx)
            .p(1, fcinfo)
            .b(0, true);
        let s = unsafe { cm_op(13, &mut jc, err) };
        if s == SiftStatus::Ok {
            unsafe { *out = jc.u[1] as usize };
        }
        s
    };
    unsafe { sift_cpg_index_close(idx, NO_LOCK) };
    st
}

unsafe fn sql_conn_list(fcinfo: *mut c_void, out: *mut usize, err: *mut SiftErrBuf) -> SiftStatus {
    let idx = match unsafe { sql_open_inspect(sift_cpg_arg_oid(fcinfo, 0), err) } {
        Ok(r) => r,
        Err(st) => return st,
    };
    let mut rsi = ptr::null_mut();
    let st = unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_index_close(idx, NO_LOCK) };
        return st;
    }
    let mut sp: *mut CSiftConnSpecs = ptr::null_mut();
    let st = unsafe { sift_r3_conn_specs_try(idx, &mut sp, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_index_close(idx, NO_LOCK) };
        return st;
    }
    let hoid = unsafe { cm_rel_info(idx) }.u[1] as u32;
    let mut run_st = SiftStatus::Ok;
    if !sp.is_null() {
        let n = unsafe { (*sp).n } as usize;
        let auto = unsafe { (*sp).automatic };
        for i in 0..n {
            let s = unsafe { (*sp).c[i] };
            let mut rc = CpgCall::default()
                .i(0, 18)
                .u(0, hoid as u64)
                .p(0, unsafe { (*s).parent_schema }.cast())
                .p(1, unsafe { (*s).parent_table }.cast())
                .i(1, NO_LOCK as i64)
                .b(0, true);
            run_st = unsafe { cm_op(12, &mut rc, err) };
            if run_st != SiftStatus::Ok {
                break;
            }
            let poid = rc.u[1] as u32;
            let mut pidx = 0u32;
            let maj = match unsafe { cm_peek_format(idx, err) } {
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
                let mut oc = CpgCall::default()
                    .i(0, 15)
                    .u(0, poid as u64)
                    .i(1, ACCESS_SHARE_LOCK as i64);
                run_st = unsafe { cm_op(12, &mut oc, err) };
                if run_st != SiftStatus::Ok {
                    break;
                }
                if !oc.p[1].is_null() {
                    let parent = oc.p[1];
                    if unsafe { cm_rel_info(parent) }.b[0] {
                        let key = unsafe { sift_cpg_get_attnum(poid, (*s).parent_key) };
                        if key != 0 {
                            run_st = unsafe {
                                sift_rs_conn_serving_index(parent, key, maj, &mut pidx, err)
                            };
                        }
                    }
                    unsafe { sift_cpg_table_close(parent, NO_LOCK) };
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                }
            }
            let mut tc = CpgCall::default().i(0, 8).p(0, s.cast());
            run_st = unsafe { cm_op(17, &mut tc, err) };
            if run_st != SiftStatus::Ok {
                break;
            }
            let (mut fk_d, mut txt_d) = (0usize, 0usize);
            run_st = unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z((*s).fk, &mut fk_d, err) };
            if run_st != SiftStatus::Ok {
                break;
            }
            run_st = unsafe {
                crate::r3_col_ffi::pg_prim::cstr_to_text_z(tc.p[1].cast(), &mut txt_d, err)
            };
            if run_st != SiftStatus::Ok {
                break;
            }
            let v: [usize; 5] = [i + 1, fk_d, txt_d, pidx as usize, auto as usize];
            let nl = [false, false, false, pidx == 0, false];
            run_st = unsafe { sift_cpg_srf_put(rsi, v.as_ptr(), nl.as_ptr(), err) };
            if run_st != SiftStatus::Ok {
                break;
            }
        }
    }
    unsafe {
        sift_cpg_index_close(idx, NO_LOCK);
        *out = 0;
    }
    run_st
}

unsafe fn sql_proj_index_sql(
    fcinfo: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for (i, nm) in [(0, "index"), (1, "source"), (2, "leaves"), (5, "conc")] {
        if unsafe { sift_cpg_arg_isnull(fcinfo, i) } {
            let msg = std::ffi::CString::new(std::format!(
                "sift._projection_index_sql: {nm} must not be null"
            ))
            .unwrap();
            return unsafe {
                sift_r3_raise_err_try(1, msg.as_ptr(), ptr::null(), ptr::null(), err)
            };
        }
    }
    let mut arr_d = 0usize;
    let mut qc = CpgCall::default().p(0, fcinfo).i(0, 2);
    unsafe { cm_q(23, &mut qc) };
    arr_d = qc.u[0] as usize;

    let mut elemtype = 0u32;
    let mut elems = ptr::null_mut();
    let mut nulls = ptr::null_mut();
    let mut n = 0;
    let st = unsafe {
        crate::r3_col_ffi::am_host_b::sift_r3_pred_deconstruct_array_try(
            arr_d,
            &mut elemtype,
            &mut elems,
            &mut nulls,
            &mut n,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut leaves_p = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            (n.max(1) as usize) * core::mem::size_of::<*const c_char>(),
            false,
            &mut leaves_p,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let leaves = leaves_p.cast::<*const c_char>();
    for i in 0..n as usize {
        if unsafe { *nulls.add(i) } {
            unsafe { *leaves.add(i) = c"".as_ptr() };
        } else {
            let mut ptr_s = ptr::null();
            let mut len_s = 0;
            let st = unsafe {
                crate::r3_col_ffi::am_host_b::sift_r3_pred_text_datum_bytes_try(
                    *elems.add(i),
                    &mut ptr_s,
                    &mut len_s,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut buf = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(
                    sift_cpg_mcxt_current(),
                    len_s as usize + 1,
                    false,
                    &mut buf,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe {
                ptr::copy_nonoverlapping(ptr_s.cast::<u8>(), buf.cast::<u8>(), len_s as usize);
                *buf.cast::<u8>().add(len_s as usize) = 0;
                *leaves.add(i) = buf.cast();
            }
        }
    }
    let mut idx_name = ptr::null_mut();
    let st = unsafe { sift_cpg_arg_cstr(fcinfo, 0, &mut idx_name, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut opt_s = ptr::null_mut();
    if !unsafe { sift_cpg_arg_isnull(fcinfo, 3) } {
        let st = unsafe { sift_cpg_arg_cstr(fcinfo, 3, &mut opt_s, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut flt_s = ptr::null_mut();
    if !unsafe { sift_cpg_arg_isnull(fcinfo, 4) } {
        let st = unsafe { sift_cpg_arg_cstr(fcinfo, 4, &mut flt_s, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut out_sql = ptr::null_mut();
    let st = unsafe {
        sift_rs_col_projection_index_sql(
            idx_name,
            sift_cpg_arg_oid(fcinfo, 1),
            leaves,
            n,
            opt_s,
            flt_s,
            sift_cpg_arg_bool(fcinfo, 5),
            &mut out_sql,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { crate::r3_col_ffi::pg_prim::cstr_to_text_z(out_sql, out, err) }
}

unsafe fn sql_track_old_rows(
    fcinfo: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tc = CpgCall::default();
    tc.p[0] = fcinfo;
    unsafe { cm_q(8, &mut tc) };
    let mut ops = if tc.b[1] {
        match unsafe { col_track_entry_try(tc.u[0] as u32, err) } {
            Ok(e) => unsafe { (*e).ops },
            Err(st) => return st,
        }
    } else {
        tc.p[2]
    };
    if ops.is_null() {
        let maj = if tc.b[2] {
            COL_FORMAT2_MAJOR
        } else {
            SIFT_FORMAT_MAJOR as u16
        };
        let st = unsafe { sift_rs_col_ops_of_major(maj, &mut ops, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut c = CpgCall::default()
        .i(0, 25)
        .p(0, ops as *mut c_void)
        .p(1, fcinfo);
    let st = unsafe { cm_op(11, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize };
    }
    st
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_am_sql_dispatch(
    id: i32,
    fcinfo: *mut c_void,
    out: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = 0;
        *isnull = false;
    }
    match id {
        1 => {
            let mut scope = ptr::null_mut();
            let st = unsafe { sift_cpg_arg_cstr(fcinfo, 0, &mut scope, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            unsafe { sift_rs_cache_stats(fcinfo, scope, err) }
        }
        2 => unsafe { sift_rs_shared_memory(fcinfo, err) },
        3 => {
            let st = unsafe {
                sift_r3_require_stats_reader(c"sift.shared_memory_pools()".as_ptr(), err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut rsi = ptr::null_mut();
            unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) }
        }
        4 => {
            let mut rsi = ptr::null_mut();
            unsafe { sift_cpg_srf_init(fcinfo, &mut rsi, err) }
        }
        5 => {
            let mut flt = ptr::null_mut();
            let st = unsafe { sift_cpg_arg_cstr(fcinfo, 1, &mut flt, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let mut res = false;
            let st = unsafe {
                sift_rs_col_projection_filter_served(
                    sift_cpg_arg_oid(fcinfo, 0),
                    flt,
                    sift_cpg_arg_oid(fcinfo, 2),
                    &mut res,
                    err,
                )
            };
            if st == SiftStatus::Ok {
                unsafe { *out = res as usize };
            }
            st
        }
        6 => unsafe { sql_proj_index_sql(fcinfo, out, err) },
        7 => {
            unsafe { *isnull = true };
            unsafe { sift_rs_col_build_lock(fcinfo, err) }
        }
        8 => unsafe { sql_conn_state(fcinfo, out, err) },
        9 => unsafe { sql_conn_fill(fcinfo, out, err) },
        10 => unsafe { sql_conn_list(fcinfo, out, err) },
        20 => unsafe { sql_dispatch(COL_SQL_TRACKING, fcinfo, out, err) },
        21 => {
            if unsafe { sift_cpg_arg_isnull(fcinfo, 0) } {
                unsafe { *isnull = true };
                SiftStatus::Ok
            } else {
                unsafe { sql_dispatch(COL_SQL_REFRESH, fcinfo, out, err) }
            }
        }
        22 => unsafe { sql_dispatch(COL_SQL_CLUSTERING, fcinfo, out, err) },
        23 => unsafe { sql_dispatch_stored(COL_SQL_CHOICES, fcinfo, out, isnull, err) },
        24 => unsafe { sql_track_old_rows(fcinfo, out, err) },
        25 => unsafe { sql_dispatch(COL_SQL_SECTIONS, fcinfo, out, err) },
        26 => {
            if unsafe { sift_cpg_arg_isnull(fcinfo, 0) || sift_cpg_arg_oid(fcinfo, 0) == 0 } {
                unsafe { *isnull = true };
                return SiftStatus::Ok;
            }
            let oid = unsafe { sift_cpg_arg_oid(fcinfo, 0) };
            let mut amc = CpgCall::default().i(0, 11).u(0, oid as u64);
            let st = unsafe { cm_op(17, &mut amc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            if amc.b[0] {
                unsafe { sql_dispatch_stored(COL_SQL_WORKER_STATE, fcinfo, out, isnull, err) }
            } else {
                unsafe { sql_dispatch(COL_SQL_WORKER_STATE, fcinfo, out, err) }
            }
        }
        27 => unsafe { sql_dispatch(COL_SQL_SPACE, fcinfo, out, err) },
        28 => unsafe { sql_dispatch(COL_SQL_EXTENTS, fcinfo, out, err) },
        29 => unsafe { sql_dispatch(COL_SQL_SHRINK_HISTORY, fcinfo, out, err) },
        30 => unsafe { sql_dispatch(COL_SQL_INDEX_INFO, fcinfo, out, err) },
        31 => unsafe { sql_dispatch(COL_SQL_SEGMENTS, fcinfo, out, err) },
        32 => unsafe { sql_dispatch(COL_SQL_LEAVES, fcinfo, out, err) },
        33 => unsafe { sql_dispatch(COL_SQL_VERIFY, fcinfo, out, err) },
        34 => unsafe { sql_dispatch(COL_SQL_MAINTAIN, fcinfo, out, err) },
        35 => unsafe { sql_dispatch(COL_SQL_MAINTENANCE_DUE, fcinfo, out, err) },
        36 => unsafe { sql_dispatch(COL_SQL_MAINTENANCE_STATUS, fcinfo, out, err) },
        37 => unsafe { sql_dispatch_stored(COL_SQL_WORKER_HISTORY, fcinfo, out, isnull, err) },
        40..=46 => unsafe {
            crate::r3_col_ffi::names_host::names_sql_dispatch(id, fcinfo, out, isnull, err)
        },
        _ => SiftStatus::ErrInvalidParam,
    }
}
