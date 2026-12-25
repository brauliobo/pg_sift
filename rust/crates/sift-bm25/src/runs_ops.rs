//! Safe sorted-run shrinking plans, k-way sample-stream cut selection, segment
//! sample volume accounting, and run-dump delta varint encoding
//! (`src/bm25/bridge/runs_host.c`).

use core::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use sift_abi::varint::put_varint;
use sift_host::SiftError;

use crate::SIFT_MAX_TERM_BYTES;

/// One merge step in `plan_shrink_runs`: merge `inputs` runs and place the result at `dst`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShrinkStep {
    pub inputs: Vec<usize>,
    pub dst: usize,
}

/// Deterministic min-heap greedy run-shrinking plan (`sift_shrink_runs`).
///
/// Returns `(steps, final_order)` where each step merges `inputs` into slot `dst`,
/// and `final_order` lists the `target` surviving slot indices in ascending doc-count order.
#[must_use]
pub fn plan_shrink_runs(
    docs: &[u64],
    target: usize,
    fanin: usize,
) -> (Vec<ShrinkStep>, Vec<usize>) {
    let nruns = docs.len();
    if nruns <= target || target == 0 || fanin < 2 {
        return (Vec::new(), (0..nruns).collect());
    }
    let mut heap: BinaryHeap<(Reverse<u64>, Reverse<usize>)> = BinaryHeap::with_capacity(nruns);
    for (idx, &d) in docs.iter().enumerate() {
        heap.push((Reverse(d), Reverse(idx)));
    }
    let mut rem = nruns;
    let mut steps = Vec::new();
    while rem > target {
        let take = fanin.min(rem - target + 1);
        let mut inputs = Vec::with_capacity(take);
        let mut sum = 0u64;
        let mut dst = 0usize;
        for _ in 0..take {
            if let Some((Reverse(d), Reverse(idx))) = heap.pop() {
                inputs.push(idx);
                sum = sum.wrapping_add(d);
                dst = idx;
            }
        }
        steps.push(ShrinkStep { inputs, dst });
        heap.push((Reverse(sum), Reverse(dst)));
        rem -= take - 1;
    }
    let mut final_order = Vec::with_capacity(rem);
    while let Some((_, Reverse(idx))) = heap.pop() {
        final_order.push(idx);
    }
    (steps, final_order)
}

/// One decoded run-trailer sample (`SampleCursor` head in `runs_host.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SampleHead {
    pub term: Vec<u8>,
    pub physical: u64,
    pub logical: u64,
}

/// Output metrics of `compute_runs_cuts` (mirrors `SiftRunPlan` counters).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CutsPlanResult {
    pub cuts: Vec<Vec<u8>>,
    pub total_samples: u64,
    pub comparisons: u64,
    pub live_cursors: i32,
}

/// Host callbacks for `compute_runs_cuts` (`sift_runs_cuts`).
pub trait SampleStreamHost {
    /// Reads `(sample_count, logical_end, first_sample)` for run `run_idx`.
    fn init_run(&mut self, run_idx: usize) -> Result<(u64, u64, Option<SampleHead>), SiftError>;
    /// Advances run `run_idx` to its next sample, or `Ok(None)` when exhausted.
    fn next_sample(&mut self, run_idx: usize) -> Result<Option<SampleHead>, SiftError>;
    /// Writes a vector of per-run physical start offsets (`starts[..nruns]`).
    fn emit_starts(&mut self, starts: &[u64]) -> Result<(), SiftError>;
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
}

struct HeapSample {
    run_idx: usize,
    head: SampleHead,
}

impl PartialEq for HeapSample {
    fn eq(&self, other: &Self) -> bool {
        self.head.term == other.head.term && self.run_idx == other.run_idx
    }
}
impl Eq for HeapSample {}

impl Ord for HeapSample {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .head
            .term
            .cmp(&self.head.term)
            .then_with(|| other.run_idx.cmp(&self.run_idx))
    }
}

