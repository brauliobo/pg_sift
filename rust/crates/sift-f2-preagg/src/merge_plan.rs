//! Safe preagg relink/merge planning, cube/range builder state machine,
//! NULL-safe dictionary matching, k-way dictionary sort/merge, and contrib-patch
//! helpers (`src/col/f2/preagg/{merge_runs,merge_index,build_index,build_write_ranges,build_index_cd,merge,contrib_patch}.c`).

pub use crate::freshness::SIFT_DERIVED_BATCH_CD;
use crate::ops_abi_types::PreaggRange;
use core::cmp::{Ordering, Reverse};
use sift_abi::ffi::CSiftGranuleState;
use sift_f2_wire::abi_consts::preagg_scope::SIFT_PREAGG_DEAD_PCT;
use sift_f2_wire::abi_consts::shared::SIFT_GSTATE_HAS_DV;
use sift_f2_wire::abi_structs_abi_types::CSiftCompactLineageGran;
use std::collections::BinaryHeap;

pub const SIFT_CLNG_GRAN_EXACT: u32 = 1 << 0;
pub const SIFT_CLNG_GRAN_DV_EXCISED: u32 = 1 << 1;
pub const SIFT_CLNG_GRAN_COL_LINEAGE: u32 = 1 << 3;

pub const SIFT_DERIVED_HAS_WHERE_EXC: u32 = 1 << 1;
pub const SIFT_DERIVED_BASE_DICT_REF: u32 = 1 << 3;
pub const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1 << 4;
pub const SIFT_DERIVED_UNSETTLED_DV: u32 = 1 << 6;
pub const SIFT_DERIVED_BATCH_DV: u32 = 1 << 8;
pub const SIFT_DERIVED_PART_PARTIALS: u32 = 1 << 11;

pub const SIFT_DERIVED_GRANULE_LINKS: u8 = 3;
/// The most payloads one source part may be spread over before they are written again as one.
pub const SIFT_DERIVED_MAX_PAYLOAD_LEVELS: usize = 64;
/// A part with more records than this is written again as a whole.
const REPACK_MAX_RECORDS: u64 = 4;
pub const SIFT_PREAGG_GRANULE: u8 = 1;
pub use sift_abi::format::SIFT_F2_FMT_2_4;

pub const SEC_PREAGG: u16 = 0x0201;
pub const SEC_PREAGG_ROLLUP: u16 = 0x0203;
pub const SEC_DERIVED_LIST: u16 = 0x0210;
pub(crate) const SEC_LOOKUP_DEPS: u16 = 0x021B;

/// Whether a summary made without deletes is still true of a granule that a merge wrote.
#[inline]
pub const fn is_gran_dv_clean(
    rec_src_dv_gen: u64,
    rec_src_ndead: u32,
    gran_flags: u32,
    folded: Option<&CSiftGranuleState>,
) -> bool {
    if rec_src_dv_gen != 0 || rec_src_ndead != 0 {
        return false;
    }
    if (gran_flags & SIFT_CLNG_GRAN_DV_EXCISED) != 0 {
        return false;
    }
    match folded {
        Some(state) => state.flags & SIFT_GSTATE_HAS_DV == 0,
        None => true,
    }
}

/// Rewrite/slice eligibility decision for one contiguous exact run in
/// `sift_merge_build_gran_runs`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MergeRunRewritePlan {
    pub is_subrange: bool,
    pub needs_dv_strip: bool,
    pub can_slice: bool,
    pub slice_oob: bool,
    pub needs_rewrite: bool,
}

