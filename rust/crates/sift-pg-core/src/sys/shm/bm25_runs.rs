use crate::abi::consts::MAX_MERGE_FANIN;

pub use sift_bm25::seg_read_plan::{
    BLOB_POSTING_BYTES, CSegReadPlan, DICT_ENTRY_BYTES, sift_rs_merge_term_bytes, sift_rs_seg_postings,
    sift_rs_seg_read_plan_add, sift_rs_seg_read_plan_docs, sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};
pub fn sift_rs_seg_read_plan_admit(
    ranges: &[(u32, u32)],
    max_workers: i32,
    seg_input_bytes: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
    budget_for: impl Fn(i32) -> usize,
) -> (i32, i32, bool) {
    if ranges.is_empty() {
        return (0, 0, false);
    }
    let nu = ranges.len();
    let mut full = CSegReadPlan { inputs: 0, depth: 0, nedges: 0, edges: [0; 2 * MAX_MERGE_FANIN] };
    for &(lo, hi) in ranges {
        sift_rs_seg_read_plan_add(&mut full, lo, hi, seg_input_bytes);
    }
    let mw = max_workers.max(0);
    for w in (0..=mw).rev() {
        if sift_rs_seg_read_plan_fits(&full, budget_for(w + 1), seg_term_bytes, seg_sb_bytes) {
            return (nu as i32, w, false);
        }
    }
    for w in (0..=mw).rev() {
        let budget = budget_for(w + 1);
        let mut plan = CSegReadPlan { inputs: 0, depth: 0, nedges: 0, edges: [0; 2 * MAX_MERGE_FANIN] };
        let mut k = 0usize;
        for (idx, &(lo, hi)) in ranges.iter().enumerate() {
            sift_rs_seg_read_plan_add(&mut plan, lo, hi, seg_input_bytes);
            if !sift_rs_seg_read_plan_fits(&plan, budget, seg_term_bytes, seg_sb_bytes) {
                break;
            }
            k = idx + 1;
        }
        if k >= nu.min(2) {
            return (k as i32, w, false);
        }
    }
    (nu.min(2) as i32, 0, true)
}
pub fn sift_rs_run_file_fmt(worker: i32, run: i32) -> [u8; 32] {
    let mut buf = [0; 32];
    sift_pg_base::cstr::write_cstr_buf(&mut buf, format!("sift-run-{worker}-{run}").as_bytes());
    buf
}