impl PartialOrd for HeapSample {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// K-way merges sorted run sample streams to pick byte-balanced term cuts and per-run physical
/// start offsets (`sift_runs_cuts` in `src/bm25/bridge/runs_host.c`).
pub fn compute_runs_cuts<H: SampleStreamHost>(
    host: &mut H,
    nruns: usize,
    min_bytes: u64,
    target_in: usize,
) -> Result<CutsPlanResult, SiftError> {
    let mut ends = vec![0u64; nruns];
    let mut starts = vec![0u64; nruns];
    let mut heap: BinaryHeap<HeapSample> = BinaryHeap::with_capacity(nruns);
    let mut total = 0u64;
    let mut samples = 0u64;
    let mut live_cursors = 0i32;

    for i in 0..nruns {
        let (left, end, first) = host.init_run(i)?;
        ends[i] = end;
        samples = samples.saturating_add(left);
        if let Some(head) = first {
            if head.term.is_empty() || head.term.len() > SIFT_MAX_TERM_BYTES {
                return Err(SiftError::Invariant {
                    msg: "sift: invalid build run sample length".to_owned(),
                });
            }
            total = total.saturating_add(end.saturating_sub(head.logical));
            starts[i] = head.physical;
            heap.push(HeapSample { run_idx: i, head });
            live_cursors += 1;
        }
    }

    let cap_by_bytes = total / min_bytes.max(1);
    let target = (target_in as u64).min(cap_by_bytes).min(samples) as usize;
    let mut res = CutsPlanResult {
        cuts: Vec::new(),
        total_samples: samples,
        comparisons: 0,
        live_cursors,
    };

    if target <= 1 {
        return Ok(res);
    }

    host.emit_starts(&starts)?;
    res.live_cursors += 1;

    let mut acc = 0u64;
    while let Some(top) = heap.pop() {
        let term = top.head.term.clone();
        let ncuts = res.cuts.len();
        let cut = ncuts + 1 < target
            && u128::from(acc) * (target as u128) >= u128::from(total) * ((ncuts + 1) as u128);

        let mut cur = top;
        loop {
            let ri = cur.run_idx;
            let at = cur.head.logical;
            starts[ri] = cur.head.physical;
            if let Some(nxt) = host.next_sample(ri)? {
                if nxt.term.is_empty() || nxt.term.len() > SIFT_MAX_TERM_BYTES {
                    return Err(SiftError::Invariant {
                        msg: "sift: invalid build run sample length".to_owned(),
                    });
                }
                acc = acc.saturating_add(nxt.logical.saturating_sub(at));
                heap.push(HeapSample {
                    run_idx: ri,
                    head: nxt,
                });
            } else {
                acc = acc.saturating_add(ends[ri].saturating_sub(at));
            }
            let same_term = if let Some(peek) = heap.peek() {
                res.comparisons += 1;
                peek.head.term == term
            } else {
                false
            };
            if !same_term {
                break;
            }
            if let Some(next_same) = heap.pop() {
                cur = next_same;
            } else {
                break;
            }
        }
        if cut {
            res.cuts.push(term);
            host.emit_starts(&starts)?;
        }
        host.check_interrupts()?;
    }

    Ok(res)
}

/// Computes per-sample volume deltas for one segment's dictionary samples (`seg_sample_cb` / `sift_segs_cuts`).
#[must_use]
pub fn compute_seg_sample_vols(
    offs: &[u64],
    nterms: &[u64],
    post_end: u64,
    term_cost: u64,
) -> Vec<u64> {
    let n = offs.len();
    let mut vols = vec![0u64; n];
    for i in 0..n {
        let next_off = if i + 1 < n {
            offs[i + 1]
        } else {
            post_end.max(offs[i])
        };
        vols[i] = next_off
            .saturating_sub(offs[i])
            .saturating_add(nterms[i].saturating_mul(term_cost));
    }
    vols
}

/// Encodes a batch of documents into run-dump delta-varint bytes (`dump_docs`).
pub fn encode_dump_docs(
    prev_key: &mut u64,
    keys: &[u64],
    dl: &[u16],
    fdl: &[u16],
    nf: usize,
    out: &mut Vec<u8>,
) {
    for i in 0..keys.len() {
        put_varint(out, keys[i] - *prev_key);
        put_varint(out, u64::from(dl[i]));
        for f in 0..nf {
            put_varint(out, u64::from(fdl[i * nf + f]));
        }
        *prev_key = keys[i];
    }
}

/// Encodes one term header into run-dump varint bytes (`dump_term`).
pub fn encode_dump_term(term: &[u8], df: u64, haspos: bool, out: &mut Vec<u8>) {
    put_varint(out, term.len() as u64);
    out.extend_from_slice(term);
    put_varint(out, df);
    put_varint(out, u64::from(haspos));
}

/// Encodes a batch of postings into run-dump delta-varint bytes (`dump_postings`).
pub fn encode_dump_postings(
    prev_key: &mut u64,
    keys: &[u64],
    tf: &[u8],
    dl: &[u16],
    pos: Option<&[u8]>,
    poslen: &[u32],
    out: &mut Vec<u8>,
) {
    let mut poff = 0usize;
    for j in 0..keys.len() {
        let gt1 = u64::from(tf[j] > 1);
        put_varint(out, ((keys[j] - *prev_key) << 1) | gt1);
        if tf[j] > 1 {
            out.push(tf[j]);
        }
        put_varint(out, u64::from(dl[j]));
        if let Some(pbytes) = pos {
            let plen = poslen[j] as usize;
            out.extend_from_slice(&pbytes[poff..poff + plen]);
            poff += plen;
        }
        *prev_key = keys[j];
    }
}