/// Evaluates whether a contiguous exact run can be carried as a slice or requires
/// rewrite, returning `None` if an unrewritable `SIFT_DERIVED_GRANULE_PAYLOAD`
/// record would need rewriting (`sift_merge_build_gran_runs` in `merge_runs.c`).
pub const fn eval_merge_run_rewrite(
    rec_flags: u32,
    rec_src_dv_gen: u64,
    rec_src_ndead: u32,
    rec_part_ngranules: u32,
    rec_is_slice: bool,
    payload_id: u64,
    rel_off: u32,
    phys_off: u32,
    span: u32,
    range_len: u32,
    out_gran: u32,
    total_ng: u32,
    write_ceiling: i32,
    needs_remap: bool,
    needs_corr: bool,
    route_changed: bool,
) -> Option<MergeRunRewritePlan> {
    let is_subrange = rel_off != 0 || span != range_len;
    let needs_dv_strip = rec_src_dv_gen != 0 || rec_src_ndead != 0 || (rec_flags & SIFT_DERIVED_BATCH_CD) != 0;
    let is_gran_payload = (rec_flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0;
    let can_slice = !is_gran_payload
        && payload_id != 0
        && write_ceiling >= SIFT_F2_FMT_2_4 as i32
        && rec_part_ngranules <= u16::MAX as u32
        && phys_off <= u16::MAX as u32
        && span <= u16::MAX as u32
        && (phys_off as u64) + (span as u64) <= (rec_part_ngranules as u64)
        && out_gran >= phys_off
        && ((out_gran - phys_off) as u64) + (rec_part_ngranules as u64) <= (total_ng as u64);
    let slice_oob = rec_is_slice
        && (out_gran < phys_off || ((out_gran - phys_off) as u64) + (rec_part_ngranules as u64) > (total_ng as u64));
    let needs_rewrite =
        needs_remap || needs_dv_strip || (is_subrange && !can_slice) || needs_corr || route_changed || slice_oob;
    if needs_rewrite && is_gran_payload {
        return None;
    }
    Some(MergeRunRewritePlan { is_subrange, needs_dv_strip, can_slice, slice_oob, needs_rewrite })
}

/// Validates that planned relink runs partition `[0, ng)` contiguously without gaps
/// or overlaps (`relink_granules` safety invariant preventing mid-run yield gaps).
pub fn validate_relink_runs_contiguous(runs: &[(u32, u32)], total_ng: u32) -> bool {
    let mut cursor = 0u64;
    for &(out_gran, span) in runs {
        if span == 0 || u64::from(out_gran) != cursor {
            return false;
        }
        cursor = cursor.saturating_add(u64::from(span));
    }
    cursor == u64::from(total_ng)
}

/// Validates per-granule column-lineage carry eligibility (`sift_merge_try_col_lineage_carry`).
/// Returns `Some(src_idx)` if all `ng` granules map 1:1 to a single source with at least
/// one `SIFT_CLNG_GRAN_COL_LINEAGE` granule and zero bloom overlap with `spec_att_bloom`.
pub fn validate_col_lineage_granules(
    grans: &[CSiftCompactLineageGran],
    gran_att_bloom: &[u64],
    nsources: u32,
    spec_att_bloom: u64,
) -> Option<u32> {
    let si = grans.first()?.src_idx;
    if spec_att_bloom == 0 || gran_att_bloom.len() != grans.len() || si >= nsources {
        return None;
    }
    let carried = (0u32..).zip(grans).zip(gran_att_bloom).all(|((g, gran), bloom)| {
        gran.flags & (SIFT_CLNG_GRAN_EXACT | SIFT_CLNG_GRAN_DV_EXCISED) == SIFT_CLNG_GRAN_EXACT
            && gran.src_idx == si
            && gran.src_granule == g
            && bloom & spec_att_bloom == 0
    });
    (carried && grans.iter().any(|g| g.flags & SIFT_CLNG_GRAN_COL_LINEAGE != 0)).then_some(si)
}

/// Codes of `inner` mapped through `outer`; `None` if a code of `inner` is outside `outer`.
pub fn compose_dict_remap<'a>(inner: &'a [u32], outer: &'a [u32]) -> Option<impl Iterator<Item = u32> + 'a> {
    let known = inner.iter().all(|&code| (code as usize) < outer.len());
    known.then(|| inner.iter().map(|&code| outer[code as usize]))
}

/// Binary searches a lexicographically sorted slice of dictionary byte strings.
pub fn dict_bsearch_bytes(entries: &[&[u8]], needle: &[u8]) -> Option<u32> {
    entries.binary_search_by(|e| e.cmp(&needle)).ok().map(|i| i as u32)
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct MergeDictItem<'a> {
    bytes: &'a [u8],
    part_idx: usize,
    code: usize,
    flat_idx: usize,
}

impl Ord for MergeDictItem<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.bytes
            .cmp(other.bytes)
            .then_with(|| self.part_idx.cmp(&other.part_idx))
            .then_with(|| self.code.cmp(&other.code))
    }
}

