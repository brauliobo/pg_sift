use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::crt::host::cb_sql::{
    PREV_GUARD_START, PREV_OA_HOOK, cache_assign_cb, cache_reclaim_cb, cache_xact_cb, entry_finish, entry_start,
    forget_del_files, forget_sub_files, guard_exec_start, index_retire_begin, index_retire_xact, object_access,
    per_node, per_plan, subxact_entry, xact_entry,
};
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{
    ExecutorFinish_hook, ExecutorRun_hook, ExecutorStart_hook, GUC_DISALLOW_IN_AUTO_FILE, GUC_DISALLOW_IN_FILE,
    GUC_NO_RESET, GUC_NO_RESET_ALL, GUC_NO_SHOW_ALL, GUC_NOT_IN_SAMPLE, GUC_UNIT_KB, GUC_UNIT_MS, MAX_KILOBYTES,
    PGC_S_OVERRIDE, PGC_SIGHUP, PGC_SUSET, RegisterSubXactCallback, RegisterXactCallback, SIFT_MAINT_MAX_WORKERS,
    SetConfigOption, create_upper_paths_hook, object_access_hook, planner_hook, set_join_pathlist_hook,
    set_rel_pathlist_hook, sift_backend_cache_kb, sift_col_track_init, sift_library_build, sift_log_min_duration,
    sift_maint_assign_max_workers, sift_max_maint_workers_val, sift_max_server_memory_usage, sift_r3_before_hooks,
    sift_r3_pg_explain_init, sift_r3_pg_rel_info_hook_sync, sift_r3_session_build_val, sift_r3_sift_hooks,
    sift_shared_cache_kb,
};
#[cfg(feature = "testing")]
use crate::crt::host::pg_syms::{ProcessUtility_hook, on_proc_exit};
use crate::f1::ks::rel::sift_keystore_init;
use core::ffi::c_int;
use core::ptr;
#[cfg(feature = "testing")]
use sift_pg_base::pg::setting::Bool;
use sift_pg_base::pg::setting::{Int, Text};
use sift_pg_base::pg_settings;
use sift_pg_sys::pg::IsTransactionState;
unsafe extern "C" fn plain_rel_inval(_arg: usize, _cacheid: i32, _hashvalue: u32) {
    crate::crt::dispatch::sift_dispatch_invalidate();
}

