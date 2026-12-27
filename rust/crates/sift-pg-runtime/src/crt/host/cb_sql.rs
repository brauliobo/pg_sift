use super::pg;
use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_agg_exec::group::argext::{SIFT_ARG_MAX, SIFT_ARG_MIN};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ExecStartHook, ObjectAccessHook, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB,
    XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT,
    XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE, sift_db_has_extension,
    sift_r3_before_hooks, sift_r3_sift_hooks, standard_ExecutorFinish, standard_ExecutorStart,
};
use super::{
    cache_prog, io_stream, memory_transactions, misc_host, par_host, prog_sql, prog_sql_emit,
    runtime, shm_budget_host, shm_host, sql_host, sql_misc, worker_par,
};

std::thread_local! {
    pub(crate) static PREV_GUARD_START: Cell<Option<ExecStartHook>> = const { Cell::new(None) };
    pub(crate) static PREV_OA_HOOK: Cell<Option<ObjectAccessHook>> = const { Cell::new(None) };
}

#[repr(C)]
struct CWorkerExtra {
    db: u32,
    kind: c_int,
    slot: c_int,
    claim: u64,
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_start_worker(
    p0: *const c_void,
) -> crate::crt::worker::CWorkerMainFn {
    // SAFETY: `p0` points to `MyBgworkerEntry->bgw_extra` containing `CWorkerExtra`.
    let ex = unsafe { &*p0.cast::<CWorkerExtra>() };
    // SAFETY: delegates to worker main lookup.
    let f = unsafe { worker_par::sift_crt_worker_get_main(ex.kind) };
    worker_par::sift_crt_worker_started(ex.slot, ex.claim, ex.kind);
    f
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_worker_connected(p0: *const c_char, p1: *const c_char) {
    // SAFETY: `p0` is `bgw_type`, `p1` is `bgw_name`.
    unsafe {
        misc_host::sift_bgw_check_build();
        shm_budget_host::sift_shm_exit_after_connect();
        if crate::crt::worker::sift_worker_paced() {
            crate::maint::pacer::sift_maint_ring_open();
            crate::maint::pace_crash::sift_f2_pace_reset();
            crate::maint::pace_crash::sift_f2_pace_begin();
        }
        if !p0.is_null() && !p1.is_null() {
            let ty = core::ffi::CStr::from_ptr(p0.cast::<c_char>()).to_bytes();
            let nm = core::ffi::CStr::from_ptr(p1.cast::<c_char>()).to_bytes();
            let target = if nm.len() > ty.len() {
                &nm[ty.len() + 1..]
            } else {
                b""
            };
            let mut cmd = Vec::with_capacity(ty.len() + 4 + target.len() + 1);
            cmd.extend_from_slice(ty);
            cmd.extend_from_slice(b" of ");
            cmd.extend_from_slice(target);
            cmd.push(0);
            // STATE_RUNNING = 3 on PG 17+.
            super::pg_syms::pgstat_report_activity(3, cmd.as_ptr().cast());
        }
    }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_rescan_relation(
    relid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::leaf_op::rescan_one_body(relid, err) }
}
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sift_crt_status_candidate(
    candidate: *mut c_void,
    row: *mut c_void,
    emit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sql_host::sift_crt_status_one(candidate.cast(), row.cast(), emit, err) }
}

#[inline]
unsafe fn fc_relid(fc: *mut c_void) -> u32 {
    unsafe { pg::sift_crt_pg_arg(fc, 0) as u32 }
}

#[inline]
unsafe fn fc_opt_relid(fc: *mut c_void) -> (bool, u32) {
    unsafe {
        let isnull = pg::sift_crt_pg_arg_null(fc, 0) != 0;
        (isnull, if isnull { 0 } else { fc_relid(fc) })
    }
}

macro_rules! sql_entry {
    ($name:ident, |$fc:ident, $d:ident, $n:ident, $err:ident| $body:expr) => {
        #[unsafe(no_mangle)]
        pub(crate) unsafe extern "C" fn $name(
            $fc: *mut c_void,
            $d: &mut usize,
            $n: &mut bool,
            $err: *mut SiftErrBuf,
        ) -> SiftStatus {
            $body
        }
    };
}
sql_entry!(sift_resource_usage_entry, |fc, _d, _n, err| unsafe {
    prog_sql_emit::sift_crt_resource_usage(fc.cast(), err)
});
sql_entry!(sift_resource_bounds_entry, |fc, _d, _n, err| unsafe {
    prog_sql::sift_crt_resource_bounds(fc.cast(), err)
});
sql_entry!(sift_progress_rows_entry, |fc, _d, _n, err| unsafe {
    prog_sql_emit::sift_crt_progress_rows(fc.cast(), err)
});
sql_entry!(
    sift_scope_refresh_as_owner_entry,
    |fc, _d, _n, err| unsafe { misc_host::sift_crt_scope_refresh_as_owner(fc.cast(), err) }
);
sql_entry!(sift_in_follow_refresh_entry, |_fc, d, _n, _err| {
    *d = usize::from(misc_host::sift_crt_in_follow_refresh());
    SiftStatus::Ok
});
sql_entry!(sift_check_raise_entry, |fc, _d, _n, _err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc, 0) as u32;
    let heapall = pg::sift_crt_pg_arg(fc, 1) != 0;
    memory_transactions::sift_check_relation(ptr::null_mut(), relid, heapall);
    SiftStatus::Ok
});
sql_entry!(sift_check_one_entry, |fc, _d, _n, err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc, 0) as u32;
    let heapall = pg::sift_crt_pg_arg(fc, 1) != 0;
    let max_p = pg::sift_crt_pg_arg(fc, 2) as c_int;
    memory_transactions::sift_crt_check_one(fc.cast(), relid, heapall, max_p, err)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_progress_frames_entry, |fc, d, _n, err| unsafe {
    let relid = pg::sift_crt_pg_arg(fc, 0) as u32;
    let count = pg::sift_crt_pg_arg(fc, 1) as c_int;
    let mut rej = false;
    let st = prog_sql_emit::sift_crt_test_progress_frames(relid, count, &mut rej, err);
    *d = usize::from(rej);
    st
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_limits_entry, |fc, _d, _n, err| unsafe {
    misc_host::sift_crt_test_limits(fc.cast(), err)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_xact_dispatches_entry, |_fc, d, _n, _err| {
    *d = worker_par::sift_crt_dispatch_count() as usize;
    SiftStatus::Ok
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_plan_work_entry, |_fc, d, _n, err| unsafe {
    let w = super::pg_syms::sift_r3_last_work;
    let s = std::format!(
        "{},{},{},{},{},{}\0",
        w.joins,
        w.specs,
        w.legs,
        w.btrees,
        w.lateral_copies,
        w.plan_passes
    );
    let mut dv = 0u64;
    let st = super::return_value(&mut dv, |result| {
        pg::sift_crt_pg_cstring_text(s.as_ptr().cast_mut().cast(), result, err)
    });
    *d = dv as usize;
    st
});
sql_entry!(sift_may_inspect_sql_entry, |fc, d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    let mut ok = false;
    let st = sql_misc::sift_crt_may_inspect_sql(isnull, relid, false, &mut ok, err);
    *d = usize::from(ok);
    st
});
sql_entry!(sift_may_inspect_outer_entry, |fc, d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    let mut ok = false;
    let st = sql_misc::sift_crt_may_inspect_sql(isnull, relid, true, &mut ok, err);
    *d = usize::from(ok);
    st
});
sql_entry!(sift_require_owner_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    sql_misc::sift_crt_require_owner(isnull, relid, err)
});
sql_entry!(sift_require_select_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    sql_misc::sift_crt_require_select(isnull, relid, err)
});
sql_entry!(sift_json_build_object_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_json_build_object(fc.cast(), d, n, err)
});
sql_entry!(sift_argmax_trans_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_argext_trans(fc.cast(), SIFT_ARG_MAX, d, n, err)
});
sql_entry!(sift_argmin_trans_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_argext_trans(fc.cast(), SIFT_ARG_MIN, d, n, err)
});
sql_entry!(sift_argmax_combine_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_argext_combine(fc.cast(), SIFT_ARG_MAX, d, n, err)
});
sql_entry!(sift_argmin_combine_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_argext_combine(fc.cast(), SIFT_ARG_MIN, d, n, err)
});
sql_entry!(sift_argext_serial_entry, |fc, d, _n, err| unsafe {
    sql_misc::sift_crt_argext_serial(fc.cast(), d, err)
});
sql_entry!(sift_argext_deserial_entry, |fc, d, _n, err| unsafe {
    sql_misc::sift_crt_argext_deserial(fc.cast(), d, err)
});
sql_entry!(sift_argext_final_entry, |fc, d, n, err| unsafe {
    sql_misc::sift_crt_argext_final(fc.cast(), d, n, err)
});
sql_entry!(sift_tokenize_entry, |fc, _d, _n, err| unsafe {
    sql_misc::sift_crt_tokenize(fc.cast(), err)
});
sql_entry!(sift_index_format_entry, |fc, d, _n, err| unsafe {
    sql_host::sift_crt_index_format(fc.cast(), fc_relid(fc), d, err)
});
sql_entry!(sift_parts_entry, |fc, _d, _n, err| unsafe {
    sql_host::sift_crt_parts(fc.cast(), fc_relid(fc), err)
});
sql_entry!(sift_space_entry, |fc, _d, _n, err| unsafe {
    sql_host::sift_crt_space(fc.cast(), fc_relid(fc), err)
});
sql_entry!(sift_maintain_entry, |fc, _d, _n, err| unsafe {
    sql_host::sift_crt_maintain(fc.cast(), fc_relid(fc), err)
});
sql_entry!(sift_status_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    sql_host::sift_crt_status(fc.cast(), !isnull, relid, false, err)
});
sql_entry!(sift_status_health_entry, |fc, _d, _n, err| unsafe {
    let (isnull, relid) = fc_opt_relid(fc);
    sql_host::sift_crt_status(fc.cast(), !isnull, relid, true, err)
});
sql_entry!(sift_derived_lag_entry, |fc, d, n, err| unsafe {
    sql_host::sift_crt_derived_lag(fc_relid(fc), d, n, err)
});
sql_entry!(
    sift_table_options_unapplied_entry,
    |fc, d, _n, err| unsafe {
        let relid = fc_relid(fc);
        let mut ok = false;
        let st = sql_host::sift_crt_table_options_unapplied(relid, &mut ok, err);
        *d = usize::from(ok);
        st
    }
);
sql_entry!(sift_l0_backlog_due_entry, |fc, d, _n, err| unsafe {
    let relid = fc_relid(fc);
    let mut ok = false;
    let st = sql_host::sift_crt_l0_backlog_due(relid, &mut ok, err);
    *d = usize::from(ok);
    st
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_f2_epoch_leave_entry, |fc, _d, _n, err| unsafe {
    shm_host::sift_crt_test_f2_epoch_leave(fc_relid(fc), err)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_f2_epoch_stats_entry, |fc, d, _n, err| unsafe {
    shm_host::sift_crt_test_f2_epoch_stats(fc.cast(), d, err)
});
#[cfg(feature = "testing")]
sql_entry!(sift_test_par_pool_idle_entry, |_fc, d, _n, _err| {
    *d = usize::from(par_host::sift_crt_test_par_pool_idle());
    SiftStatus::Ok
});

// ---- Non-PG_TRY PostgreSQL hooks & callbacks (implemented in Rust!) ----

pub(crate) unsafe extern "C" fn cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        // SAFETY: runs cache xact-end reclamation via `pg_rs_call`.
        unsafe {
            crate::crt::pg_rs_call(ptr::null_mut(), |eb| {
                cache_prog::sift_crt_cache_xact_end(eb)
            });
        }
    }
}