impl PartialOrd for MergeDictItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Result of [`kway_merge_dict_order`]: `(unique_(part_idx, code), flat_remap)`.
pub(crate) type MergedDictOrder = (Vec<(usize, usize)>, Vec<u32>);

/// K-way merges sorted dictionary slices, returning `(unique_(part_idx, code), flat_remap)`.
/// Returns `None` if an input dictionary is unsorted or unique count exceeds `max_dict`.
pub fn kway_merge_dict_order(sources: &[Vec<&[u8]>], max_dict: usize) -> Option<MergedDictOrder> {
    let total: usize = sources.iter().map(Vec::len).sum();
    if total == 0 {
        return Some((Vec::new(), Vec::new()));
    }
    let mut heap: BinaryHeap<Reverse<MergeDictItem<'_>>> = BinaryHeap::with_capacity(sources.len());
    let mut bases = Vec::with_capacity(sources.len());
    let mut base = 0usize;
    for (p, src) in sources.iter().enumerate() {
        bases.push(base);
        if let Some(&first) = src.first() {
            heap.push(Reverse(MergeDictItem { bytes: first, part_idx: p, code: 0, flat_idx: base }));
        }
        base += src.len();
    }
    let mut unique: Vec<(usize, usize)> = Vec::with_capacity(total.min(max_dict));
    let mut last_bytes: Option<&[u8]> = None;
    let mut remap = vec![0u32; total];
    while let Some(Reverse(item)) = heap.pop() {
        if let Some(prev) = last_bytes {
            match prev.cmp(item.bytes) {
                Ordering::Greater => return None,
                Ordering::Less => {
                    if unique.len() >= max_dict {
                        return None;
                    }
                    unique.push((item.part_idx, item.code));
                    last_bytes = Some(item.bytes);
                }
                Ordering::Equal => {}
            }
        } else {
            if unique.len() >= max_dict {
                return None;
            }
            unique.push((item.part_idx, item.code));
            last_bytes = Some(item.bytes);
        }
        remap[item.flat_idx] = (unique.len() - 1) as u32;
        let next_code = item.code + 1;
        if let Some(&next_bytes) = sources[item.part_idx].get(next_code) {
            heap.push(Reverse(MergeDictItem {
                bytes: next_bytes,
                part_idx: item.part_idx,
                code: next_code,
                flat_idx: bases[item.part_idx] + next_code,
            }));
        }
    }
    Some((unique, remap))
}

/// Returns true iff every granule in `[start, end)` is clean in `dirty_bits`
/// (`range_clean_in_plan` in `build_index.c`). Returns false if `dirty_bits` is `None`.
#[inline]
pub fn range_clean_in_plan(dirty_bits: Option<&[u64]>, start: u32, end: u32) -> bool {
    let Some(words) = dirty_bits else {
        return false;
    };
    for g in start..end {
        let wi = (g / 64) as usize;
        if words.get(wi).is_some_and(|&w| (w & (1u64 << (g % 64))) != 0) {
            return false;
        }
    }
    true
}

