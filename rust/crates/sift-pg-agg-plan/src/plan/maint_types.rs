use sift_pg_core::sys::runtime::maint::sched::CMaintSlot;
pub use sift_plan_ir::maint_abi_types::{CMaintHistoryEntry, CMaintRelObs, DirSnapInfo};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMaintObsView {
    pub rel_obs: *mut CMaintRelObs,
    pub rel_obs_next: *mut u32,
    pub rel_head: *const i32,
    pub slot: *const CMaintSlot,
    pub history: *mut CMaintHistoryEntry,
    pub history_seq: *mut u64,
    pub history_next: *mut u32,
    pub rss_checks: *mut u64,
    pub rss_trim_count: *mut u64,
    pub rss_released_bytes: *mut u64,
    pub rss_peak_rss_bytes: *mut u64,
    pub rss_last_rss_before: *mut u64,
    pub rss_last_rss_after: *mut u64,
    pub rss_last_budget_bytes: *mut u64,
}
