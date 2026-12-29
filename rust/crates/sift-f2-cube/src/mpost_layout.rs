//! `O(N)` member-postings layout index and verbatim-merge classifier.
//!
//! Replaces repeated `O(N_parts)` linear scans over `(parts, part_ids)` with a
//! single `O(N_parts)` index backed by `FxBuildHasher`, and classifies worker
//! source parts into verbatim-copyable vs boundary decode-and-merge parts.

use sift_abi::hash::FxBuildHasher;
use std::collections::HashMap;

pub const MPOST_GEN_HASH_INIT: u64 = 0x9E37_79B9_7F4A_7C15;
pub const MPOST_GEN_HASH_MUL: u64 = 1_315_423_911;

/// One live part-map entry fed into [`MpostLayoutIndex::build`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MpostPartMapInput {
    pub part_id: u64,
    pub part_gen: u64,
    pub base_granule_idx: u32,
    pub ngranules: u32,
}

/// One contiguous granule span belonging to a partition in an `mpost` layout.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MpostSpan {
    pub global_base: u32,
    pub local_base: u32,
    pub ngranules: u32,
    /// Original index in the input `(parts, part_ids)` arrays.
    pub entry_idx: u32,
}

/// Precomputed layout summary for a single `part_id`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MpostPartSummary {
    pub ngranules: u32,
    pub base_granule: u32,
    pub gen_hash: u64,
    pub span_start: u32,
    pub span_count: u32,
}

/// `O(N)` index over `(parts, part_ids)` mapping `part_id -> (summary, spans)`.
#[derive(Clone, Debug, Default)]
pub struct MpostLayoutIndex {
    by_pid: HashMap<u64, MpostPartSummary, FxBuildHasher>,
    spans: Vec<MpostSpan>,
    live_pids: Vec<u64>,
}

impl MpostLayoutIndex {
    /// Builds the layout index in `O(N)` time over all entries with
    /// `part_gen != 0 && ngranules > 0`.
    #[must_use]
    pub fn build(entries: &[MpostPartMapInput]) -> Self {
        let mut by_pid: HashMap<u64, MpostPartSummary, FxBuildHasher> =
            HashMap::with_capacity_and_hasher(entries.len(), FxBuildHasher::default());
        let mut total_spans = 0usize;

        for e in entries {
            if e.part_gen == 0 || e.ngranules == 0 {
                continue;
            }
            total_spans += 1;
            let sum = by_pid.entry(e.part_id).or_insert_with(|| MpostPartSummary {
                ngranules: 0,
                base_granule: e.base_granule_idx,
                gen_hash: MPOST_GEN_HASH_INIT,
                span_start: 0,
                span_count: 0,
            });
            sum.ngranules = sum.ngranules.wrapping_add(e.ngranules);
            sum.gen_hash = sum.gen_hash.wrapping_mul(MPOST_GEN_HASH_MUL)
                ^ e.part_gen
                ^ (u64::from(e.ngranules) << 32);
            sum.span_count += 1;
        }

        let mut live_pids: Vec<u64> = by_pid.keys().copied().collect();
        live_pids.sort_unstable();

        let mut cursor = 0u32;
        for &pid in &live_pids {
            if let Some(sum) = by_pid.get_mut(&pid) {
                sum.span_start = cursor;
                cursor += sum.span_count;
            }
        }

        let mut spans = vec![MpostSpan::default(); total_spans];
        let mut write_pos: HashMap<u64, (u32, u32), FxBuildHasher> =
            HashMap::with_capacity_and_hasher(by_pid.len(), FxBuildHasher::default());
        for (&pid, sum) in &by_pid {
            write_pos.insert(pid, (sum.span_start, 0));
        }

        for (idx, e) in entries.iter().enumerate() {
            if e.part_gen == 0 || e.ngranules == 0 {
                continue;
            }
            if let Some((slot, local)) = write_pos.get_mut(&e.part_id) {
                spans[*slot as usize] = MpostSpan {
                    global_base: e.base_granule_idx,
                    local_base: *local,
                    ngranules: e.ngranules,
                    entry_idx: idx as u32,
                };
                *slot += 1;
                *local = local.wrapping_add(e.ngranules);
            }
        }

        Self {
            by_pid,
            spans,
            live_pids,
        }
    }