/// Computes the updated link flags for a carried slice (`emit_carried_slice` in `build_index.c`).
#[inline]
pub const fn compute_carried_slice_flags(record_flags: u32, kept_flags: u32, kept_src_dv_gen: u64) -> u32 {
    let carry_unsettled = (record_flags & SIFT_DERIVED_UNSETTLED_DV) != 0
        && (kept_src_dv_gen == 0 || (kept_flags & SIFT_DERIVED_UNSETTLED_DV) != 0);
    (kept_flags & !SIFT_DERIVED_UNSETTLED_DV)
        | if carry_unsettled { SIFT_DERIVED_UNSETTLED_DV } else { 0 }
        | SIFT_DERIVED_BATCH_DV
}

/// Decision summary for `write_cube` in `build_index.c`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WriteCubePlan {
    pub batch_dv: bool,
    pub out_ngranules: u32,
    pub extra_flags: u32,
    pub base_dict_ref: bool,
    pub need_dict_sec: bool,
    pub need_dv_sec: bool,
}

#[derive(Debug)]
pub struct ComputeWriteCubePlanArgs {
    pub granularity: u8,
    pub link_mode: u8,
    pub sec_tag: u16,
    pub has_sec_data: bool,
    pub partials_tag: u16,
    pub has_partials_data: bool,
    pub has_dict_leaves: bool,
    pub has_local_dicts: bool,
    pub has_remap: bool,
    pub has_dv: bool,
    pub has_lookup: bool,
    pub record_granule: u32,
    pub record_flags: u32,
    pub ng: u32,
    pub desc_ngranules: u32,
}
/// Computes the section & flag plan for `write_cube` (`src/col/f2/preagg/build_index.c`).
pub const fn compute_write_cube_plan(
    ComputeWriteCubePlanArgs {
        granularity,
        link_mode,
        sec_tag,
        has_sec_data,
        partials_tag,
        has_partials_data,
        has_dict_leaves,
        has_local_dicts,
        has_remap,
        has_dv,
        has_lookup,
        record_granule,
        record_flags,
        ng,
        desc_ngranules,
    }: ComputeWriteCubePlanArgs,
) -> WriteCubePlan {
    let by_granule = granularity == SIFT_PREAGG_GRANULE;
    let granule_links = link_mode == SIFT_DERIVED_GRANULE_LINKS;
    let has_partials = !by_granule && sec_tag == SEC_PREAGG && partials_tag == SEC_PREAGG_ROLLUP && has_partials_data;
    let batch_dv = by_granule
        || sec_tag == SEC_DERIVED_LIST
        || (granule_links && (has_partials || record_granule > 0 || ng < desc_ngranules || ng == 1));
    let out_ngranules = if !by_granule && sec_tag == SEC_PREAGG && !granule_links { 1 } else { ng };
    if !has_sec_data {
        return WriteCubePlan {
            batch_dv,
            out_ngranules,
            extra_flags: 0,
            base_dict_ref: false,
            need_dict_sec: false,
            need_dv_sec: false,
        };
    }
    let mut extra_flags = 0u32;
    if batch_dv {
        extra_flags |= SIFT_DERIVED_BATCH_DV;
    }
    if has_partials_data && !by_granule && (partials_tag == SEC_PREAGG_ROLLUP || partials_tag == SEC_LOOKUP_DEPS) {
        extra_flags |= SIFT_DERIVED_PART_PARTIALS;
    }
    let base_dict_ref =
        has_dict_leaves && !has_local_dicts && !has_remap && (sec_tag == SEC_DERIVED_LIST || by_granule);
    if base_dict_ref {
        extra_flags |= SIFT_DERIVED_BASE_DICT_REF;
    }
    let need_dict_sec = has_dict_leaves && !base_dict_ref;
    let eff_flags = record_flags | extra_flags;
    let need_dv_sec = has_dv
        && (batch_dv
            || (record_granule == 0
                && (eff_flags & SIFT_DERIVED_HAS_WHERE_EXC) == 0
                && (has_lookup || (eff_flags & SIFT_DERIVED_BASE_DICT_REF) == 0)));
    WriteCubePlan { batch_dv, out_ngranules, extra_flags, base_dict_ref, need_dict_sec, need_dv_sec }
}

