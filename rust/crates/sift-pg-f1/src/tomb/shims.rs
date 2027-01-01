use crate::store::host::{InspectLimits, InspectRuntime};
use crate::store::shims::prelude::*;
use sift_pg_base::pg_leaf;
pub(crate) fn sift_f1lt_stats_add(stats: Option<&mut sift_abi::handles::SiftAggScanStats>, live: i64, removed: i64) {
    let stats = stats.map_or(ptr::null_mut(), ptr::from_mut);
    let mut a = pg_leaf!(InspectRuntime; n0: 11, p0: stats, i0: live, i1: removed);
    unsafe { a.read() };
}
pub(crate) fn sift_f1lt_visit_journal_summary() {
    visit_phase(0);
}
pub(crate) fn sift_f1lt_visit_journal_phase(which: c_int) {
    visit_phase(match which {
        0 => 1,
        1 => 2,
        2 => 3,
        _ => 4,
    });
}
pub(crate) use crate::store::shims::prelude::f1lt_journal_test_note as sift_f1lt_journal_test_note;
pub(crate) use crate::store::shims::prelude::f1lt_read_tomb_page_rs as sift_f1lt_read_tomb_page_try;
pub(super) fn sync_mem_params() -> (u64, u64, u64) {
    let mut a = InspectLimits::default();
    unsafe { a.read() };
    (sift_cache_limit_bytes() as u64, a.u0, sift_mem_maint_kb() as u64)
}
pub(crate) use crate::store::shims::prelude::f1lt_jdir_read_page_rs as sift_f1lt_jdir_read_page_try;
pub(crate) fn sift_f1tw_lock_try(rel: &sift_abi::HostRel, excl: bool) -> Result<(), sift_host::SiftError> {
    crate::store::host::try_lock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl)
}
pub(crate) fn sift_f1tw_unlock(rel: &sift_abi::HostRel, excl: bool) {
    unlock_page(rel, SIFT_TOMB_LOCK_BLKNO, excl);
}
pub(crate) fn sift_store_space_exclusive(on: bool) {
    crate::store::ops::sift_store_space_exclusive(on);
}
