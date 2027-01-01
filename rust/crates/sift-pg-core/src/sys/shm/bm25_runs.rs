use crate::abi::consts::MAX_MERGE_FANIN;
use core::cmp::Ordering;

pub use sift_bm25::seg_read_plan::{
    BLOB_POSTING_BYTES, CSegReadPlan, CTermCut, DICT_ENTRY_BYTES, SIFT_MAX_TERM_BYTES, cmp_terms,
    sift_rs_merge_term_bytes, sift_rs_seg_postings, sift_rs_seg_read_plan_add, sift_rs_seg_read_plan_docs,
    sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};
#[derive(Debug, Clone, Copy)]
pub struct RunSample<'a> {
    pub off: u64,
    pub vol: u64,
    pub term: &'a [u8],
}
pub fn runs_choose_cuts(samples: &mut [RunSample<'_>], min_bytes: u64, target: i32) -> Vec<CTermCut> {
    if target < 2 {
        return Vec::new();
    }
    let mut total = 0u64;
    for s in samples.iter() {
        total = total.wrapping_add(s.vol);
    }
    let nranges = (target as u64).min(total / min_bytes.max(1)).min(samples.len() as u64) as usize;
    if nranges < 2 {
        return Vec::new();
    }
    sift_host::sort::sort_by(samples, &mut |x, y| cmp_terms(x.term, y.term));
    let mut cuts = Vec::<CTermCut>::with_capacity(nranges - 1);
    let mut acc = 0u64;
    for s in samples.iter() {
        if cuts.len() >= nranges - 1 {
            break;
        }
        let take = if acc.saturating_mul(nranges as u64) < total.saturating_mul((cuts.len() + 1) as u64) {
            false
        } else if let Some(prev) = cuts.last() {
            cmp_terms(s.term, &prev.term[..prev.len as usize]) == Ordering::Greater
        } else {
            true
        };
        if take {
            let len = s.term.len().min(SIFT_MAX_TERM_BYTES);
            let mut cut = CTermCut { len: len as i32, ..Default::default() };
            cut.term[..len].copy_from_slice(&s.term[..len]);
            cuts.push(cut);
        }
        acc = acc.wrapping_add(s.vol);
    }
    cuts
}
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