/// Plan computed for `sift_preagg_write_ranges` (`build_write_ranges.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct WriteRangesPlan {
    pub whole_ngranules: u32,
    pub whole_flags: u32,
    pub complete: bool,
    pub part_partials: bool,
    pub should_merge: bool,
}

/// Computes the aggregate merge/write decision for `sift_preagg_write_ranges`.
pub fn plan_write_ranges(
    granularity: u8,
    link_mode: u8,
    part_ngranules: u32,
    ranges: &[PreaggRange],
) -> WriteRangesPlan {
    let by_granule = granularity == SIFT_PREAGG_GRANULE;
    let gran_links = link_mode == SIFT_DERIVED_GRANULE_LINKS;
    let mut whole_flags = 0u32;
    let mut complete = true;
    for r in ranges {
        whole_flags |= r.flags;
        complete &= r.len != 0;
    }
    let part_partials = !by_granule && (whole_flags & SIFT_DERIVED_PART_PARTIALS) != 0;
    let should_merge = complete && (by_granule || (whole_flags & SIFT_DERIVED_HAS_WHERE_EXC) == 0);
    WriteRangesPlan {
        whole_ngranules: if by_granule || gran_links { part_ngranules } else { 1 },
        whole_flags,
        complete,
        part_partials,
        should_merge,
    }
}

/// Moves the rows that `selected` keeps to the front and returns their count; no selection keeps all rows.
pub fn retain_selected_rows(rows: &mut [u16], selected: Option<&[bool]>) -> usize {
    let mut n = 0;
    for i in 0..rows.len() {
        if selected.is_none_or(|s| s.get(usize::from(rows[i])).copied().unwrap_or(false)) {
            rows[n] = rows[i];
            n += 1;
        }
    }
    n
}

/// Minimum distinct physical payloads in a single base part before small-payload
/// fragmentation repack triggers.
pub const SMALL_PAYLOAD_REPACK_MIN_COUNT: usize = 8;

/// Average physical payload byte threshold below which a base part with at least
/// `SMALL_PAYLOAD_REPACK_MIN_COUNT` payloads is considered fragmented (page overhead
/// exceeds or rivals data).
pub const SMALL_PAYLOAD_REPACK_AVG_BYTES: u64 = 32 * 1024;

/// Maximum estimated byte size of a single carried run eligible for coalescing
/// during `relink_granules`. Runs at or above this size stay zero-copy carries.
pub const COALESCE_RUN_MAX_BYTES: u64 = 32 * 1024;

/// Minimum number of adjacent small carried runs required to form a coalesced write.
pub const COALESCE_MIN_GROUP_RUNS: usize = 2;

/// Cap on the number of source runs merged into a single coalesced derived part so
/// descriptor/memory usage stays bounded.
pub const COALESCE_MAX_GROUP_RUNS: usize = 256;

/// Summary of one planned granule run for carried-run coalescing in `relink_granules`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CarriedRunCandidate {
    pub eligible: bool,
    pub base_dict_ref: bool,
    pub span: u32,
    pub est_bytes: u64,
}

/// Contiguous slice `runs[start..end]` of small carried runs to coalesce into one
/// combined multi-granule derived part.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CoalesceGroup {
    pub start: usize,
    pub end: usize,
    pub total_span: u32,
    pub est_bytes: u64,
    pub base_dict_ref: bool,
}

/// Estimates the proportional payload bytes of a run covering `span` granules of a
/// physical derived part with `part_ngranules` granules and `part_nbytes` bytes.
#[inline]
pub const fn carried_run_est_bytes(part_nbytes: u64, part_ngranules: u32, span: u32) -> u64 {
    if part_ngranules == 0 || span >= part_ngranules {
        return part_nbytes;
    }
    part_nbytes.saturating_mul(span as u64) / (part_ngranules as u64)
}

