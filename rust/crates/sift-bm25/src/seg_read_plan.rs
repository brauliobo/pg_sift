//! Pure-Rust BM25 segment merge read-plan and run-shrink scheduling
//! (`#![forbid(unsafe_code)]`).

use sift_host::pg_consts_shared::MAX_MERGE_FANIN;

pub const SIFT_MAX_TERM_BYTES: usize = 255;
pub const BLOB_POSTING_BYTES: u64 = 8;
pub const DICT_ENTRY_BYTES: u64 = 32;
pub const SIFT_POSTW_BYTES: usize = 10;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTermCut {
    pub len: i32,
    pub term: [u8; SIFT_MAX_TERM_BYTES],
}

impl Default for CTermCut {
    fn default() -> Self {
        Self { len: 0, term: [0; SIFT_MAX_TERM_BYTES] }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSegReadPlan {
    pub edges: [u64; 2 * MAX_MERGE_FANIN],
    pub nedges: i32,
    pub depth: i32,
    pub inputs: usize,
}

impl Default for CSegReadPlan {
    fn default() -> Self {
        Self { edges: [0; 2 * MAX_MERGE_FANIN], nedges: 0, depth: 0, inputs: 0 }
    }
}

const _: () = assert!(core::mem::offset_of!(CSegReadPlan, nedges) == 2 * MAX_MERGE_FANIN * 8);
const _: () = assert!(core::mem::offset_of!(CSegReadPlan, depth) == 2 * MAX_MERGE_FANIN * 8 + 4);
const _: () = assert!(core::mem::offset_of!(CSegReadPlan, inputs) == 2 * MAX_MERGE_FANIN * 8 + 8);

impl CTermCut {
    pub fn bytes(&self) -> &[u8] {
        &self.term[..(self.len.max(0) as usize).min(self.term.len())]
    }
}

#[derive(Debug)]
pub struct SegmentSample {
    pub term: Box<[u8]>,
    pub volume: u64,
}

pub fn choose_cuts(samples: &mut [SegmentSample], min_bytes: u64, target: usize) -> Vec<CTermCut> {
    let total = samples.iter().fold(0u64, |acc, s| acc.wrapping_add(s.volume));
    let ranges = (target as u64).min(total / min_bytes.max(1)).min(samples.len() as u64);
    if ranges < 2 {
        return Vec::new();
    }
    sift_host::sort::sort_by(samples, &mut |x, y| x.term.cmp(&y.term));
    let mut cuts: Vec<CTermCut> = Vec::with_capacity(ranges as usize - 1);
    let mut acc = 0u64;
    for sample in samples {
        if acc.saturating_mul(ranges) >= total.saturating_mul((cuts.len() + 1) as u64)
            && cuts.last().is_none_or(|prev| sample.term.as_ref() > prev.bytes())
        {
            let len = sample.term.len().min(SIFT_MAX_TERM_BYTES);
            let mut cut = CTermCut { len: len as i32, ..CTermCut::default() };
            cut.term[..len].copy_from_slice(&sample.term[..len]);
            cuts.push(cut);
            if cuts.len() == ranges as usize - 1 {
                break;
            }
        }
        acc = acc.wrapping_add(sample.volume);
    }
    cuts
}

fn read_plan_edge(plan: &mut CSegReadPlan, edge: u64) {
    let mut i = plan.nedges as usize;
    plan.nedges += 1;
    while i > 0 && plan.edges[i - 1] > edge {
        plan.edges[i] = plan.edges[i - 1];
        i -= 1;
    }
    plan.edges[i] = edge;
}

pub fn sift_rs_seg_read_plan_add(plan: &mut CSegReadPlan, sb_lo: u32, sb_hi: u32, seg_input_bytes: usize) {
    read_plan_edge(plan, u64::from(sb_lo) * 2);
    read_plan_edge(plan, u64::from(sb_hi) * 2 + 1);
    let mut active = 0i32;
    for i in 0..(plan.nedges as usize) {
        if (plan.edges[i] & 1) != 0 {
            active -= 1;
        } else {
            active += 1;
        }
        if active > plan.depth {
            plan.depth = active;
        }
    }
    plan.inputs = plan.inputs.saturating_add(seg_input_bytes);
}

#[inline]
pub fn merge_reader_bytes(budget: usize) -> usize {
    budget / 2
}

pub fn sift_rs_seg_read_plan_fits(
    plan: &CSegReadPlan,
    budget: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
) -> bool {
    let reader = merge_reader_bytes(budget);
    let room = reader - reader / 4;
    let plan_bytes = plan
        .inputs
        .saturating_add((plan.depth.max(0) as usize).saturating_mul(seg_term_bytes.max(seg_sb_bytes)))
        .saturating_add(seg_sb_bytes);
    plan.inputs <= reader / 4 && plan_bytes <= room
}

pub fn sift_rs_seg_read_plan_docs(
    p: &CSegReadPlan,
    reader: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
) -> usize {
    let room = reader - reader / 4;
    let term_bytes =
        p.inputs.saturating_add((p.depth.max(0) as usize).saturating_mul(seg_term_bytes)).saturating_add(seg_sb_bytes);
    (reader / 2).min(reader - term_bytes.min(room))
}

pub fn sift_rs_seg_postings(budget: usize, test_knob: i32) -> u64 {
    if test_knob > 0 { test_knob as u64 } else { (budget / 10) as u64 }
}

pub fn sift_rs_merge_term_bytes(budget: usize, test_knob: i32) -> usize {
    let base = budget / 8;
    if test_knob > 0 { (((test_knob as usize) / 4).saturating_mul(SIFT_POSTW_BYTES)).min(base) } else { base }
}

pub fn sift_rs_shrink_work_docs(docs: &[u64], nruns: i32, target: i32, fanin: i32) -> u64 {
    if nruns <= target || nruns <= 0 || target <= 0 || fanin < 2 || docs.is_empty() {
        return 0;
    }
    let mut heap = std::collections::BinaryHeap::with_capacity(docs.len());
    for &d in docs {
        heap.push(core::cmp::Reverse(d));
    }
    let (mut rem, tgt, fi, mut total) = (nruns as usize, target as usize, fanin as usize, 0u64);
    while rem > tgt {
        let take = fi.min(rem - tgt + 1);
        let mut sum = 0u64;
        for _ in 0..take {
            if let Some(core::cmp::Reverse(d)) = heap.pop() {
                sum = sum.wrapping_add(d);
            }
        }
        heap.push(core::cmp::Reverse(sum));
        total = total.wrapping_add(sum);
        rem -= take - 1;
    }
    total
}
