//! Unified callback (`sift_crt_cb`), SQL function (`sift_crt_sql_fn`), and
//! non-PG_TRY PostgreSQL hook entrypoints for the `crt` module.

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::pg_syms::{
    ACCESS_SHARE_LOCK, BTREE_AM_OID, CSiftAnalyzerConfig, CSiftMaintOptions,
    CommandCounterIncrement, DEPENDENCY_NORMAL, ExecStartHook, ExplainPerNodeHook,
    ExplainPerPlanHook, INDEX_RELATION_ID, IndexGetRelation, IsTransactionState,
    LogAccessExclusiveLock, NO_LOCK, OAT_DROP, OAT_POST_ALTER, OAT_POST_CREATE, ObjectAccessHook,
    PERFORM_DELETION_CONCURRENTLY, RELATION_RELATION_ID, SUBXACT_EVENT_ABORT_SUB,
    SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT,
    XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PRE_COMMIT, XACT_EVENT_PRE_PREPARE, XACT_EVENT_PREPARE,
    get_rel_relkind, pfree, relation_close, sift_am_oid_is_derived, sift_async_maintenance,
    sift_catalog, sift_col_alter_check, sift_col_is_index_oid, sift_col_ric_record,
    sift_col_track_dropping, sift_db_has_extension, sift_derived_allows_async_refresh,
    sift_derived_options_async_refresh, sift_derived_wants_restart, sift_drop_stats,
    sift_keystore_follow_owner, sift_lane_alter_refuse, sift_list_lookup_reset,
    sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end, sift_maint_table, sift_r3_before_hooks,
    sift_r3_plan_bypass, sift_r3_sift_hooks, smgrGetPendingDeletes, standard_ExecutorFinish,
    standard_ExecutorStart, table_close,
};
use super::{
    OP_DATUM_CSTR_TEXT, SiftCrtLeafArgs, cache_prog, crt_ret_u64, io_meta, io_stream, misc_host,
    par_host, prog_sql, prog_sql_emit, runtime, runtime_ext, shm_budget_host, shm_host,
    sift_crt_leaf_op, sift_crt_leaf_query, sql_host, sql_misc, worker_par,
};
use crate::r3_core_ffi::dispatch::{sift_xact_keep_for_statement, sift_xact_touch};
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::sift_store_meta_peek;
use crate::r3_tbl2_ffi::table_am_router::sift_tbl_dropping;
use crate::tbc_rest_ffi::maint_claim::sift_maint_rel_purge;
use crate::tbc_rest_ffi::shm_manifest_epoch::{
    sift_shm_manifest_drop_rel, sift_shm_manifest_invalidate,
};

std::thread_local! {
    pub(crate) static PREV_GUARD_START: Cell<Option<ExecStartHook>> = const { Cell::new(None) };
    pub(crate) static PREV_PER_PLAN: Cell<Option<ExplainPerPlanHook>> = const { Cell::new(None) };
    pub(crate) static PREV_PER_NODE: Cell<Option<ExplainPerNodeHook>> = const { Cell::new(None) };
    pub(crate) static PREV_OA_HOOK: Cell<Option<ObjectAccessHook>> = const { Cell::new(None) };
}

#[repr(C)]
struct CWorkerExtra {
    db: u32,
    kind: c_int,
    slot: c_int,
    claim: u64,
}

#[repr(C)]
struct CDependEdge {
    rel: u32,
    rel_subid: i32,
    other_subid: i32,
    deptype: c_char,
}

#[repr(C)]
struct CObjectAccessDrop {
    dropflags: c_int,
}