/// Returns true iff a base part's distinct physical derived payloads exhibit
/// small-payload fragmentation (many tiny physical parts wasting page metadata).
#[inline]
pub const fn is_small_payload_fragmented(payload_count: usize, total_bytes: u64) -> bool {
    payload_count >= SMALL_PAYLOAD_REPACK_MIN_COUNT
        && total_bytes < (payload_count as u64).saturating_mul(SMALL_PAYLOAD_REPACK_AVG_BYTES)
}

/// One record of a source part: which payload it links, and how much of that payload it uses.
#[derive(Copy, Clone, Debug, Default)]
pub struct LinkedPayload {
    pub derived_gen: u64,
    pub granules: u64,
    pub live_granules: u64,
    pub bytes: u64,
}

/// The payloads of a source part, each once with all granules that its records use, and the number of the records.
/// Returns `None` if there are more payloads than a part may have.
fn linked_payloads(records: impl IntoIterator<Item = LinkedPayload>) -> Option<(Vec<LinkedPayload>, u64)> {
    let (mut payloads, mut count) = (Vec::<LinkedPayload>::new(), 0);
    for record in records.into_iter().filter(|r| r.derived_gen != 0 && r.granules != 0) {
        count += 1;
        match payloads.iter().rposition(|known| known.derived_gen == record.derived_gen) {
            Some(known) => payloads[known].live_granules += record.live_granules,
            None if payloads.len() == SIFT_DERIVED_MAX_PAYLOAD_LEVELS => return None,
            None => payloads.push(record),
        }
    }
    Some((payloads, count))
}

fn has_tiny_payloads(payloads: &[LinkedPayload]) -> bool {
    let tiny = payloads.iter().filter(|p| p.granules == 1);
    let (count, bytes) = tiny.fold((0, 0u64), |(n, bytes), p| (n + 1, bytes.saturating_add(p.bytes)));
    is_small_payload_fragmented(count, bytes)
}

/// Whether the payloads of one source part should be written again as fewer ones: there are too many, too small, or
/// too much of one is dead.
pub fn payloads_need_repack(records: impl IntoIterator<Item = LinkedPayload>) -> bool {
    let Some((payloads, _)) = linked_payloads(records) else {
        return true;
    };
    let dead = |p: &LinkedPayload| p.granules.saturating_sub(p.live_granules);
    payloads.iter().any(|p| dead(p) > 0 && dead(p) * 100 >= p.granules * SIFT_PREAGG_DEAD_PCT)
        || has_tiny_payloads(&payloads)
}

/// Which payloads of a source part a refresh writes again instead of linking them once more.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Repack {
    All,
    /// The payloads of these generations.
    Some(Vec<u64>),
}

impl Repack {
    pub fn contains(&self, derived_gen: u64) -> bool {
        match self {
            Self::All => true,
            Self::Some(payloads) => payloads.contains(&derived_gen),
        }
    }
}

/// The payloads of a source part that are written again once some of its granules changed, or `None` if the dead
/// granules do not pay for it.
pub fn payloads_to_repack(records: impl IntoIterator<Item = LinkedPayload>) -> Option<Repack> {
    let Some((payloads, records)) = linked_payloads(records) else {
        return Some(Repack::All);
    };
    let live: u64 = payloads.iter().map(|p| p.live_granules.min(p.granules)).sum();
    let dead = payloads.iter().map(|p| p.granules).sum::<u64>() - live;
    if live == 0 {
        return None;
    }
    if has_tiny_payloads(&payloads) {
        return Some(Repack::All);
    }
    if dead * 100 < live * SIFT_PREAGG_DEAD_PCT {
        return None;
    }
    if records > payloads.len() as u64 || records > REPACK_MAX_RECORDS || records * 2 >= live {
        return Some(Repack::All);
    }
    Some(Repack::Some(payloads.iter().filter(|p| p.live_granules < p.granules).map(|p| p.derived_gen).collect()))
}

