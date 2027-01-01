use crate::plan::group::du64_grouped::SiftRsDu64G;
use core::ffi::c_void;
use sift_abi::acc::Acc;
pub use sift_pg_agg_exec::shared::plan::dist_tiered::SiftRsTieredSet;
use sift_planner::distinct_tiered::TieredSetCore;
pub use sift_planner::distinct_tiered::tiered_finalize;
use sift_planner::distinct_u64::SiftDuStats;
pub fn sift_rs_tiered_create(budget_bytes: u64) -> Box<SiftRsTieredSet> {
    Box::new(SiftRsTieredSet(TieredSetCore::new(budget_bytes)))
}
pub unsafe extern "C" fn sift_rs_tiered_drop(ts: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(ts.cast::<SiftRsTieredSet>()) };
}
pub fn add_slow(
    ts: Option<&mut SiftRsTieredSet>,
    flat: Option<&mut SiftRsDu64G>,
    budget: u64,
    acc: &mut Acc,
    gid: u32,
    val: u64,
    stats: Option<&mut SiftDuStats>,
) -> i32 {
    TieredSetCore::add_slow_tier(ts.map(|t| &mut t.0), flat.map(|d| &mut d.0), budget, acc, gid, val, stats)
}
pub fn drain_collect(ts: Option<&mut SiftRsTieredSet>, acc: &mut Acc, out: &mut [u64]) -> u32 {
    TieredSetCore::drain_collect(ts.map(|t| &mut t.0), acc, out)
}