    /// Sorted ascending unique live `part_id`s.
    #[must_use]
    pub fn live_pids(&self) -> &[u64] {
        &self.live_pids
    }

    /// `O(1)` lookup of a `part_id`'s layout summary.
    #[must_use]
    pub fn summary(&self, part_id: u64) -> Option<MpostPartSummary> {
        self.by_pid.get(&part_id).copied()
    }

    /// `O(1)` lookup of a `part_id`'s granule spans.
    #[must_use]
    pub fn spans(&self, part_id: u64) -> &[MpostSpan] {
        match self.by_pid.get(&part_id) {
            Some(sum) => {
                let start = sum.span_start as usize;
                let end = start + sum.span_count as usize;
                &self.spans[start..end]
            }
            None => &[],
        }
    }

    /// Binary-searches `part_id`'s spans to map a part-local granule index to a
    /// global granule index.
    #[must_use]
    pub fn local_to_global(&self, part_id: u64, lg: u32) -> Option<u32> {
        let spans = self.spans(part_id);
        let (mut l, mut r) = (0usize, spans.len());
        while l < r {
            let m = l + ((r - l) >> 1);
            let sp = spans[m];
            if lg < sp.local_base {
                r = m;
            } else if lg >= sp.local_base + sp.ngranules {
                l = m + 1;
            } else {
                return Some(sp.global_base + (lg - sp.local_base));
            }
        }
        None
    }
}

/// Minimal descriptor of one part inside a worker's `member_postings` section.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MpostSourcePart {
    pub part_id: u64,
    pub ngranules: u32,
    pub part_gen_hash: u64,
    pub is_v2: bool,
}

/// Merge action chosen for each live `part_id` present in at least one worker.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MpostMergeAction {
    /// Present in exactly one worker with matching `(ngranules, gen_hash, version)`.
    Verbatim { source_idx: u32, part_idx: u32 },
    /// Straddles multiple workers or has a mismatched layout/version.
    DecodeMerge,
}

/// Plan entry for one live `part_id` in ascending `part_id` order.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MpostMergePlanEntry {
    pub part_id: u64,
    pub action: MpostMergeAction,
}

/// Classifies all live `part_id`s across worker sources into `Verbatim` vs
/// `DecodeMerge` in `O(N_parts)` time, preserving ascending `part_id` order.
#[must_use]
pub fn classify_mpost_merge_sources(
    out_layout: &MpostLayoutIndex,
    target_v2: bool,
    sources: &[&[MpostSourcePart]],
) -> Vec<MpostMergePlanEntry> {
    let total_src_parts: usize = sources.iter().map(|s| s.len()).sum();
    let mut seen: HashMap<u64, (u32, u32, u32), FxBuildHasher> =
        HashMap::with_capacity_and_hasher(total_src_parts, FxBuildHasher::default());

    for (src_idx, parts) in sources.iter().enumerate() {
        for (part_idx, sp) in parts.iter().enumerate() {
            seen.entry(sp.part_id)
                .and_modify(|e| e.0 = e.0.saturating_add(1))
                .or_insert((1, src_idx as u32, part_idx as u32));
        }
    }

    let mut plan = Vec::with_capacity(out_layout.live_pids().len().min(seen.len()));
    for &pid in out_layout.live_pids() {
        let Some(&(cnt, src_idx, part_idx)) = seen.get(&pid) else {
            continue;
        };
        let Some(sum) = out_layout.summary(pid) else {
            continue;
        };
        let action = if cnt == 1 {
            let sp = sources[src_idx as usize][part_idx as usize];
            if sp.ngranules == sum.ngranules
                && sp.part_gen_hash == sum.gen_hash
                && sp.is_v2 == target_v2
            {
                MpostMergeAction::Verbatim {
                    source_idx: src_idx,
                    part_idx,
                }
            } else {
                MpostMergeAction::DecodeMerge
            }
        } else {
            MpostMergeAction::DecodeMerge
        };
        plan.push(MpostMergePlanEntry {
            part_id: pid,
            action,
        });
    }
    plan
}