pub(crate) unsafe extern "C" fn cache_reclaim_cb() {
    // SAFETY: runs cache reclaim callback via `pg_rs_call`.
    unsafe {
        crate::crt::pg_rs_call(ptr::null_mut(), |eb| cache_prog::sift_crt_cache_reclaim(eb));
    }
}

pub(crate) unsafe extern "C" fn cache_assign_cb(newval: c_int, extra: *mut c_void) {
    // SAFETY: `extra` is optional `bool *` allocated by `cache_check`.
    let explicit = !extra.is_null() && unsafe { *extra.cast::<bool>() };
    // SAFETY: delegates to cache assign handler.
    unsafe {
        crate::crt::pg_rs_call(ptr::null_mut(), |eb| {
            cache_prog::sift_crt_cache_assign(newval, explicit, eb)
        });
    }
}

pub(crate) unsafe extern "C" fn prog_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: releases progress slot on backend exit.
    unsafe { cache_prog::sift_crt_prog_exit() };
}

pub(crate) unsafe extern "C" fn prog_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        // SAFETY: updates progress state at transaction end.
        unsafe {
            cache_prog::sift_crt_prog_xact_end(matches!(
                ev,
                XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT
            ));
        }
    }
}

pub(crate) unsafe extern "C" fn prog_subxact_cb(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        // SAFETY: updates progress state at subtransaction end.
        unsafe { cache_prog::sift_crt_prog_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent) };
    }
}