pub(crate) fn init_cache() {
    unsafe {
        sift_xact_callback(Some(cache_xact_cb), ptr::null_mut());
        crate::crt::host::shm_budget::sift_shm_register_cache_reclaim(Some(cache_reclaim_cb));
        sift_pg_base::pg::budget::register_server(crate::crt::host::shm_budget::server_memory);
        pg_settings! {
            Int(c"sift.backend_cache_kb", c"Memory per backend that every cache of the extension keeps together for the next statement (0: no cache is kept).", &raw mut sift_backend_cache_kb, 32 * 1024, 0, MAX_KILOBYTES)
                .long(c"The least recently used entry that no statement holds is dropped from whichever cache has it when another needs room; an entry that alone is larger than the total is not kept.").context(PGC_SUSET).flags(GUC_UNIT_KB).check(Some(pg::sift_crt_pg_cache_check)).assign(Some(cache_assign_cb));
        }
    }
}
pub(crate) fn init_explain() {
    unsafe {
        sift_r3_pg_explain_init(per_plan, per_node);
    }
}
pub(crate) fn init_build_guard() {
    unsafe {
        pg_settings! {
            Text(c"sift.session_build", c"The build of pg_sift this session loaded; its parallel workers must run the same one.", &raw mut sift_r3_session_build_val, c"".as_ptr()).context(PGC_SUSET).flags(GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE | GUC_NO_RESET | GUC_NO_RESET_ALL | GUC_DISALLOW_IN_FILE | GUC_DISALLOW_IN_AUTO_FILE).check(Some(pg::sift_crt_pg_session_check));
        }
        SetConfigOption(c"sift.session_build".as_ptr(), sift_library_build(), PGC_SUSET, PGC_S_OVERRIDE);
        PREV_GUARD_START.with(|c| c.set(ExecutorStart_hook));
        ExecutorStart_hook = Some(guard_exec_start);
    }
}
pub(crate) fn init_census() {
    #[cfg(feature = "testing")]
    unsafe {
        pg_settings! {
            Int(c"sift.test_mem_census_kb", c"Log a memory census line when kept memory grows by at least this many kB (-1: off).", &raw mut crate::crt::host::pg_syms::sift_r3_census_kb_val, -1, -1, MAX_KILOBYTES).flags(GUC_NOT_IN_SAMPLE);
        }
        crate::crt::host::pg_syms::sift_r3_census_prev_run = ExecutorRun_hook;
        ExecutorRun_hook = pg::sift_crt_pg_census_run().cast();
        crate::crt::host::pg_syms::sift_r3_census_prev_util = ProcessUtility_hook;
        ProcessUtility_hook = pg::sift_crt_pg_census_util().cast();
        on_proc_exit(crate::crt::host::cb_sql::census_exit_cb, 0);
    }
}
pub(crate) fn init_limits() {
    #[cfg(feature = "testing")]
    unsafe {
        let defs = pg::sift_crt_pg_defaults();
        let eff = pg::sift_crt_pg_effective();
        let count = pg::sift_crt_pg_limit_count() as usize;
        if !defs.is_null() && !eff.is_null() {
            sift_pg_base::guard::copy_opt(defs, eff, count);
        }
        pg_settings! {
            Text(c"sift.test_limits", c"Comma-separated id=value overrides for SIFT_LIMITS.", &raw mut crate::crt::host::pg_syms::sift_r3_test_limits_val, c"".as_ptr()).flags(GUC_NOT_IN_SAMPLE).check(Some(pg::sift_crt_pg_limits_check)).assign(Some(crate::crt::host::cb_sql::limits_assign_cb));
            Text(c"sift.test_callback_fault", c"Testing: the Rust callback with this name panics.", sift_pg_base::fault::SETTING.as_ptr(), c"".as_ptr()).flags(GUC_NOT_IN_SAMPLE);
        }
    }
}
pub(crate) fn init_workers() {
    unsafe {
        pg_settings! {
            Int(c"sift.max_maint_workers", c"The most background workers of sift (promotion, merge, tracking, rollup, table and quarantine workers) that run at once in the server.", &raw mut sift_max_maint_workers_val, 2, 0, SIFT_MAINT_MAX_WORKERS as c_int)
                .long(c"A request that finds that many running is refused with a LOG line at most once an hour for its job, and its work is left to the inserting sessions, VACUUM and the next request. The server's own max_worker_processes still bounds the sum.").context(PGC_SIGHUP).assign(Some(sift_maint_assign_max_workers));
        }
    }
}
pub(crate) fn init_begin_dispatch() {
    unsafe {
        sift_r3_before_hooks.planner = planner_hook.cast();
        sift_r3_pg_rel_info_hook_sync(false);
        sift_r3_before_hooks.rel_paths = set_rel_pathlist_hook;
        sift_r3_before_hooks.join_paths = set_join_pathlist_hook;
        sift_r3_before_hooks.upper_paths = create_upper_paths_hook;
        sift_r3_before_hooks.start = ExecutorStart_hook;
        sift_r3_before_hooks.run = ExecutorRun_hook;
        sift_r3_before_hooks.finish = ExecutorFinish_hook;
        RegisterXactCallback(xact_entry, ptr::null_mut());
        RegisterSubXactCallback(subxact_entry, ptr::null_mut());
    }
}
pub(crate) fn init_end_dispatch() {
    unsafe {
        let take_ptr = |hook: *mut *mut u8, before: *mut u8, dst: *mut *mut u8, entry: u64| {
            *dst = *hook;
            if *hook != before {
                *hook = core::ptr::with_exposed_provenance_mut(entry as usize);
            }
        };
        #[cfg(feature = "testing")]
        let plan_q = pg::sift_crt_pg_test_plan();
        #[cfg(not(feature = "testing"))]
        let plan_q = pg::sift_crt_pg_planner();
        take_ptr(
            (&raw mut planner_hook).cast(),
            sift_r3_before_hooks.planner.cast(),
            (&raw mut sift_r3_sift_hooks.planner).cast(),
            plan_q,
        );
        macro_rules! swap_hook {
            ($slot:expr, $field:ident, $entry:expr) => {
                let cur = $slot;
                sift_r3_sift_hooks.$field = cur;
                if cur.map(|f| f as usize) != sift_r3_before_hooks.$field.map(|f| f as usize) {
                    $slot = Some($entry);
                }
            };
        }
        for (slot, before, saved, q) in [
            (
                &raw mut set_rel_pathlist_hook,
                sift_r3_before_hooks.rel_paths,
                &raw mut sift_r3_sift_hooks.rel_paths,
                pg::sift_crt_pg_rel_paths(),
            ),
            (
                &raw mut set_join_pathlist_hook,
                sift_r3_before_hooks.join_paths,
                &raw mut sift_r3_sift_hooks.join_paths,
                pg::sift_crt_pg_join_paths(),
            ),
            (
                &raw mut create_upper_paths_hook,
                sift_r3_before_hooks.upper_paths,
                &raw mut sift_r3_sift_hooks.upper_paths,
                pg::sift_crt_pg_upper_paths(),
            ),
            (
                &raw mut ExecutorRun_hook,
                sift_r3_before_hooks.run,
                &raw mut sift_r3_sift_hooks.run,
                pg::sift_crt_pg_executor_run(),
            ),
        ] {
            take_ptr(slot.cast(), before.cast(), saved.cast(), q);
        }
        sift_r3_pg_rel_info_hook_sync(true);
        swap_hook!(ExecutorStart_hook, start, entry_start);
        swap_hook!(ExecutorFinish_hook, finish, entry_finish);
        crate::crt::dispatch::sift_syscache_register(
            sift_pg_base::pg::SysCacheId::reloid().as_raw(),
            Some(plain_rel_inval),
            0,
        );
        crate::crt::dispatch::sift_syscache_register(
            sift_pg_base::pg::SysCacheId::indexrelid().as_raw(),
            Some(plain_rel_inval),
            0,
        );
    }
}
pub(crate) fn init_ops() {
    unsafe {
        pg_settings! {
            Int(c"sift.log_min_duration", c"Logs the promotions, merges and maintenance worker runs of an index that take at least this long (ms), -1 to log none.", &raw mut sift_log_min_duration, 1000, -1, i32::MAX).context(PGC_SUSET).flags(GUC_UNIT_MS);
        }
        PREV_OA_HOOK.with(|c| c.set(object_access_hook));
        object_access_hook = Some(object_access);
        sift_xact_callback(Some(index_retire_xact), ptr::null_mut());
        if IsTransactionState() {
            index_retire_begin();
        }
        sift_xact_callback(Some(forget_del_files), ptr::null_mut());
        sift_subxact_callback(Some(forget_sub_files), ptr::null_mut());
        sift_col_track_init();
        sift_keystore_init();
    }
}
pub(crate) fn init_shm_budget() {
    unsafe {
        pg_settings! {
            Int(c"sift.shared_cache_kb", c"Deprecated no-op (kept for configuration compatibility; pg_sift uses PostgreSQL shared_buffers and backend-local caches).", &raw mut sift_shared_cache_kb, 0, 0, MAX_KILOBYTES).context(PGC_SIGHUP).flags(GUC_UNIT_KB);
            Int(c"sift.max_server_memory_usage", c"Cluster-wide memory admission cap across per-backend caches and operators (0: unbounded).", &raw mut sift_max_server_memory_usage, 0, 0, MAX_KILOBYTES)
                .long(c"Triggers spill/backpressure above 80% and refuses new cache growth at 100% before OOM.").context(PGC_SUSET).flags(GUC_UNIT_KB).assign(Some(crate::crt::host::cb_sql::shm_max_mem_assign_cb));
            #[cfg(feature = "testing")]
            Bool(c"sift.enable_shared_cache", c"Testing no-op (shared cache tier removed).", &raw mut crate::crt::host::pg_syms::sift_enable_shared_cache_val, false).flags(GUC_NOT_IN_SAMPLE);
        }
    }
}
