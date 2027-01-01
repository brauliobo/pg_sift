use sift_table_am::cache_util_engine::{granule_holds_all_tids, mark_dense_vblock_seen};
use sift_table_am::vm_plan::SIFT_TBL_OFFMASK_WORDS;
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
