use crate::c::CAbiHost;

use core::ffi::c_void;
use sift_host::SiftError;
use sift_host::check_interrupts;
pub use sift_pg_agg_exec::shared::plan::group_du64_grouped::SiftRsDu64G;
use sift_planner::distinct_du64g::Du64GCore;
use sift_planner::distinct_u64::{SiftDuStats, du64_pair_hash};
pub fn sift_rs_du64g_create(budget_bytes: u64, radix_cap: u64) -> Box<SiftRsDu64G> {
    Box::new(SiftRsDu64G(Du64GCore::new(budget_bytes, radix_cap)))
}
pub unsafe extern "C" fn sift_rs_du64g_drop(d: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(d.cast::<SiftRsDu64G>()) };
}
pub fn add_batch(
    set: &mut SiftRsDu64G,
    gids: &[u32],
    values: &[u64],
    mut stats: Option<&mut SiftDuStats>,
) -> Result<u32, SiftError> {
    if gids.len() != values.len() {
        return Err(SiftError::invalid("distinct batch must have one group per value"));
    }
    for (i, (&group, &value)) in gids.iter().zip(values).enumerate() {
        if i & 255 == 0 {
            check_interrupts(&CAbiHost)?;
        }
        if !set.0.put_one(group, value, du64_pair_hash(value, group), stats.as_deref_mut()) {
            return Ok(i as u32);
        }
    }
    Ok(values.len() as u32)
}
pub fn prepare_groups(set: &mut SiftRsDu64G, limit: u64, stats: Option<&mut SiftDuStats>) -> Result<(), SiftError> {
    set.0.prepare_groups(limit, stats, || check_interrupts(&CAbiHost))
}
pub fn prepare_pairs(set: &mut SiftRsDu64G, limit: u64, stats: Option<&mut SiftDuStats>) -> Result<(), SiftError> {
    set.0.prepare_pairs(limit, stats, || check_interrupts(&CAbiHost))
}
pub fn cursor_next_pair(
    set: Option<&SiftRsDu64G>,
    cursor: Option<&mut u64>,
    gid: Option<&mut u32>,
    second: Option<&mut u64>,
    next: impl FnOnce(&Du64GCore, &mut u64) -> Option<(u32, u64)>,
) -> bool {
    let (Some(set), Some(cursor), Some(gid), Some(second)) = (set, cursor, gid, second) else { return false };
    let Some(pair) = next(&set.0, cursor) else { return false };
    (*gid, *second) = pair;
    true
}
