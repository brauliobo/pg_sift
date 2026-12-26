//! Hooks into `sift-ffi`: sys runtime.

crate::agg_plan_hooks! {
    sys_runtime: SysRuntimeHooks;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_ask_due(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey, now_us: i64) -> bool;
    [extern "C" ] safe fn sift_rs_quar_cache_gen() -> u64;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_cache_has(key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_cache_refresh(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView);
    [] safe fn sift_rs_quar_consume_damage(sqlerrcode: i32) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_cost_estimate(index_pages: f64, startup: *mut f64, total: *mut f64, selectivity: *mut f64, correlation: *mut f64, pages: *mut f64);
    [unsafe ] unsafe fn sift_rs_quar_drain_asks(cb: Option<unsafe extern "C" fn(u32, *const sift_pg_core::sys::runtime::quarantine::CQuarKey, *const core::ffi::c_char)>);
    [unsafe ] unsafe fn sift_rs_quar_enqueue_ask(index_oid: u32, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey, subject: *const core::ffi::c_char) -> bool;
    [unsafe ] unsafe fn sift_rs_quar_find(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> i32;
    [] safe fn sift_rs_quar_guard_decision(known_out: bool, meta_flagged: bool, kind: u32) -> u8;
    [] safe fn sift_rs_quar_is_damaged(sqlerrcode: i32) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_local_confirmed(local: *const sift_pg_core::sys::runtime::quarantine::CQuarEntry, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_local_persisted(local: *const sift_pg_core::sys::runtime::quarantine::CQuarEntry, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_local_reason(local: *const sift_pg_core::sys::runtime::quarantine::CQuarEntry, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey, out: *mut u8, cap: usize) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_mark_persisted(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey, indexoid: u32, now_us: i64, has_info: bool, sqlerrcode: i32, reason: *const u8);
    [unsafe extern "C" ] unsafe fn sift_rs_quar_mark_unflaggable(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey);
    [unsafe extern "C" ] unsafe fn sift_rs_quar_needs_mark(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> bool;
    [] safe fn sift_rs_quar_note_damage(sqlerrcode: i32);
    [] safe fn sift_rs_quar_persisting_get() -> bool;
    [] safe fn sift_rs_quar_persisting_set(val: bool);
    [unsafe extern "C" ] unsafe fn sift_rs_quar_publish(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, local: *mut sift_pg_core::sys::runtime::quarantine::CQuarEntry, recovery: bool) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_reap(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, local: *mut sift_pg_core::sys::runtime::quarantine::CQuarEntry, gone: *const sift_pg_core::sys::runtime::quarantine::CQuarEntry, n: i32);
    [unsafe ] unsafe fn sift_rs_quar_record_local(local: *mut sift_pg_core::sys::runtime::quarantine::CQuarEntry, rec: *mut sift_pg_core::sys::runtime::quarantine::CQuarEntry, recovery: bool);
    [unsafe extern "C" ] unsafe fn sift_rs_quar_skip_local(local: *mut sift_pg_core::sys::runtime::quarantine::CQuarEntry, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey, indexoid: u32, now_us: i64, kind: u32, persisted: bool, out_slot: *mut i32) -> bool;
    [unsafe extern "C" ] unsafe fn sift_rs_quar_spill_has(v: *const sift_pg_core::sys::runtime::quarantine::CQuarShmView, key: *const sift_pg_core::sys::runtime::quarantine::CQuarKey) -> bool;
    [extern "C" ] safe fn sift_rs_quar_unpublished_get() -> bool;
    [] safe fn sift_rs_quar_unpublished_set(val: bool);
    [extern "C" ] safe fn sift_rs_quar_warn_due(relid: u32, now_us: i64) -> bool;
    [unsafe extern "C" ] unsafe fn sift_err_fill(err: *mut core::ffi::c_void, code: u32, arg0: u32, arg1: u32, msg: *const core::ffi::c_char);
}
