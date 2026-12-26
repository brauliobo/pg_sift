//! `sift-ffi` targets of the aggregate planner's host table: sys runtime.

use sift_pg_agg_plan::hooks::SysRuntimeHooks;

pub const SYS_RUNTIME: SysRuntimeHooks = SysRuntimeHooks {
    sift_rs_quar_ask_due: crate::sys::runtime::quarantine::sift_rs_quar_ask_due,
    sift_rs_quar_cache_gen: crate::sys::runtime::quarantine::sift_rs_quar_cache_gen,
    sift_rs_quar_cache_has: crate::sys::runtime::quarantine::sift_rs_quar_cache_has,
    sift_rs_quar_cache_refresh: crate::sys::runtime::quarantine::sift_rs_quar_cache_refresh,
    sift_rs_quar_consume_damage: crate::sys::runtime::quarantine::sift_rs_quar_consume_damage,
    sift_rs_quar_cost_estimate: crate::sys::runtime::quarantine::sift_rs_quar_cost_estimate,
    sift_rs_quar_drain_asks: crate::sys::runtime::quarantine::sift_rs_quar_drain_asks,
    sift_rs_quar_enqueue_ask: crate::sys::runtime::quarantine::sift_rs_quar_enqueue_ask,
    sift_rs_quar_find: crate::sys::runtime::quarantine::sift_rs_quar_find,
    sift_rs_quar_guard_decision: crate::sys::runtime::quarantine::sift_rs_quar_guard_decision,
    sift_rs_quar_is_damaged: crate::sys::runtime::quarantine::sift_rs_quar_is_damaged,
    sift_rs_quar_local_confirmed: crate::sys::runtime::quarantine::sift_rs_quar_local_confirmed,
    sift_rs_quar_local_persisted: crate::sys::runtime::quarantine::sift_rs_quar_local_persisted,
    sift_rs_quar_local_reason: crate::sys::runtime::quarantine::sift_rs_quar_local_reason,
    sift_rs_quar_mark_persisted: crate::sys::runtime::quarantine::sift_rs_quar_mark_persisted,
    sift_rs_quar_mark_unflaggable: crate::sys::runtime::quarantine::sift_rs_quar_mark_unflaggable,
    sift_rs_quar_needs_mark: crate::sys::runtime::quarantine::sift_rs_quar_needs_mark,
    sift_rs_quar_note_damage: crate::sys::runtime::quarantine::sift_rs_quar_note_damage,
    sift_rs_quar_persisting_get: crate::sys::runtime::quarantine::sift_rs_quar_persisting_get,
    sift_rs_quar_persisting_set: crate::sys::runtime::quarantine::sift_rs_quar_persisting_set,
    sift_rs_quar_publish: crate::sys::runtime::quarantine::sift_rs_quar_publish,
    sift_rs_quar_reap: crate::sys::runtime::quarantine::sift_rs_quar_reap,
    sift_rs_quar_record_local: crate::sys::runtime::quarantine::sift_rs_quar_record_local,
    sift_rs_quar_skip_local: crate::sys::runtime::quarantine::sift_rs_quar_skip_local,
    sift_rs_quar_spill_has: crate::sys::runtime::quarantine::sift_rs_quar_spill_has,
    sift_rs_quar_unpublished_get: crate::sys::runtime::quarantine::sift_rs_quar_unpublished_get,
    sift_rs_quar_unpublished_set: crate::sys::runtime::quarantine::sift_rs_quar_unpublished_set,
    sift_rs_quar_warn_due: crate::sys::runtime::quarantine::sift_rs_quar_warn_due,
    sift_err_fill: {
        unsafe extern "C" fn sift_err_fill(
            a0: *mut core::ffi::c_void,
            a1: u32,
            a2: u32,
            a3: u32,
            a4: *const core::ffi::c_char,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::runtime::shm_par::sift_err_fill(a0.cast(), a1, a2, a3, a4) }
        }
        sift_err_fill
    },
};
