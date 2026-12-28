use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_LOCK, cm_rel_info, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::table::sift_rs_col_ops_for_build;
use crate::host::types::{CParentKey, CVxidConflict, SiftConnSpecsC};
use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub unsafe fn sift_r3_col_vacuum_stats_try(
    stats: *mut c_void,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if !stats.is_null() {
        *out = stats;
        return SiftStatus::Ok;
    }
    unsafe { sift_cpg_palloc(sift_cpg_mcxt_current().cast(), 128, true, out, err) }
}
#[derive(Debug)]
pub struct SiftR3ColAmcostestimateRunTryArgs<'a0> {
    pub root: *mut sift_abi::HostPlannerInfo,
    pub path: *mut c_void,
    pub loop_count: f64,
    pub startup: *mut f64,
    pub total: *mut f64,
    pub selectivity: *mut f64,
    pub correlation: *mut f64,
    pub pages: *mut f64,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_r3_col_amcostestimate_run_try(
    SiftR3ColAmcostestimateRunTryArgs {
        root,
        path,
        loop_count,
        startup,
        total,
        selectivity,
        correlation,
        pages,
        err,
    }: SiftR3ColAmcostestimateRunTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        access::sift_cm_estimate_cost(
            path,
            startup.cast(),
            total.cast(),
            selectivity.cast(),
            correlation.cast(),
            pages as usize as u64,
            root.cast(),
            loop_count,
            err,
        )
    }
}
pub unsafe fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64 {
    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    format_flags.phase
}
pub unsafe fn sift_r3_lock_ordinary_col_index(parse: *mut c_void) -> *mut c_void {
    let index_statement = unsafe { access::sift_cm_index_statement(parse) };
    index_statement.statement
}
pub unsafe fn sift_r3_lock_build_ops_info_try(
    has_journal_ready: &mut bool,
    tracks_addresses: &mut bool,
    ops_out: &mut *const c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ops = ptr::null();
        crate::try_status!(sift_rs_col_ops_for_build(&mut ops, err));
        let format_flags = access::sift_cm_format_flags(ops as *mut c_void);
        *has_journal_ready = format_flags.journal_ready;
        *tracks_addresses = format_flags.tracks_addresses;
        *ops_out = ops;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_lock_stmt_idxname(stmt: *const c_void) -> *const c_char {
    let index_statement = unsafe { access::sift_cm_index_statement(stmt as *mut c_void) };
    index_statement.name.cast()
}
pub unsafe fn sift_r3_lock_is_plain_heap_am_try(
    oid: u32,
    out_is_heap: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res = 0u64;
    let st = unsafe { access::sift_cm_relation_am(oid as u64, &mut c_res, err) };
    if st == SiftStatus::Ok {
        *out_is_heap = c_res == 2; // HEAP_TABLE_AM_OID = 2
    }
    st
}
pub unsafe fn sift_r3_lock_held_by_me(oid: u32, mode: c_int) -> bool {
    let c_b2 = unsafe { access::sift_cm_lock_held(oid, mode) };
    c_b2
}
pub unsafe fn sift_r3_lock_collect_auto_parents_try(
    child: u32,
    stmt: *mut c_void,
    out_keys: &mut *mut CParentKey,
    out_n: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut c_i1, mut c_p1) = (0i64, ptr::null_mut());
        let st = access::sift_cm_auto_parents(child as u64, stmt, &mut c_p1, &mut c_i1, err);
        sift_pg_base::try_status!(st);
        let n = c_i1 as usize;
        if n == 0 {
            *out_keys = ptr::null_mut();
            *out_n = 0;
            return SiftStatus::Ok;
        }
        let packed = c_p1.cast::<u64>();
        let dst = match crate::pg_prim::palloc_cur::<CParentKey>(n, false, err) {
            Ok(p) => p,
            Err(st) => {
                sift_cpg_pfree(packed.cast());
                return st;
            }
        };
        for (i, &v) in sift_pg_base::guard::opt_slice(packed, n).iter().enumerate() {
            *dst.add(i) = CParentKey {
                table: (v >> 16) as u32,
                att: (v & 0xffff) as u16 as i16,
            };
        }
        sift_cpg_pfree(packed.cast());
        *out_keys = dst;
        *out_n = n as i32;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_lock_collect_named_parents_try(
    child: u32,
    text: *const c_char,
    out_keys: &mut *mut CParentKey,
    out_n: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut perr = ptr::null();
        let specs: *mut SiftConnSpecsC = sift_conn_parse(text, &mut perr);
        if specs.is_null() {
            *out_keys = ptr::null_mut();
            *out_n = 0;
            return SiftStatus::Ok;
        }
        let cap = ((*specs).n).max(1) as usize;
        let dst = match crate::pg_prim::palloc_cur::<CParentKey>(cap, false, err) {
            Ok(p) => p,
            Err(st) => {
                sift_conn_specs_free(specs);
                return st;
            }
        };
        let mut n = 0usize;
        let sn = ((*specs).n) as usize;
        for i in 0..sn {
            let s = (*specs).c[i];
            let p = match crate::common::resolve_scope_rel(
                child,
                (*s).parent_schema,
                (*s).parent_table,
                NO_LOCK,
                true,
                err,
            ) {
                Ok(oid) => oid,
                Err(st) => {
                    sift_conn_specs_free(specs);
                    return st;
                }
            };
            if p == 0 || p == child {
                continue;
            }
            let a = sift_cpg_get_attnum(p, (*s).parent_key);
            if a != 0 {
                *dst.add(n) = CParentKey { table: p, att: a };
                n += 1;
            }
        }
        sift_conn_specs_free(specs);
        *out_keys = dst;
        *out_n = n as i32;
        SiftStatus::Ok
    }
}
pub(super) unsafe fn parent_held_strong(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        let st = access::sift_cm_lock_conflicts(
            relid as u64,
            ROW_EXCLUSIVE_LOCK,
            &mut c_p0,
            &mut c_i2,
            err,
        );
        st.into_result()?;
        if !c_p0.is_null() {
            sift_cpg_pfree(c_p0);
        }
        Ok(c_i2 > 0)
    }
}
pub unsafe fn sift_r3_lock_prelock_parent_try(
    table: u32,
    att: i16,
    ops: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if sift_r3_lock_held_by_me(table, SHARE_LOCK) {
            return SiftStatus::Ok;
        }
        match parent_held_strong(table, &mut *err) {
            Ok(true) => return SiftStatus::Ok,
            Err(st) => return st,
            Ok(false) => {}
        }
        let parent = match crate::common::try_open_rel_op(table, ACCESS_SHARE_LOCK, &mut *err) {
            Ok(p) if !p.is_null() => p,
            Ok(_) => return SiftStatus::Ok,
            Err(st) => return st,
        };
        let pinfo = cm_rel_info(parent.cast());
        if pinfo.plain_heap {
            let op_q_format_flags = access::sift_cm_format_flags(ops as *mut c_void);
            let (major, mut pidx) = (op_q_format_flags.major as u16, 0u32);
            let st =
                crate::host::table::sift_rs_conn_serving_index(parent, att, major, &mut pidx, err);
            if st != SiftStatus::Ok {
                sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK);
                return st;
            }
            if pidx != 0 {
                let mut idx = ptr::null_mut();
                let st = sift_cpg_index_open(pidx, ACCESS_SHARE_LOCK, &mut idx, err);
                if st != SiftStatus::Ok {
                    sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK);
                    return st;
                }
                let mut rc_res: bool = false;
                let st = access::sift_cm_journal_ready(
                    ops as *mut c_void,
                    parent,
                    idx.cast(),
                    &mut rc_res,
                    err,
                );
                sift_cpg_index_close(idx, ACCESS_SHARE_LOCK);
                let close_err = |st: SiftStatus| {
                    sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK);
                    st
                };
                if st != SiftStatus::Ok {
                    return close_err(st);
                }
                if !rc_res {
                    let lock = || -> Result<(), SiftStatus> {
                        if parent_held_strong(table, &mut *err)? {
                            return Ok(());
                        }
                        let mut acquired = false;
                        let st =
                            access::sift_cm_try_lock(parent, SHARE_LOCK as i64, &mut acquired, err);
                        st.into_result()?;
                        if !acquired && !parent_held_strong(table, &mut *err)? {
                            let st = access::sift_cm_lock(parent, SHARE_LOCK as i64, err);
                            st.into_result()?;
                        }
                        Ok(())
                    };
                    if let Err(st) = lock() {
                        return close_err(st);
                    }
                }
            }
        }
        sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK);
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_lock_get_conflicts_try(
    relid: u32,
    mode: c_int,
    out_items: &mut *mut CVxidConflict,
    out_count: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut c_i2, mut c_p0) = (0i64, ptr::null_mut());
        let st =
            access::sift_cm_lock_conflicts(relid as u64, mode as i64, &mut c_p0, &mut c_i2, err);
        sift_pg_base::try_status!(st);
        let count = c_i2 as usize;
        #[repr(C)]
        #[derive(Copy, Clone)]
        struct RawVxid {
            proc_number: c_int,
            local_xid: u32,
        }
        let raw = c_p0.cast::<RawVxid>();
        if count == 0 {
            if !raw.is_null() {
                sift_cpg_pfree(raw.cast());
            }
            *out_items = ptr::null_mut();
            *out_count = 0;
            return SiftStatus::Ok;
        }
        let arr = match crate::common::palloc_array::<CVxidConflict>(count, false, err) {
            Ok(p) => p.cast::<c_void>(),
            Err(st) => {
                sift_cpg_pfree(raw.cast());
                return st;
            }
        };
        let dst = arr.cast::<CVxidConflict>();
        for (i, &v) in sift_pg_base::guard::opt_slice(raw, count)
            .iter()
            .enumerate()
        {
            let pq_i1 = access::sift_cm_backend_pid(v.proc_number);
            *dst.add(i) = CVxidConflict {
                pid: pq_i1,
                proc_number: v.proc_number,
                local_xid: v.local_xid,
            };
        }
        sift_cpg_pfree(raw.cast());
        *out_items = dst;
        *out_count = count as i32;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_r3_lock_evtrig_parsetree(
    fcinfo: *mut sift_abi::HostCallInfo,
    out_ok: &mut bool,
) -> *mut c_void {
    unsafe {
        let trigger_info = access::sift_cm_trigger_info(fcinfo.cast());
        *out_ok = trigger_info.event_trigger;
        trigger_info.statement
    }
}
pub unsafe fn cm_peek_format(
    idx: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(u64, u16, u64), SiftStatus> {
    let (mut c_u0, mut c_u1, mut c_u2) = (0u64, 0u64, 0u64);
    let st =
        unsafe { access::sift_cm_peek_format(idx.cast(), &mut c_u0, &mut c_u1, &mut c_u2, err) };
    st.into_result()?;
    Ok((c_u0, c_u1 as u16, c_u2))
}
unsafe extern "C" {
    pub fn sift_r3_col_aminsert_run_try(
        index: *mut HostRel,
        values: *mut c_void,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut HostRel,
        check_unique: c_int,
        index_unchanged: bool,
        index_info: *mut c_void,
        out_inserted: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_ambulkdelete_run_try(
        info: *mut c_void,
        stats: *mut c_void,
        cb: *mut c_void,
        cb_state: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_amvacuumcleanup_run_try(
        info: *mut c_void,
        stats: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_ambeginscan_run_try(
        index: *mut HostRel,
        nkeys: c_int,
        norderbys: c_int,
        quar_flag: u32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_amcanreturn_run_try(
        index: *mut HostRel,
        attno: c_int,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_default_opclass_present_try(
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_db_has_extension_try(out: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_lock_build_option_try(
        stmt: *const c_void,
        name: *const c_char,
        out: *mut *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_conditional_oid_try(
        oid: u32,
        mode: c_int,
        out_ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_unlock_oid_try(oid: u32, mode: c_int, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_lock_log_waiting_try(
        relid: u32,
        count: c_int,
        detail: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_wait_for_lockers_try(
        relid: u32,
        mode: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe extern "C" {
    pub fn sift_r3_col_ops_buildphasename_try(
        ops: *const c_void,
        phase: i64,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_child_relid_try(
        stmt: *mut c_void,
        mode: c_int,
        out_oid: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_is_plain_heap_try(
        oid: u32,
        out_plain: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_lock_rel_name_try(
        oid: u32,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