pub(crate) unsafe extern "C" fn hor_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        runtime::sift_crt_horizon_xact_end();
    }
}

pub(crate) unsafe extern "C" fn hor_subxact_cb(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        runtime::sift_crt_horizon_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
    }
}

pub(crate) unsafe extern "C" fn xact_entry(ev: c_int, _arg: *mut c_void) {
    let is_end = matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PREPARE
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    );
    let is_pre_end = matches!(ev, XACT_EVENT_PRE_COMMIT | XACT_EVENT_PRE_PREPARE);
    worker_par::sift_crt_dispatch_xact(ev, is_end, is_pre_end);
}

pub(crate) unsafe extern "C" fn subxact_entry(ev: c_int, sub: u32, parent: u32, _arg: *mut c_void) {
    worker_par::sift_crt_dispatch_subxact(ev, sub, parent);
}

pub(crate) unsafe extern "C" fn syscache_cb(_arg: usize, cacheid: c_int, hashval: u32) {
    worker_par::sift_crt_dispatch_syscache(cacheid, hashval);
}

pub(crate) unsafe extern "C" fn worker_exit_cb(_code: c_int, _arg: usize) {
    worker_par::sift_crt_worker_release_self();
}

pub(crate) unsafe extern "C" fn par_members_exit_cb(_code: c_int, _arg: usize) {
    worker_par::sift_crt_par_members_exit();
}

