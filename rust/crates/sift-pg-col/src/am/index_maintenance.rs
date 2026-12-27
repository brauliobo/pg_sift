use crate::leaves::access;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, ROW_EXCLUSIVE_LOCK, SHARE_LOCK, cm_rel_info, sift_cpg_get_attnum,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_close,
};
use crate::host::f1::{sift_conn_parse, sift_conn_specs_free};
use crate::host::table::sift_rs_col_ops_for_build;
use crate::host::types::{CParentKey, CVxidConflict, SiftConnSpecsC};

use sift_abi::{SiftErrBuf, SiftStatus};

pub unsafe fn sift_r3_col_vacuum_stats_try(
    stats: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !stats.is_null() {
        unsafe { *out = stats };
        return SiftStatus::Ok;
    }
    unsafe { sift_cpg_palloc(sift_cpg_mcxt_current(), 128, true, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_col_amcostestimate_run_try(
    root: *mut c_void,
    path: *mut c_void,
    loop_count: f64,
    startup: *mut f64,
    total: *mut f64,
    selectivity: *mut f64,
    correlation: *mut f64,
    pages: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        access::sift_cm_estimate_cost(
            path,
            startup.cast(),
            total.cast(),
            selectivity.cast(),
            correlation.cast(),
            pages as usize as u64,
            root,
            loop_count,
            err,
        )
    }
}

pub unsafe fn sift_r3_col_ops_first_build_phase(ops: *const c_void) -> i64 {
    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    format_flags.phase
}

// ---- col_am_lock.rs host helpers ----

pub unsafe fn sift_r3_lock_ordinary_col_index(parse: *mut c_void) -> *mut c_void {
    let index_statement = unsafe { access::sift_cm_index_statement(parse) };
    index_statement.statement
}

pub unsafe fn sift_r3_lock_build_ops_info_try(
    has_journal_ready: &mut bool,
    tracks_addresses: &mut bool,
    ops_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ops = ptr::null();
    crate::try_status!(unsafe { sift_rs_col_ops_for_build(&mut ops, err) });

    let format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
    unsafe {
        *has_journal_ready = format_flags.journal_ready;
        *tracks_addresses = format_flags.tracks_addresses;
        *ops_out = ops;
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_lock_stmt_idxname(stmt: *const c_void) -> *const c_char {
    let index_statement = unsafe { access::sift_cm_index_statement(stmt as *mut c_void) };
    index_statement.name.cast()
}

pub unsafe fn sift_r3_lock_is_plain_heap_am_try(
    oid: u32,
    out_is_heap: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_res: u64 = 0;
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
    out_keys: *mut *mut CParentKey,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_i1: i64 = 0;
    let mut c_p1: *mut c_void = ptr::null_mut();
    let st = unsafe { access::sift_cm_auto_parents(child as u64, stmt, &mut c_p1, &mut c_i1, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let n = c_i1 as usize;
    if n == 0 {
        unsafe {
            *out_keys = ptr::null_mut();
            *out_n = 0;
        }
        return SiftStatus::Ok;
    }
    let packed = c_p1.cast::<u64>();
    let dst = match unsafe { crate::pg_prim::palloc_cur::<CParentKey>(n, false, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_cpg_pfree(packed.cast()) };
            return st;
        }
    };
    for (i, &v) in unsafe { sift_pg_base::guard::opt_slice(packed, n) }
        .iter()
        .enumerate()
    {
        unsafe {
            *dst.add(i) = CParentKey {
                table: (v >> 16) as u32,
                att: (v & 0xffff) as u16 as i16,
            };
        }
    }
    unsafe {
        sift_cpg_pfree(packed.cast());
        *out_keys = dst;
        *out_n = n as c_int;
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_lock_collect_named_parents_try(
    child: u32,
    text: *const c_char,
    out_keys: *mut *mut CParentKey,
    out_n: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut perr: *const c_char = ptr::null();
    let specs: *mut SiftConnSpecsC = unsafe { sift_conn_parse(text, &mut perr) };
    if specs.is_null() {
        unsafe {
            *out_keys = ptr::null_mut();
            *out_n = 0;
        }
        return SiftStatus::Ok;
    }
    let cap = (unsafe { (*specs).n }).max(1) as usize;
    let dst = match unsafe { crate::pg_prim::palloc_cur::<CParentKey>(cap, false, err) } {
        Ok(p) => p,
        Err(st) => {
            unsafe { sift_conn_specs_free(specs) };
            return st;
        }
    };
    let mut n = 0usize;
    let sn = unsafe { (*specs).n } as usize;
    for i in 0..sn {
        let s = unsafe { (*specs).c[i] };
        let p = match unsafe {
            crate::common::resolve_scope_rel(
                child,
                (*s).parent_schema,
                (*s).parent_table,
                NO_LOCK,
                true,
                err,
            )
        } {
            Ok(oid) => oid,
            Err(st) => {
                unsafe { sift_conn_specs_free(specs) };
                return st;
            }
        };
        if p == 0 || p == child {
            continue;
        }
        let a = unsafe { sift_cpg_get_attnum(p, (*s).parent_key) };
        if a != 0 {
            unsafe { *dst.add(n) = CParentKey { table: p, att: a } };
            n += 1;
        }
    }
    unsafe {
        sift_conn_specs_free(specs);
        *out_keys = dst;
        *out_n = n as c_int;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn parent_held_strong(
    relid: u32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut c_i2: i64 = 0;
    let mut c_p0: *mut c_void = ptr::null_mut();
    let st = unsafe {
        access::sift_cm_lock_conflicts(relid as u64, ROW_EXCLUSIVE_LOCK, &mut c_p0, &mut c_i2, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if !c_p0.is_null() {
        unsafe { sift_cpg_pfree(c_p0) };
    }
    Ok(c_i2 > 0)
}

pub unsafe fn sift_r3_lock_prelock_parent_try(
    table: u32,
    att: i16,
    ops: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { sift_r3_lock_held_by_me(table, SHARE_LOCK) } {
        return SiftStatus::Ok;
    }
    match unsafe { parent_held_strong(table, err) } {
        Ok(true) => return SiftStatus::Ok,
        Err(st) => return st,
        Ok(false) => {}
    }
    let parent = match unsafe { crate::common::try_open_rel_op(table, ACCESS_SHARE_LOCK, err) } {
        Ok(p) if !p.is_null() => p,
        Ok(_) => return SiftStatus::Ok,
        Err(st) => return st,
    };
    let pinfo = unsafe { cm_rel_info(parent.cast()) };
    if pinfo.plain_heap {
        let op_q_format_flags = unsafe { access::sift_cm_format_flags(ops as *mut c_void) };
        let major = op_q_format_flags.major as u16;
        let mut pidx = 0u32;
        let st = unsafe {
            crate::host::table::sift_rs_conn_serving_index(parent, att, major, &mut pidx, err)
        };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK) };
            return st;
        }
        if pidx != 0 {
            let mut idx = ptr::null_mut();
            let st = unsafe { sift_cpg_index_open(pidx, ACCESS_SHARE_LOCK, &mut idx, err) };
            if st != SiftStatus::Ok {
                unsafe { sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK) };
                return st;
            }
            let mut rc_res: bool = false;
            let st = unsafe {
                access::sift_cm_journal_ready(
                    ops as *mut c_void,
                    parent,
                    idx.cast(),
                    &mut rc_res,
                    err,
                )
            };
            unsafe { sift_cpg_index_close(idx, ACCESS_SHARE_LOCK) };
            let close_err = |st: SiftStatus| {
                unsafe { sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK) };
                st
            };
            if st != SiftStatus::Ok {
                return close_err(st);
            }
            if !rc_res {
                let lock = || -> Result<(), SiftStatus> {
                    if unsafe { parent_held_strong(table, err) }? {
                        return Ok(());
                    }
                    let mut acquired = false;
                    let st = unsafe {
                        access::sift_cm_try_lock(parent, SHARE_LOCK as i64, &mut acquired, err)
                    };
                    if st != SiftStatus::Ok {
                        return Err(st);
                    }
                    if !acquired && !unsafe { parent_held_strong(table, err) }? {
                        let st = unsafe { access::sift_cm_lock(parent, SHARE_LOCK as i64, err) };
                        if st != SiftStatus::Ok {
                            return Err(st);
                        }
                    }
                    Ok(())
                };
                if let Err(st) = lock() {
                    return close_err(st);
                }
            }
        }
    }
    unsafe { sift_cpg_rel_close(parent.cast(), ACCESS_SHARE_LOCK) };
    SiftStatus::Ok
}

pub unsafe fn sift_r3_lock_get_conflicts_try(
    relid: u32,
    mode: c_int,
    out_items: *mut *mut CVxidConflict,
    out_count: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c_i2: i64 = 0;
    let mut c_p0: *mut c_void = ptr::null_mut();
    let st = unsafe {
        access::sift_cm_lock_conflicts(relid as u64, mode as i64, &mut c_p0, &mut c_i2, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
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
            unsafe { sift_cpg_pfree(raw.cast()) };
        }
        unsafe {
            *out_items = ptr::null_mut();
            *out_count = 0;
        }
        return SiftStatus::Ok;
    }
    let arr = match unsafe { crate::common::palloc_array::<CVxidConflict>(count, false, err) } {
        Ok(p) => p.cast::<c_void>(),
        Err(st) => {
            unsafe { sift_cpg_pfree(raw.cast()) };
            return st;
        }
    };
    let dst = arr.cast::<CVxidConflict>();
    for (i, &v) in unsafe { sift_pg_base::guard::opt_slice(raw, count) }
        .iter()
        .enumerate()
    {
        let pq_i1 = unsafe { access::sift_cm_backend_pid(v.proc_number) };
        unsafe {
            *dst.add(i) = CVxidConflict {
                pid: pq_i1,
                proc_number: v.proc_number,
                local_xid: v.local_xid,
            };
        }
    }
    unsafe {
        sift_cpg_pfree(raw.cast());
        *out_items = dst;
        *out_count = count as c_int;
    }
    SiftStatus::Ok
}

pub unsafe fn sift_r3_lock_evtrig_parsetree(
    fcinfo: *mut sift_abi::HostCallInfo,
    out_ok: *mut bool,
) -> *mut c_void {
    let trigger_info = unsafe { access::sift_cm_trigger_info(fcinfo.cast()) };
    unsafe { *out_ok = trigger_info.event_trigger };
    trigger_info.statement
}

// ---- col_am_conn.rs host helpers ----

pub unsafe fn cm_peek_format(
    idx: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> Result<(u64, u16, u64), SiftStatus> {
    let mut c_u0: u64 = 0;
    let mut c_u1: u64 = 0;
    let mut c_u2: u64 = 0;
    let st =
        unsafe { access::sift_cm_peek_format(idx.cast(), &mut c_u0, &mut c_u1, &mut c_u2, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((c_u0, c_u1 as u16, c_u2))
}

unsafe extern "C" {
    pub fn sift_r3_col_aminsert_run_try(
        index: *mut sift_abi::HostRel,
        values: *mut c_void,
        isnull: *mut bool,
        heap_tid: *mut c_void,
        heap: *mut sift_abi::HostRel,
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
        index: *mut sift_abi::HostRel,
        nkeys: c_int,
        norderbys: c_int,
        quar_flag: u32,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_col_amcanreturn_run_try(
        index: *mut sift_abi::HostRel,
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