/// Unified callback dispatcher invoked from `core_rt_pg.c` and `core_rt_pg_ext.c`.
///
/// # Safety
/// Pointer arguments must match the contract for each callback `id`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crt_cb(
    id: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    i0: i64,
    i1: i64,
) -> u64 {
    match id {
        #[cfg(feature = "testing")]
        7 => match i0 {
            0 => {
                misc_host::sift_crt_census_stmt_begin();
                0
            }
            1 => {
                misc_host::sift_crt_census_stmt_abort();
                0
            }
            _ => {
                // SAFETY: `p0` is the query C string or null.
                unsafe { misc_host::sift_crt_census_stmt_end(p0.cast()) };
                0
            }
        },
        8 => u64::from(worker_par::sift_crt_dispatch_rel_is_plain(i0 as u32)),
        12 => {
            // SAFETY: `p0` points to `MyBgworkerEntry->bgw_extra` containing `CWorkerExtra`.
            let ex = unsafe { &*p0.cast::<CWorkerExtra>() };
            // SAFETY: delegates to worker main lookup.
            let f = unsafe { worker_par::sift_crt_worker_get_main(ex.kind) };
            worker_par::sift_crt_worker_started(ex.slot, ex.claim, ex.kind);
            f.map_or(0, |fp| fp as usize as u64)
        }
        13 => {
            // SAFETY: `p0` is `bgw_type`, `p1` is `bgw_name`.
            unsafe {
                misc_host::sift_bgw_check_build();
                let _ = (p0, p1);
            }
            0
        }
        20 => {
            // SAFETY: forwards to SHM before-exit dispatcher.
            unsafe { shm_budget_host::sift_crt_shm_before_exit_dispatch(i0 as c_int, i1 as c_int) };
            0
        }
        #[cfg(feature = "testing")]
        22 => {
            // SAFETY: `p0` is `void *args[5]`, `p1` is `eh`, `i0` is `n`, `i1` is `cap`.
            let args = unsafe { core::slice::from_raw_parts(p0.cast::<*mut c_void>(), 5) };
            let ok = unsafe {
                misc_host::sift_crt_limits_parse(
                    args[0].cast(),
                    args[1].cast(),
                    args[2].cast(),
                    i0 as usize,
                    args[3].cast(),
                    args[4].cast(),
                    i1 as usize,
                    p1.cast(),
                    i1 as usize,
                )
            };
            u64::from(ok)
        }
        24 => {
            // SAFETY: `p0` points to `R3EpochHold` whose `RelFileLocator` starts after `MemoryContextCallback` (24 bytes).
            let loc = unsafe { p0.cast::<u8>().add(24).cast::<sift_shm::RelFileLocator>() };
            // SAFETY: leaves struct epoch for the locator.
            unsafe { shm_host::sift_crt_struct_epoch_leave_loc(loc) };
            0
        }
        26 => {
            // SAFETY: releases dynamic TID lease table resources on backend exit.
            unsafe { super::leaf_q_ext::tid_dyn_on_exit() };
            0
        }
        // Subxact / meta-update helper callbacks (30..39)
        30 => {
            // Rescan one relation inside subxact: `p0` = relid (as ptr).
            let relid = p0 as usize as u32;
            let mut eb = SiftErrBuf::default();
            // SAFETY: opens relation and invokes rescan.
            let _ = unsafe { super::leaf_op::rescan_one_body(relid, &mut eb) };
            0
        }
        31 => {
            // Derived restart inside subxact: `p0` = Relation.
            // SAFETY: calls `sift_derived_wants_restart(rel)`.
            u64::from(unsafe { sift_derived_wants_restart(p0) })
        }
        32 => {
            // Check step inside subxact: `p0` = step fn ptr, `p1` = arg (runs through `case 21, i0=10`).
            let mut eb = SiftErrBuf::default();
            let mut a = SiftCrtLeafArgs::default();
            a.i[0] = 10;
            a.p[0] = p0;
            a.p[1] = p1;
            // SAFETY: invokes the C check step callback via leaf op 21.
            let st = unsafe { sift_crt_leaf_op(21, &mut a, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: re-raises the error inside the PG subtransaction so `sift_run_in_subxact` catches it.
                unsafe { crate::r3_f2_pc_ffi::sift_pg_raise_status(ptr::null_mut(), st, &eb) };
            }
            0
        }
        33 => {
            // `reads` meta update callback: `p0` = meta, `p1` = items, `i0` = n, `i1` = scans ptr.
            // SAFETY: `reads` starts at offset 624 of `SiftMetaPageData`.
            let reads_ptr = unsafe { p0.cast::<u8>().add(624).cast() };
            let scans_ptr = i1 as usize as *mut _;
            // SAFETY: forwards to `sift_crt_reads_apply_meta`.
            u64::from(unsafe {
                runtime::sift_crt_reads_apply_meta(reads_ptr, p1.cast(), i0 as i32, scans_ptr)
            })
        }
        34 => {
            // Status guarded row evaluation inside subxact: `p0` = cand, `p1` = row.
            let mut emit = false;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `sift_crt_status_one` evaluates one status candidate inside subxact.
            let st =
                unsafe { sql_host::sift_crt_status_one(p0.cast(), p1.cast(), &mut emit, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: re-raises inside PG subxact so `sift_run_in_subxact` catches it.
                unsafe { crate::r3_f2_pc_ffi::sift_pg_raise_status(ptr::null_mut(), st, &eb) };
            }
            u64::from(emit)
        }
        _ => 0,
    }
}

#[inline]
unsafe fn fc_relid(fc: *mut c_void) -> u32 {
    // SAFETY: reads `PG_GETARG_OID(0)` via `case 340`.
    unsafe { sift_crt_leaf_query(340, fc, ptr::null(), 0) as u32 }
}

#[inline]
unsafe fn fc_opt_relid(fc: *mut c_void) -> (bool, u32) {
    // SAFETY: reads `PG_ARGISNULL(0)` and `PG_GETARG_OID(0)` via `case 340`.
    unsafe {
        let isnull = sift_crt_leaf_query(340, fc, ptr::null(), 100) != 0;
        (isnull, if isnull { 0 } else { fc_relid(fc) })
    }
}

/// Unified `PG_FUNCTION_INFO_V1` SQL function dispatcher for `core_rt_pg*.c`.
///
/// # Safety
/// `fc`, `out_d`, `out_null`, and `err` must be valid pointers from `R3_SQL`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_crt_sql_fn(
    id: u32,
    fc: *mut c_void,
    out_d: *mut usize,
    out_null: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out_d` and `out_null` are stack locals passed by `R3_SQL`.
    let (d, n) = unsafe { (&mut *out_d, &mut *out_null) };
    *d = 0;
    *n = false;
    // SAFETY: delegates each SQL function ID to its Rust implementation.
    unsafe {
        match id {
            0 => prog_sql_emit::sift_crt_resource_usage(fc, err),
            1 => prog_sql::sift_crt_resource_bounds(fc, err),
            2 => prog_sql_emit::sift_crt_progress_rows(fc, err),
            3 => misc_host::sift_crt_scope_refresh_as_owner(fc, err),
            4 => {
                *d = usize::from(misc_host::sift_crt_in_follow_refresh());
                SiftStatus::Ok
            }
            5 => {
                let relid = sift_crt_leaf_query(340, fc, ptr::null(), 0) as u32;
                let heapall = sift_crt_leaf_query(340, fc, ptr::null(), 1) != 0;
                runtime_ext::sift_check_relation(ptr::null_mut(), relid, heapall);
                SiftStatus::Ok
            }
            6 => {
                let relid = sift_crt_leaf_query(340, fc, ptr::null(), 0) as u32;
                let heapall = sift_crt_leaf_query(340, fc, ptr::null(), 1) != 0;
                let max_p = sift_crt_leaf_query(340, fc, ptr::null(), 2) as c_int;
                runtime_ext::sift_crt_check_one(fc, relid, heapall, max_p, err)
            }
            #[cfg(feature = "testing")]
            7 => {
                let relid = sift_crt_leaf_query(340, fc, ptr::null(), 0) as u32;
                let count = sift_crt_leaf_query(340, fc, ptr::null(), 1) as c_int;
                let mut rej = false;
                let st = prog_sql_emit::sift_crt_test_progress_frames(relid, count, &mut rej, err);
                *d = usize::from(rej);
                st
            }
            #[cfg(feature = "testing")]
            8 => misc_host::sift_crt_test_limits(fc, err),
            #[cfg(feature = "testing")]
            9 => {
                *d = worker_par::sift_crt_dispatch_count() as usize;
                SiftStatus::Ok
            }
            #[cfg(feature = "testing")]
            10 => {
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
                let st = crt_ret_u64(
                    OP_DATUM_CSTR_TEXT,
                    &[s.as_ptr().cast_mut().cast()],
                    &[],
                    &[],
                    &mut dv,
                    err,
                );
                *d = dv as usize;
                st
            }
            20 | 21 => {
                let (isnull, relid) = fc_opt_relid(fc);
                let mut ok = false;
                let st = sql_misc::sift_crt_may_inspect_sql(isnull, relid, id == 21, &mut ok, err);
                *d = usize::from(ok);
                st
            }
            22 | 23 => {
                let (isnull, relid) = fc_opt_relid(fc);
                if id == 22 {
                    sql_misc::sift_crt_require_owner(isnull, relid, err)
                } else {
                    sql_misc::sift_crt_require_select(isnull, relid, err)
                }
            }
            24 => sql_misc::sift_crt_json_build_object(fc, d, n, err),
            25 | 26 => {
                sql_misc::sift_crt_argext_trans(fc, if id == 25 { 1 } else { -1 }, d, n, err)
            }
            27 | 28 => {
                sql_misc::sift_crt_argext_combine(fc, if id == 27 { 1 } else { -1 }, d, n, err)
            }
            29 => sql_misc::sift_crt_argext_serial(fc, d, err),
            30 => sql_misc::sift_crt_argext_deserial(fc, d, err),
            31 => sql_misc::sift_crt_argext_final(fc, d, n, err),
            32 => sql_misc::sift_crt_tokenize(fc, err),
            33 => sql_host::sift_crt_index_format(fc, fc_relid(fc), d, err),
            34 => sql_host::sift_crt_parts(fc, fc_relid(fc), err),
            35 => sql_host::sift_crt_space(fc, fc_relid(fc), err),
            36 => sql_host::sift_crt_maintain(fc, fc_relid(fc), err),
            37 | 38 => {
                let (isnull, relid) = fc_opt_relid(fc);
                sql_host::sift_crt_status(fc, !isnull, relid, id == 38, err)
            }
            39 => sql_host::sift_crt_derived_lag(fc_relid(fc), d, n, err),
            40 | 41 => {
                let relid = fc_relid(fc);
                let mut ok = false;
                let st = if id == 40 {
                    sql_host::sift_crt_table_options_unapplied(relid, &mut ok, err)
                } else {
                    sql_host::sift_crt_l0_backlog_due(relid, &mut ok, err)
                };
                *d = usize::from(ok);
                st
            }
            #[cfg(feature = "testing")]
            42 => shm_host::sift_crt_test_f2_epoch_leave(fc_relid(fc), err),
            #[cfg(feature = "testing")]
            43 => shm_host::sift_crt_test_f2_epoch_stats(fc, d, err),
            #[cfg(feature = "testing")]
            44 => {
                *d = usize::from(par_host::sift_crt_test_par_pool_idle());
                SiftStatus::Ok
            }
            _ => SiftStatus::Ok,
        }
    }
}

// ---- Non-PG_TRY PostgreSQL hooks & callbacks (implemented in Rust!) ----

pub(crate) unsafe extern "C" fn r3_cache_xact_cb(ev: c_int, _arg: *mut c_void) {
    if matches!(
        ev,
        XACT_EVENT_COMMIT
            | XACT_EVENT_ABORT
            | XACT_EVENT_PARALLEL_COMMIT
            | XACT_EVENT_PARALLEL_ABORT
    ) {
        // SAFETY: runs cache xact-end reclamation via `pg_rs_call`.
        unsafe {
            crate::r3_core_ffi::pg_rs_call(ptr::null_mut(), |eb| {
                cache_prog::sift_crt_cache_xact_end(eb)
            });
        }
    }
}

pub(crate) unsafe extern "C" fn r3_cache_reclaim_cb() {
    // SAFETY: runs cache reclaim callback via `pg_rs_call`.
    unsafe {
        crate::r3_core_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            cache_prog::sift_crt_cache_reclaim(eb)
        });
    }
}

pub(crate) unsafe extern "C" fn r3_cache_assign_cb(newval: c_int, extra: *mut c_void) {
    // SAFETY: `extra` is optional `bool *` allocated by `r3_cache_check`.
    let explicit = !extra.is_null() && unsafe { *extra.cast::<bool>() };
    // SAFETY: delegates to cache assign handler.
    unsafe {
        crate::r3_core_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            cache_prog::sift_crt_cache_assign(newval, explicit, eb)
        });
    }
}

pub(crate) unsafe extern "C" fn r3_prog_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: releases progress slot on backend exit.
    unsafe { cache_prog::sift_crt_prog_exit() };
}

pub(crate) unsafe extern "C" fn r3_prog_xact_cb(ev: c_int, _arg: *mut c_void) {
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

pub(crate) unsafe extern "C" fn r3_prog_subxact_cb(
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

pub(crate) unsafe extern "C" fn r3_hor_xact_cb(ev: c_int, _arg: *mut c_void) {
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

pub(crate) unsafe extern "C" fn r3_hor_subxact_cb(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    if matches!(ev, SUBXACT_EVENT_COMMIT_SUB | SUBXACT_EVENT_ABORT_SUB) {
        runtime::sift_crt_horizon_subxact(ev == SUBXACT_EVENT_ABORT_SUB, sub, parent);
    }
}

pub(crate) unsafe extern "C" fn r3_xact_entry(ev: c_int, _arg: *mut c_void) {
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

pub(crate) unsafe extern "C" fn r3_subxact_entry(
    ev: c_int,
    sub: u32,
    parent: u32,
    _arg: *mut c_void,
) {
    worker_par::sift_crt_dispatch_subxact(ev, sub, parent);
}

pub(crate) unsafe extern "C" fn r3_syscache_cb(_arg: usize, cacheid: c_int, hashval: u32) {
    worker_par::sift_crt_dispatch_syscache(cacheid, hashval);
}

pub(crate) unsafe extern "C" fn r3_worker_exit_cb(_code: c_int, _arg: usize) {
    worker_par::sift_crt_worker_release_self();
}

pub(crate) unsafe extern "C" fn r3_par_members_exit_cb(_code: c_int, _arg: usize) {
    worker_par::sift_crt_par_members_exit();
}

pub(crate) unsafe extern "C" fn r3_shm_budget_xact_cb(ev: c_int, _arg: *mut c_void) {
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

pub(crate) unsafe extern "C" fn r3_shm_max_mem_assign_cb(newval: c_int, _extra: *mut c_void) {
    // SAFETY: updates cluster memory admission cap.
    unsafe { shm_budget_host::sift_crt_shm_max_mem_assign(newval) };
}

pub(crate) unsafe extern "C" fn r3_comb_lead_exit_cb(_code: c_int, _arg: usize) {
    shm_host::sift_crt_comb_lead_exit();
}

pub(crate) unsafe extern "C" fn r3_lease_fill_exit_cb(_code: c_int, _arg: usize) {
    shm_host::sift_crt_lease_fill_exit();
}

pub(crate) unsafe extern "C" fn r3_par_pool_exit_cb(_code: c_int, _arg: usize) {
    par_host::sift_crt_par_pool_before_shmem_exit();
}

pub(crate) unsafe extern "C" fn r3_par_pool_proc_exit_cb(_code: c_int, _arg: usize) {
    par_host::sift_crt_par_pool_proc_exit();
}

pub(crate) unsafe extern "C" fn r3_par_pool_fork_cb() {
    par_host::sift_crt_par_pool_fork_child();
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn r3_census_exit_cb(_code: c_int, _arg: usize) {
    // SAFETY: checks `TopMemoryContext != NULL`.
    let has_top = unsafe { !super::pg_syms::TopMemoryContext.is_null() };
    misc_host::sift_crt_census_at_exit(has_top);
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn r3_limits_assign_cb(_newval: *const c_char, extra: *mut c_void) {
    // SAFETY: reads limit table pointers via `case 340` and delegates to Rust assign.
    unsafe {
        let defs = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 403) as usize as *const i64;
        let eff = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 404) as usize as *mut i64;
        let count = sift_crt_leaf_query(340, ptr::null(), ptr::null(), 405) as usize;
        misc_host::sift_crt_limits_assign(extra.cast(), defs, eff, count);
    }
}

pub(crate) unsafe extern "C" fn r3_guard_exec_start(qd: *mut c_void, ef: c_int) {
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

pub(crate) unsafe extern "C" fn r3_per_plan(
    qd: *mut c_void,
    into: *mut c_void,
    es: *mut c_void,
    qstr: *const c_char,
    params: *mut c_void,
    qenv: *mut c_void,
) {
    // SAFETY: chains previous `explain_per_plan_hook` and prints Sift refusals if wanted.
    unsafe {
        if let Some(f) = PREV_PER_PLAN.with(Cell::get) {
            f(qd, into, es, qstr, params, qenv);
        }
        if sift_crt_leaf_query(92, es, ptr::null(), 2) != 0 {
            crate::r3_core_ffi::pg_rs_call(ptr::null_mut(), |eb| {
                misc_host::sift_crt_explain_print_refusals(es, eb)
            });
        }
    }
}

pub(crate) unsafe extern "C" fn r3_per_node(
    ps: *mut c_void,
    anc: *mut c_void,
    rel: *const c_char,
    pname: *const c_char,
    es: *mut c_void,
) {
    // SAFETY: chains previous `explain_per_node_hook` and prints sift index state if wanted.
    unsafe {
        if let Some(f) = PREV_PER_NODE.with(Cell::get) {
            f(ps, anc, rel, pname, es);
        }
        if sift_crt_leaf_query(92, es, ptr::null(), 2) != 0 {
            let idx = sift_crt_leaf_query(92, ps, ptr::null(), 4) as u32;
            if idx != 0 {
                misc_host::sift_explain_index(es, idx);
            }
        }
    }
}

pub(crate) unsafe extern "C" fn r3_entry_rel_info(
    root: *mut c_void,
    relid: u32,
    inh: bool,
    rel: *mut c_void,
) {
    // SAFETY: dispatches to sift or prior `get_relation_info_hook` based on plan bypass flag.
    unsafe {
        let fp = if !sift_r3_plan_bypass && sift_db_has_extension() {
            sift_r3_sift_hooks.rel_info
        } else {
            sift_r3_before_hooks.rel_info
        };
        if let Some(f) = fp {
            f(root, relid, inh, rel);
        }
    }
}

pub(crate) unsafe extern "C" fn r3_entry_start(qd: *mut c_void, ef: c_int) {
    // SAFETY: dispatches to sift or prior `ExecutorStart_hook`.
    unsafe {
        let fp = if sift_db_has_extension() {
            sift_r3_sift_hooks.start
        } else {
            sift_r3_before_hooks.start
        };
        if let Some(f) = fp {
            f(qd, ef);
        } else {
            standard_ExecutorStart(qd, ef);
        }
    }
}

pub(crate) unsafe extern "C" fn r3_entry_finish(qd: *mut c_void) {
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

pub(crate) unsafe extern "C" fn r3_sr_stream_cb(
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
    fn cast_const_sr(&self) -> *const crate::r3_core_ffi::reader::CStreamReader;
}
impl SrPtrHelper for super::pg_syms::CSiftStreamReader {
    fn cast_const_sr(&self) -> *const crate::r3_core_ffi::reader::CStreamReader {
        (self as *const Self).cast()
    }
}

pub(crate) use super::cb_hooks::{
    index_retire_begin, r3_forget_del_files, r3_forget_sub_files, r3_index_retire_xact,
    r3_object_access,
};
