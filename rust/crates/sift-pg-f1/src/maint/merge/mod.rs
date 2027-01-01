pub mod dispatch;
pub mod driver;
pub mod exec;
pub mod hooks;
pub mod orch;
pub mod out;
pub mod step;
use crate::bm25::SiftSegEntry;
use crate::maint::pick::SbSpansC;
use crate::maint::sift_rs_maint_is_partition;
use core::ffi::c_int;
use sift_f1_col::merge_plan::{ViewSegs, key_chain, mark_key_overlap, mark_overlays};
pub(crate) unsafe fn sift_rs_col_view_overlays(
    imm: &[SiftSegEntry],
    units: &[u32],
    spans: &[SbSpansC],
    over: &mut [bool],
) {
    unsafe {
        if imm.is_empty() {
            return;
        }
        let docs: Vec<u64> = imm.iter().map(|e| e.ndocs).collect();
        let generation: Vec<u64> = imm.iter().map(|e| e.seg_gen).collect();
        let by_tid: Vec<bool> = spans.iter().map(|s| s.by_tid).collect();
        let spans: Vec<Vec<(u32, u32)>> = spans
            .iter()
            .map(|s| {
                let r = crate::guard::opt_slice(s.r, s.n as usize);
                r.iter().map(|s| (s.lo, s.hi)).collect()
            })
            .collect();
        let segs = ViewSegs { docs: &docs, generation: &generation, units, spans: &spans, by_tid: &by_tid };
        mark_overlays(&segs, over);
    }
}
fn key_ranges(lo: &[i64], hi: &[i64]) -> Vec<(i64, i64)> {
    lo.iter().copied().zip(hi.iter().copied()).collect()
}
pub(crate) fn sift_rs_col_view_key_overlap(
    imm: &[SiftSegEntry],
    lo: &[i64],
    hi: &[i64],
    after_build: bool,
    over: &mut [bool],
    key_over: &mut [bool],
) -> c_int {
    if imm.is_empty() {
        return 0;
    }
    let keys = key_ranges(lo, hi);
    let partition: Vec<bool> = imm.iter().map(sift_rs_maint_is_partition).collect();
    mark_key_overlap(&keys, &partition, after_build, over, key_over) as i32
}
pub(crate) fn sift_rs_col_key_chain(lo: &[i64], hi: &[i64], runs: &mut bool) -> bool {
    let keys = key_ranges(lo, hi);
    let (chained, same_key) = key_chain(&keys);
    *runs = same_key;
    chained
}
