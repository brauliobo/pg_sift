use sift_host::SiftError;
use sift_table_am::cache_util_engine::{
    granule_holds_all_tids, mark_dense_vblock_seen, vm_clear_ranges_page_batches, vm_clear_ranges_stripe_mask,
};
use sift_table_am::vm_plan::{SIFT_TBL_OFFMASK_WORDS, SIFT_VM_WORDS_PER_PAGE};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClearRange {
    pub lo: u32,
    pub hi: u32,
}
pub fn sift_rs_f2_dense_vblock_mark(
    tid_min: u64,
    tid_max: u64,
    nrows: u16,
    vb: u32,
    seen: &mut [u64; SIFT_TBL_OFFMASK_WORDS],
) -> bool {
    if !granule_holds_all_tids(tid_min, tid_max, nrows) {
        return false;
    }
    mark_dense_vblock_seen(tid_min, tid_max, vb, seen);
    true
}
pub fn sift_rs_f2_vm_clear_stripes(ranges: &[CClearRange]) -> u32 {
    let rs = ranges;
    let pairs: Vec<(u32, u32)> = rs.iter().map(|r| (r.lo, r.hi)).collect();
    vm_clear_ranges_stripe_mask(&pairs)
}
/// Calls `clear` for every page of the map that `ranges` touch, until it returns false because the map ends.
pub fn sift_rs_f2_vm_clear_pages(
    ranges: &[CClearRange],
    mut clear: impl FnMut(u64, &[u64; SIFT_VM_WORDS_PER_PAGE]) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    let pairs: Vec<(u32, u32)> = ranges.iter().map(|r| (r.lo, r.hi)).collect();
    for (base, words) in vm_clear_ranges_page_batches(&pairs) {
        if !clear(base, &words)? {
            break;
        }
    }
    Ok(())
}
