use super::*;
fn host() -> &'static MaintHost {
    &super::host().maint
}
sift_pg_base::host_table! {
MaintHost;
rs_safe fn sift_maint_worker_blocker(diag: &CMaintDiag) -> Option<std::ffi::CString>;
rs_safe fn sift_f2_pace_active() -> bool;
c_safe fn sift_f2_pace_pages(npages: u64);
c_safe fn sift_f2_pace_pay();
c_unsafe fn sift_f2_maint_note_flushes(rel: *mut sift_abi::HostRel, entries: *const sift_pg_table::types::CSiftPartitionEntry, n: c_int);
rs_safe fn sift_f2_pace_reset();
c_safe fn sift_f2_step_budget() -> u64;
c_safe fn sift_maint_standby_blocks_tail() -> bool;
c_safe fn sift_maint_record_build(rel: u32);
c_unsafe fn sift_standby_safe_horizon(index: *mut sift_abi::HostRel, urgent_freeze: bool) -> u64;
rs_safe fn sift_maint_worker_budget_bytes(nparticipants: c_int, noperators: c_int) -> usize;
rs_safe fn sift_pacer_defer(tier: u32, rel: u32) -> bool;
rs_safe fn sift_pacer_note_lock_yield(rel: u32);
c_safe fn sift_pacer_note_rel_write(rel: u32, bytes: u64);
c_safe fn sift_pacer_should_yield(tier: u32, db: u32, now: i64) -> bool;
c_safe fn sift_maint_active_workers() -> c_int;
c_safe fn sift_maint_diag() -> CMaintDiag;
c_unsafe fn sift_maint_enqueue_here(req: *const CMaintReq) -> u32;
c_safe fn sift_maint_here_available() -> bool;
rs_safe fn sift_maint_last_run(rel: u32, kind: u32) -> i64;
c_safe fn sift_maint_note_tail_deferred(db: u32);
rs_safe fn sift_maint_objects(bytes: u64);
rs_unsafe fn sift_maint_page_write_cost(rel: *mut sift_abi::HostRel, pages: u64) -> u64;
rs_safe fn sift_maint_set_cursor(claim: &CMaintClaim, cursor: &CMaintCursor);
rs_safe fn sift_maint_skip(why: u32);
rs_safe fn sift_maint_skip_until(why: u32, horizon: u64);
c_safe fn sift_maint_stage(phase: u32, done: u64, total: u64);
c_safe fn sift_maint_step_active() -> bool;
c_safe fn sift_maint_step_begin() -> bool;
c_safe fn sift_maint_step_bytes() -> u64;
c_safe fn sift_maint_step_can_write_est(budget: u64, bytes: u64, indivisible: bool) -> bool;
c_safe fn sift_maint_step_end();
rs_safe fn sift_maint_step_note_cut();
c_safe fn sift_maint_step_spent(budget: u64) -> bool;
c_safe fn sift_maint_written(bytes: u64);
rs_safe fn sift_maint_clean_get(db: u32, spc: u32, relnum: u32) -> Option<sift_maint::sched_abi_types::CMaintCleanStamp>;
rs_safe fn sift_maint_clean_set(stamp: &sift_maint::sched_abi_types::CMaintCleanStamp);
rs_safe fn sift_maint_step_lock(kind: u32, part_id: u64) -> c_int;
c_unsafe fn sift_maint_rel_vacuum_begin(relid: u32, capture_cutoff: bool) -> bool;
rs_safe fn sift_maint_rel_vacuum_compacted(relid: u32, parts: &[u64]);
c_unsafe fn sift_maint_rel_vacuum_end(relid: u32, succeeded: bool, keep_hold: bool);
c_unsafe fn sift_vacuum_owes(
    info: *mut sift_pg_sys::pg::IndexVacuumInfo,
    space: unsafe extern "C" fn(*mut sift_abi::HostRel, *const c_void, c_int),
    arg: *const c_void,
) -> bool;
c_safe fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64;
c_safe fn sift_vacuum_say_deferred(message_level: c_int, written: u64);
rs_safe fn sift_vacuum_snapshot_blocked() -> bool;
}