pub(crate) unsafe extern "C" fn shm_budget_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        // SAFETY: releases backend SHM budget reservations on xact end.
        unsafe { shm_budget_host::sift_crt_shm_budget_xact_end() };
    }
}

pub(crate) unsafe extern "C" fn shm_max_mem_assign_cb(newval: c_int, _extra: *mut c_void) {
    // SAFETY: updates cluster memory admission cap.
    unsafe { shm_budget_host::sift_crt_shm_max_mem_assign(newval) };
}

pub(crate) unsafe extern "C" fn comb_lead_exit_cb(_code: c_int, _arg: usize) {
    shm_host::sift_crt_comb_lead_exit();
}

pub(crate) unsafe extern "C" fn lease_fill_exit_cb(_code: c_int, _arg: usize) {
    shm_host::sift_crt_lease_fill_exit();
}

pub(crate) unsafe extern "C" fn par_pool_exit_cb(_code: c_int, _arg: usize) {
    par_host::sift_crt_par_pool_before_shmem_exit();
}

pub(crate) unsafe extern "C" fn par_pool_proc_exit_cb(_code: c_int, _arg: usize) {
    par_host::sift_crt_par_pool_proc_exit();
}

pub(crate) unsafe extern "C" fn par_pool_fork_cb() {
    par_host::sift_crt_par_pool_fork_child();
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn census_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: checks `TopMemoryContext != NULL`.
    let has_top = unsafe { !super::pg_syms::TopMemoryContext.is_null() };
    misc_host::sift_crt_census_at_exit(has_top);
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn limits_assign_cb(_newval: *const c_char, extra: *mut c_void) {
    unsafe {
        let defs = pg::sift_crt_pg_defaults() as usize as *const i64;
        let eff = pg::sift_crt_pg_effective() as usize as *mut i64;
        let count = pg::sift_crt_pg_limit_count() as usize;
        misc_host::sift_crt_limits_assign(extra.cast(), defs, eff, count);
    }
}

pub(crate) unsafe extern "C" fn guard_exec_start(qd: *mut c_void, ef: c_int) {
    // SAFETY: checks build ID on parallel workers, then chains `ExecutorStart_hook`.
    unsafe {
        misc_host::sift_parallel_check_build();
        if let Some(f) = PREV_GUARD_START.with(Cell::get) {
            f(qd, ef);
        } else {
            standard_ExecutorStart(qd, ef);
        }
    }
}

pub(crate) unsafe extern "C" fn per_plan(es: *mut c_void) {
    // SAFETY: called by `per_plan_hook` in C after chaining prior hook.
    unsafe {
        if pg::sift_crt_pg_explain_state(es) != 0 {
            crate::crt::pg_rs_call(ptr::null_mut(), |eb| {
                misc_host::sift_crt_explain_print_refusals(es, eb)
            });
        }
    }
}

pub(crate) unsafe extern "C" fn per_node(ps: *mut c_void, es: *mut c_void) {
    // SAFETY: called by `per_node_hook` in C after chaining prior hook.
    unsafe {
        if pg::sift_crt_pg_explain_state(es) != 0 {
            let idx = pg::sift_crt_pg_plan_index(ps) as u32;
            if idx != 0 {
                misc_host::sift_explain_index(es, idx);
            }
        }
    }
}

pub(crate) unsafe extern "C" fn entry_start(qd: *mut c_void, ef: c_int) {
    // SAFETY: dispatches to sift or prior `ExecutorStart_hook`.
    unsafe {
        let enabled = sift_db_has_extension();
        let fp = if enabled {
            sift_r3_sift_hooks.start
        } else {
            sift_r3_before_hooks.start
        };
        if let Some(f) = fp {
            f(qd, ef);
        } else {
            standard_ExecutorStart(qd, ef);
        }
        if enabled {
            sift_pg_agg_plan::plan::fuse::scope::fuse_dependencies(qd);
        }
    }
}

pub(crate) unsafe extern "C" fn entry_finish(qd: *mut c_void) {
    // SAFETY: dispatches to sift or prior `ExecutorFinish_hook`.
    unsafe {
        let fp = if sift_db_has_extension() {
            sift_r3_sift_hooks.finish
        } else {
            sift_r3_before_hooks.finish
        };
        if let Some(f) = fp {
            f(qd);
        } else {
            standard_ExecutorFinish(qd);
        }
    }
}

pub(crate) unsafe extern "C" fn sr_stream_cb(
    _stream: *mut c_void,
    private_data: *mut c_void,
    per_buffer_data: *mut c_void,
) -> u32 {
    // SAFETY: reads `sr` fields and asks `sift_crt_sr_page_block` for the next block.
    unsafe {
        let sr = &mut *private_data.cast::<super::pg_syms::CSiftStreamReader>();
        let page = sr.pf_page;
        if page >= sr.pf_end {
            return sift_abi::pg::INVALID_BLOCK_NUMBER;
        }
        sr.pf_page = page + 1;
        if !per_buffer_data.is_null() {
            *per_buffer_data.cast::<u32>() = page;
        }
        io_stream::sift_crt_sr_page_block(sr.cast_const_sr(), page, &raw mut sr.pf_cur)
    }
}

trait SrPtrHelper {
    fn cast_const_sr(&self) -> *const crate::crt::reader::CStreamReader;
}
impl SrPtrHelper for super::pg_syms::CSiftStreamReader {
    fn cast_const_sr(&self) -> *const crate::crt::reader::CStreamReader {
        (self as *const Self).cast()
    }
}

pub(crate) use super::cb_hooks::{
    forget_del_files, forget_sub_files, index_retire_begin, index_retire_xact, object_access,
};