/// Plans contiguous groups of small carried runs to coalesce during `relink_granules`
/// while leaving already-large multi-granule runs as zero-copy carries.
pub fn plan_carried_run_coalesce(
    runs: &[CarriedRunCandidate],
    target_bytes: u64,
    min_group_runs: usize,
    max_run_bytes: u64,
) -> Vec<CoalesceGroup> {
    let min_runs = min_group_runs.max(2);
    let max_span = u32::from(u16::MAX);
    let mut groups = Vec::new();
    let mut i = 0usize;
    while i != runs.len() {
        let r0 = runs[i];
        if !r0.eligible || r0.span == 0 || r0.span > max_span || r0.est_bytes >= max_run_bytes {
            i += 1;
            continue;
        }
        let start = i;
        let base_dict_ref = r0.base_dict_ref;
        let mut total_span = r0.span;
        let mut est_bytes = r0.est_bytes;
        let mut end = i + 1;
        let end_lim = runs.len().min(start + COALESCE_MAX_GROUP_RUNS);
        for &nxt in &runs[end..end_lim] {
            if !nxt.eligible || nxt.span == 0 || nxt.est_bytes >= max_run_bytes || nxt.base_dict_ref != base_dict_ref {
                break;
            }
            let next_span = total_span.saturating_add(nxt.span);
            let next_bytes = est_bytes.saturating_add(nxt.est_bytes);
            if next_span > max_span || (target_bytes > 0 && next_bytes > target_bytes) {
                break;
            }
            total_span = next_span;
            est_bytes = next_bytes;
            end += 1;
        }
        if end - start >= min_runs {
            groups.push(CoalesceGroup { start, end, total_span, est_bytes, base_dict_ref });
            i = end;
        } else {
            i = start + 1;
        }
    }
    groups
}

/// Default high-water mark (4 MiB) for deferred granule staging when budget cap is unset.
pub const STAGE_HIGH_WATER_DEFAULT: u64 = 4 * 1024 * 1024;
/// Minimum high-water mark (2 MiB) for deferred granule staging.
pub const STAGE_HIGH_WATER_MIN: u64 = 2 * 1024 * 1024;
/// Maximum high-water mark (8 MiB) for deferred granule staging.
pub const STAGE_HIGH_WATER_MAX: u64 = 8 * 1024 * 1024;

/// Selects the transient in-memory staging compression codec, preferring LZ4 over Zstd.
#[inline]
pub const fn choose_stage_alg(lz4_avail: bool, zstd_avail: bool) -> u8 {
    if lz4_avail {
        sift_abi::format::SIFT_CC_ALG_LZ4
    } else if zstd_avail {
        sift_abi::format::SIFT_CC_ALG_ZSTD
    } else {
        sift_abi::format::SIFT_CC_ALG_NONE
    }
}

/// Computes the unsealed-cell high-water mark for deferred granule staging.
#[inline]
pub const fn stage_high_water_bytes(budget_cap: u64) -> u64 {
    if budget_cap == 0 {
        return STAGE_HIGH_WATER_DEFAULT;
    }
    let eighth = budget_cap / 8;
    if eighth < STAGE_HIGH_WATER_MIN {
        STAGE_HIGH_WATER_MIN
    } else if eighth > STAGE_HIGH_WATER_MAX {
        STAGE_HIGH_WATER_MAX
    } else {
        eighth
    }
}

/// Returns true iff deferred staging should compress and seal unsealed granules `[sealed, ng)`.
#[inline]
pub const fn should_seal_unsealed(stage_alg: u8, ng: u32, sealed: u32, unsealed_bytes: u64, budget_cap: u64) -> bool {
    stage_alg != sift_abi::format::SIFT_CC_ALG_NONE
        && ng > sealed
        && unsealed_bytes > stage_high_water_bytes(budget_cap)
}

/// Returns true iff `relink_granules` may coalesce small carried runs for this spec/build.
/// Keeps `ncond_streams > 0` gated and allows `has_lookup` when `lookup_view` is available.
#[inline]
pub const fn carried_run_coalesce_allowed(ncond_streams: usize, has_lookup: bool, has_lookup_view: bool) -> bool {
    ncond_streams == 0 && (!has_lookup || has_lookup_view)
}
