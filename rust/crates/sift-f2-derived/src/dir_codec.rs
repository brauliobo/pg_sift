//! Safe Format 2.3/2.5 derived directory validation, root/branch encoding,
//! cursor search, dirty-range bisection, and refresh budget/claim scheduling
//! (`src/col/f2/derived/{ledger_dir,ledger_dir_v3,ledger_dir_v4_write,dirty_plan,schedule,idle_tail}.c`).

use sift_f2_wire::caps::{
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PAYLOAD_SLICE, SiftDerivedLinkMode, SiftDerivedState,
};
use sift_f2_wire::epoch_wire::{
    DERIVED_ROOT_V3_DIAG_VERSION, DERIVED_ROOT_V3_HAS_CORR_ACK, DERIVED_ROOT_V3_HAS_DIAG,
    DERIVED_ROOT_V3_HAS_DV, DERIVED_ROOT_V3_HAS_LOOKUP_CERT, DERIVED_ROOT_V3_HAS_RESUME,
    DERIVED_ROOT_V3_HAS_VALIDATED, DERIVED_ROOT_V3_KNOWN_FLAGS, DerivedBranchEntry, SiftConnStamp,
    SiftDerivedResumeCursor, SiftDerivedWatermark, V4_LEAF_LZ4_CAP,
};
use sift_host::SiftError;

use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER};

pub(crate) const LEAF_CAP_V3: usize = 21;
pub(crate) const V3_ROOT_LEAF_CAP: usize = 20;
pub(crate) const MAX_EPOCH_COUNT: u32 = (0x3fff_ffffusize / 32) as u32;

#[derive(Debug)]
pub struct ComputeStepCapArgs {
    pub budget: u64,
    pub building: bool,
    pub has_build: bool,
    pub budgeted: bool,
    pub vac_cap: u64,
    pub step_active: bool,
    pub step_budget: u64,
    pub step_spent: u64,
}
/// Pure-Rust step-cap calculation (`sift_derived_step_cap`).
#[inline]
pub const fn compute_step_cap(
    ComputeStepCapArgs {
        budget,
        building,
        has_build,
        budgeted,
        vac_cap,
        step_active,
        step_budget,
        step_spent,
    }: ComputeStepCapArgs,
) -> u64 {
    if !budgeted {
        return 0;
    }
    let mut cap = if building && !has_build {
        budget
    } else if vac_cap < budget {
        vac_cap
    } else {
        budget
    };
    if step_active {
        let rem = if step_spent < step_budget {
            step_budget - step_spent
        } else {
            1
        };
        if rem < cap {
            cap = rem;
        }
    }
    cap
}

/// Pure-Rust budget exhaustion check (`sift_derived_budget_hit`).
#[inline]
pub const fn is_budget_hit(
    scan_cap: u64,
    scanned_bytes: u64,
    step_active: bool,
    step_spent: bool,
) -> bool {
    if scan_cap > 0 && scan_cap < u64::MAX && scanned_bytes >= scan_cap {
        return true;
    }
    step_active && step_spent
}

/// Pure-Rust V4 directory selection (`sift_derived_dir_wants_v4`).
#[inline]
pub const fn wants_v4_dir(
    f25_ok: bool,
    prev_v4: bool,
    nrecords: i32,
    validated_count: u32,
) -> bool {
    if !f25_ok {
        return false;
    }
    prev_v4 || nrecords > 254 || validated_count > 254
}

/// Returns true iff any bit in `[start, start + span)` is set in `bits`.
/// If `bits` is `None`, every granule in the range is considered dirty.
#[inline]
pub fn range_has_dirty(bits: Option<&[u64]>, start: u32, span: u32) -> bool {
    let Some(words) = bits else {
        return span > 0;
    };
    for g in start..start.saturating_add(span) {
        let word = (g >> 6) as usize;
        if let Some(&w) = words.get(word)
            && ((w >> (g & 63)) & 1) != 0
        {
            return true;
        }
    }
    false
}

/// Counts granules in `[start, start + span)` whose dirty bit is set.
/// If `bits` is `None`, all `span` granules are counted dirty.
#[inline]
pub fn range_count_dirty(bits: Option<&[u64]>, start: u32, span: u32) -> u32 {
    let Some(words) = bits else {
        return span;
    };
    let mut count = 0u32;
    for g in start..start.saturating_add(span) {
        let word = (g >> 6) as usize;
        if let Some(&w) = words.get(word)
            && ((w >> (g & 63)) & 1) != 0
        {
            count += 1;
        }
    }
    count
}

/// Computes the balanced split midpoint of `[first, end)` given `dirty_count`
/// dirty granules in `bits`.
pub fn dirty_range_bisect_mid(bits: Option<&[u64]>, first: u32, end: u32, dirty_count: u32) -> u32 {
    let mut mid = first + (end - first) / 2;
    if let Some(words) = bits {
        let half = dirty_count / 2;
        let mut seen = 0u32;
        for g in first..end {
            let word = (g >> 6) as usize;
            if words.get(word).is_some_and(|&w| ((w >> (g & 63)) & 1) != 0) {
                seen += 1;
                if seen == half {
                    mid = g + 1;
                    break;
                }
            }
        }
    }
    mid
}

/// Computes multi-level tree counts and offsets (`sift_derived_tree_shape_levels`).
pub fn compute_tree_shape_levels(
    fan: i32,
    max_levels: usize,
    leaves: i32,
) -> Result<(Vec<i32>, Vec<i32>, i32, i32), SiftError> {
    if fan <= 0 || leaves <= 0 || max_levels == 0 {
        return Err(SiftError::invalid(format!(
            "invalid tree shape parameters: fan={fan} leaves={leaves}"
        )));
    }
    let mut count = vec![0i32; max_levels];
    let mut offset = vec![0i32; max_levels];
    let mut levels = 1i32;
    let mut npages = 0i32;
    count[0] = leaves;
    for k in 0..max_levels {
        offset[k] = npages;
        npages = npages
            .checked_add(count[k])
            .ok_or_else(|| SiftError::corrupt_index("derived directory page count overflow"))?;
        if count[k] == 1 {
            break;
        }
        if k + 1 >= max_levels {
            return Err(SiftError::corrupt_index(
                "derived directory levels exceed limit",
            ));
        }
        count[k + 1] = (count[k] + fan - 1) / fan;
        levels += 1;
    }
    Ok((count, offset, levels, npages))
}

/// Parsed fields extracted from a V3 or V4 derived directory root page.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedRootFields {
    pub has_diag: bool,
    pub total_slack_bytes: u64,
    pub diag_flags: u16,
    pub diag_dirty_granules: u32,
    pub has_dv: bool,
    pub next_slice_id: u32,
    pub corr_ack_seq: u64,
    pub lookup_certified: bool,
    pub certified_lookup: [SiftConnStamp; 2],
    pub resume: SiftDerivedResumeCursor,
    pub validated: SiftDerivedWatermark,
}

/// Raw V3 root input mirroring `DerivedRootV3`.
pub use sift_f2_wire::epoch_wire::derived_root::DerivedRootV3 as RawRootV3;

/// Validates and decodes V3 root extension fields (`sift_derived_v3_apply_root_fields`).
pub fn validate_v3_root_fields(
    root: &RawRootV3,
    derived_state: u8,
    synced_manifest_version: u64,
    nrecords: i32,
) -> Result<DecodedRootFields, &'static str> {
    let mut out = DecodedRootFields::default();
    if (root.flags & DERIVED_ROOT_V3_HAS_DIAG) != 0 {
        if (root.diag_version & 0xffff) != DERIVED_ROOT_V3_DIAG_VERSION {
            return Err("derived diagnostic summary");
        }
        out.has_diag = true;
        out.total_slack_bytes = root.total_slack_bytes;
        out.diag_flags = (root.diag_version >> 16) as u16;
        out.diag_dirty_granules = root.diag_dirty_granules;
    }
    out.has_dv = (root.flags & DERIVED_ROOT_V3_HAS_DV) != 0;
    out.next_slice_id = root.next_slice_id;
    out.corr_ack_seq = if (root.flags & DERIVED_ROOT_V3_HAS_CORR_ACK) != 0 {
        root.corr_ack_seq
    } else {
        0
    };
    out.lookup_certified = (root.flags & DERIVED_ROOT_V3_HAS_LOOKUP_CERT) != 0;
    if out.lookup_certified {
        out.certified_lookup = root.certified_lookup;
    }
    if (root.flags & DERIVED_ROOT_V3_HAS_RESUME) != 0 {
        out.resume = root.resume;
        if out.resume.src_gen == 0 {
            return Err("derived resume cursor");
        }
    }
    if (root.flags & DERIVED_ROOT_V3_HAS_VALIDATED) != 0 {
        let nr = nrecords.max(0) as u32;
        let legacy_mismatch = out.resume.src_gen == 0
            && root.validated.count > nr
            && derived_state == SiftDerivedState::Ready as u8
            && root.validated.version != 0
            && root.validated.version >= synced_manifest_version;
        out.validated = root.validated;
        if out.validated.count > MAX_EPOCH_COUNT
            || (out.resume.src_gen == 0 && out.validated.count > nr && !legacy_mismatch)
            || (out.validated.count == 0 && out.validated.head != INVALID_BLOCK_NUMBER)
        {
            return Err("derived validation watermark");
        }
    }
    Ok(out)
}

/// Validates V3 root page header invariants (`sift_derived_v3_decode_root`).
pub fn validate_v3_root_header(
    link_mode: u8,
    derived_state: u8,
    leaves: u32,
    nrecords: i32,
    v3_flags: u32,
) -> Result<(), &'static str> {
    let cap = V3_ROOT_LEAF_CAP as i32;
    let max_leaves = (2 * ((nrecords + cap - 1) / cap).max(1)) as u32;
    if leaves == 0
        || leaves > max_leaves
        || u64::from(leaves) * (LEAF_CAP_V3 as u64) < (nrecords.max(0) as u64)
        || link_mode < SiftDerivedLinkMode::Part1To1 as u8
        || link_mode > SiftDerivedLinkMode::GranuleLinks as u8
        || derived_state < SiftDerivedState::Building as u8
        || derived_state > SiftDerivedState::Stale as u8
    {
        return Err("Format 2.3 derived directory root");
    }
    if (v3_flags & !DERIVED_ROOT_V3_KNOWN_FLAGS) != 0 {
        return Err("Format 2.3 derived root extension");
    }
    Ok(())
}

/// Validates V4 root page header and EpochTree invariants (`sift_derived_v4_decode_root`).
pub fn validate_v4_root(
    link_mode: u8,
    derived_state: u8,
    leaves: u32,
    nrecords: i32,
    v3_flags: u32,
    v4_flags: u16,
    epoch_levels: u16,
    epoch_pages: u32,
    validated: &SiftDerivedWatermark,
) -> Result<(), &'static str> {
    let max_leaves = (nrecords + 1).max(2) as u32;
    if leaves == 0
        || leaves > max_leaves
        || (nrecords == 0 && leaves != 1)
        || u64::from(leaves) * (V4_LEAF_LZ4_CAP as u64) < (nrecords.max(0) as u64)
        || link_mode < SiftDerivedLinkMode::Part1To1 as u8
        || link_mode > SiftDerivedLinkMode::GranuleLinks as u8
        || derived_state < SiftDerivedState::Building as u8
        || derived_state > SiftDerivedState::Stale as u8
    {
        return Err("Format 2.5 derived directory root");
    }
    if (v3_flags & !DERIVED_ROOT_V3_KNOWN_FLAGS) != 0 || v4_flags != 0 {
        return Err("Format 2.5 derived root extension");
    }
    if validated.count > 0 && validated.head != INVALID_BLOCK_NUMBER {
        if epoch_levels == 0 || epoch_levels > 3 || epoch_pages == 0 {
            return Err("Format 2.5 EpochTree header");
        }
    } else if epoch_levels != 0 || epoch_pages != 0 {
        return Err("Format 2.5 EpochTree metadata");
    }
    Ok(())
}

#[derive(Debug)]
pub struct EncodeV3RootArgs<'a0, 'a1, 'a2> {
    pub validated: &'a0 SiftDerivedWatermark,
    pub resume: &'a1 SiftDerivedResumeCursor,
    pub lookup_certified: bool,
    pub certified_lookup: &'a2 [SiftConnStamp; 2],
    pub has_dv: bool,
    pub next_slice_id: u32,
    pub corr_ack_seq: u64,
    pub has_diag: bool,
    pub total_slack_bytes: u64,
    pub diag_flags: u16,
    pub diag_dirty_granules: u32,
    pub ext_write_allowed: bool,
}
/// Encodes V3 root extension fields (`sift_derived_v3_encode_root`).
pub fn encode_v3_root(
    EncodeV3RootArgs {
        validated,
        resume,
        lookup_certified,
        certified_lookup,
        has_dv,
        next_slice_id,
        corr_ack_seq,
        has_diag,
        total_slack_bytes,
        diag_flags,
        diag_dirty_granules,
        ext_write_allowed,
    }: EncodeV3RootArgs<'_, '_, '_>,
) -> RawRootV3 {
    let mut out = RawRootV3::default();
    if validated.version != 0 || validated.count != 0 {
        out.validated = *validated;
        out.flags |= DERIVED_ROOT_V3_HAS_VALIDATED;
    }
    if resume.src_gen != 0 {
        out.resume = *resume;
        out.flags |= DERIVED_ROOT_V3_HAS_RESUME;
    }
    if lookup_certified {
        out.certified_lookup = *certified_lookup;
        out.flags |= DERIVED_ROOT_V3_HAS_LOOKUP_CERT;
    }
    if has_dv {
        out.flags |= DERIVED_ROOT_V3_HAS_DV;
    }
    out.next_slice_id = next_slice_id;
    if corr_ack_seq != 0 {
        out.corr_ack_seq = corr_ack_seq;
        out.flags |= DERIVED_ROOT_V3_HAS_CORR_ACK;
    }
    if has_diag && ext_write_allowed {
        out.total_slack_bytes = total_slack_bytes;
        out.diag_version = DERIVED_ROOT_V3_DIAG_VERSION | (u32::from(diag_flags) << 16);
        out.diag_dirty_granules = diag_dirty_granules;
        out.flags |= DERIVED_ROOT_V3_HAS_DIAG;
    }
    out
}

/// Validates a V3/V4 directory branch page's separator entries (`sift_derived_v3_check_branch`).
pub fn check_v3_branch(
    entries: &[DerivedBranchEntry],
    is_root: bool,
    total_records: i32,
) -> Result<(), &'static str> {
    let mut sum = 0u64;
    for (i, e) in entries.iter().enumerate() {
        if e.child_blk == INVALID_BLOCK_NUMBER || e.subtree_records == 0 {
            return Err("invalid Format 2.3 branch entry");
        }
        if i > 0 {
            let prev = &entries[i - 1];
            if prev.max_src_gen > e.max_src_gen
                || (prev.max_src_gen == e.max_src_gen && prev.max_subkey >= e.max_subkey)
            {
                return Err("unordered Format 2.3 branch separators");
            }
        }
        sum = sum.saturating_add(u64::from(e.subtree_records));
    }
    if is_root && sum != (total_records.max(0) as u64) {
        return Err("Format 2.3 branch count mismatch");
    }
    Ok(())
}

/// Summarizes a non-empty slice of child branch entries (`sift_derived_v3_branch_summary`).
pub fn summarize_v3_branch(children: &[DerivedBranchEntry], blk: u32) -> DerivedBranchEntry {
    let mut total = 0u64;
    for c in children {
        total = total.saturating_add(u64::from(c.subtree_records));
    }
    let last = children.last().copied().unwrap_or_default();
    DerivedBranchEntry {
        max_src_gen: last.max_src_gen,
        max_subkey: last.max_subkey,
        child_blk: blk,
        subtree_records: total as u32,
    }
}

#[derive(Debug)]
pub struct V3BranchReusableArgs<'a0, 'a1> {
    pub shape_levels: i32,
    pub shape_fan: i32,
    pub shape_offset_prev: i32,
    pub old_v3: bool,
    pub old_levels: i32,
    pub old_fan: i32,
    pub old_count_level: i32,
    pub old_count_prev: i32,
    pub old_offset_prev: i32,
    pub pages: &'a0 [u32],
    pub old_blocks: &'a1 [u32],
    pub level: i32,
    pub at: i32,
    pub n: i32,
}
/// Checks if a V3/V4 branch page can be reused unchanged across CoW directory writes
/// (`sift_derived_v3_branch_reusable`).
pub fn v3_branch_reusable(
    V3BranchReusableArgs {
        shape_levels,
        shape_fan,
        shape_offset_prev,
        old_v3,
        old_levels,
        old_fan,
        old_count_level,
        old_count_prev,
        old_offset_prev,
        pages,
        old_blocks,
        level,
        at,
        n,
    }: V3BranchReusableArgs<'_, '_>,
) -> bool {
    if !old_v3
        || level <= 0
        || level + 1 >= shape_levels.min(old_levels)
        || at < 0
        || at >= old_count_level
        || old_fan != shape_fan
        || n < 0
    {
        return false;
    }
    let old_n = old_fan.min(old_count_prev - at * old_fan);
    if n != old_n {
        return false;
    }
    let cur_start = (shape_offset_prev + at * shape_fan) as usize;
    let old_start = (old_offset_prev + at * old_fan) as usize;
    let nu = n as usize;
    match (
        pages.get(cur_start..cur_start + nu),
        old_blocks.get(old_start..old_start + nu),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Binary searches a V3/V4 branch separator array for `(gen, granule)`.
/// Returns `Some(index)` of the first entry with `(max_src_gen, max_subkey) >= (gen, granule)`.
pub fn v3_branch_bsearch(
    entries: &[DerivedBranchEntry],
    src_gen: u64,
    granule: u32,
) -> Option<usize> {
    let subkey = u64::from(granule);
    let idx = entries.partition_point(|e| {
        e.max_src_gen < src_gen || (e.max_src_gen == src_gen && e.max_subkey < subkey)
    });
    (idx < entries.len()).then_some(idx)
}

/// Validates a single derived directory record against its predecessor (`check_record` in `ledger_dir.c`).
pub fn check_dir_record(
    link_mode: u8,
    rec: &DerivedRecord,
    prev: Option<&DerivedRecord>,
    packed: bool,
    slices: bool,
    continuation: bool,
) -> bool {
    let cmp_prev_ge = prev.is_some_and(|p| cmp_records_for_mode(link_mode, p, rec) >= 0);
    if link_mode != SiftDerivedLinkMode::GranuleLinks as u8 {
        let slice = rec.is_slice();
        if slice
            || rec.payload_slice != 0
            || rec.link.src_gen == 0
            || rec.link.derived_gen != rec.part.part_gen
        {
            return false;
        }
        if let Some(p) = prev {
            if cmp_prev_ge {
                return false;
            }
            if p.link.src_gen == rec.link.src_gen
                && (p.link.derived_gen == 0 || link_mode == SiftDerivedLinkMode::Part1To1 as u8)
            {
                return false;
            }
        }
        return true;
    }

    let expected_granule = match prev {
        Some(p) if p.link.src_gen == rec.link.src_gen => {
            u64::from(p.granule) + u64::from(p.granule_span())
        }
        _ => 0,
    };
    let span = rec.granule_span();
    let single = (rec.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0;
    let slice = (rec.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0;
    let slot_off = rec.slice_offset();
    !(rec.link.src_gen == 0
        || rec.link.derived_gen != rec.part.part_gen
        || (!single && !packed)
        || (single && rec.link.derived_gen != 0 && rec.part.ngranules != 1)
        || (!slice && rec.payload_slice != 0)
        || (slice
            && (!slices
                || single
                || rec.link.derived_gen == 0
                || rec.granule < slot_off
                || u64::from(slot_off) + u64::from(span) > u64::from(rec.part.ngranules)))
        || span == 0
        || (!continuation && u64::from(rec.granule) != expected_granule)
        || u64::from(rec.granule) + u64::from(span) > u64::from(u32::MAX)
        || cmp_prev_ge)
}

/// Compares two records under `link_mode` (`sift_derived_record_cmp`).
pub(crate) fn cmp_records_for_mode(link_mode: u8, a: &DerivedRecord, b: &DerivedRecord) -> i32 {
    if a.link.src_gen != b.link.src_gen {
        return if a.link.src_gen < b.link.src_gen {
            -1
        } else {
            1
        };
    }
    if link_mode == SiftDerivedLinkMode::GranuleLinks as u8 {
        if a.granule != b.granule {
            return if a.granule < b.granule { -1 } else { 1 };
        }
    } else if link_mode == SiftDerivedLinkMode::MultiGen as u8
        && a.link.derived_gen != b.link.derived_gen
    {
        return if a.link.derived_gen < b.link.derived_gen {
            -1
        } else {
            1
        };
    }
    0
}

/// Compares a target `(gen, granule)` against a cached leaf fence (`fence_compare`).
#[inline]
pub const fn fence_compare(
    first_gen: u64,
    first_gran: u32,
    last_gen: u64,
    last_end: u64,
    src_gen: u64,
    granule: u32,
) -> i32 {
    if src_gen < first_gen || (src_gen == first_gen && granule < first_gran) {
        return -1;
    }
    if src_gen > last_gen || (src_gen == last_gen && (granule as u64) >= last_end) {
        return 1;
    }
    0
}

/// Selects the index of the least-loaded worker (`least_loaded` in `schedule.c`).
#[inline]
pub fn least_loaded_worker(loads: &[u64]) -> usize {
    let mut at = 0usize;
    for i in 1..loads.len() {
        if loads[i] < loads[at] {
            at = i;
        }
    }
    at
}

/// Computes the worker load cap for claim scheduling (`dispatch` in `schedule.c`).
#[inline]
pub const fn claim_worker_cap(total_granules: u64, participants: usize) -> u64 {
    if participants <= 1 {
        return total_granules;
    }
    let n = participants as u64;
    let share = total_granules.div_ceil(n);
    let half_total = total_granules.div_ceil(2);
    let cap_share = share + share / 2;
    if half_total < cap_share {
        half_total
    } else {
        cap_share
    }
}

/// Planned claim assignment emitted by [`plan_split_claims`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SplitClaim {
    pub owner: usize,
    pub first: u32,
    pub end: u32,
}

/// Splits a single source part of `ng` granules across `loads` (`assign_split` in `schedule.c`).
/// Updates `loads` in place and returns the assigned `(owner, first, end)` claims.
pub fn plan_split_claims(
    ng: u32,
    loads: &mut [u64],
    cap: u64,
    split_remaining: u64,
) -> Vec<SplitClaim> {
    if loads.is_empty() || ng == 0 {
        return Vec::new();
    }
    let owner = least_loaded_worker(loads);
    if loads[owner].saturating_add(u64::from(ng)) <= cap {
        loads[owner] = loads[owner].saturating_add(u64::from(ng));
        return vec![SplitClaim {
            owner,
            first: 0,
            end: ng,
        }];
    }
    let mut claims = Vec::new();
    let mut first = 0u32;
    let mut remaining = split_remaining;
    let np = loads.len();
    for i in 0..np {
        if first >= ng {
            break;
        }
        let span = crate::refresh::build_span_level(remaining, &loads[i..], 0);
        let take = u64::from(ng - first).min(span.end) as u32;
        if take > 0 {
            claims.push(SplitClaim {
                owner: i,
                first,
                end: first + take,
            });
            loads[i] = loads[i].saturating_add(u64::from(take));
            first += take;
        }
        remaining = remaining.saturating_sub(span.end);
    }
    claims
}

/// Extent descriptor `(start, nblocks)` for tail relocation helpers (`idle_tail.c`).
pub use sift_abi::ffi::CSiftExtent as TailExtent;

/// Slices `want` blocks sequentially from `to` starting at `(*to_at, *to_used)`
/// (`sift_derived_tail_take_extents` in `idle_tail.c`).
pub fn take_tail_extents(
    to: &[TailExtent],
    to_at: &mut usize,
    to_used: &mut u32,
    want: u64,
) -> Vec<TailExtent> {
    let mut out = Vec::new();
    let mut rem = want;
    while rem > 0 && *to_at < to.len() {
        let cur = to[*to_at];
        let avail = cur.nblocks.saturating_sub(*to_used);
        if avail == 0 {
            *to_at += 1;
            *to_used = 0;
            continue;
        }
        let take = rem.min(u64::from(avail)) as u32;
        out.push(TailExtent {
            start: cur.start + *to_used,
            nblocks: take,
        });
        rem -= u64::from(take);
        *to_used += take;
        if *to_used == cur.nblocks {
            *to_at += 1;
            *to_used = 0;
        }
    }
    out
}

/// Computes the highest exclusive block touched by a part (`sift_derived_part_hi_block`).
#[inline]
pub fn part_hi_block(header_blk: u32, stream_hi: u32, extlist_pages: &[u32]) -> u32 {
    let mut hi = (u64::from(header_blk) + 1).max(u64::from(stream_hi));
    for &p in extlist_pages {
        hi = hi.max(u64::from(p) + 1);
    }
    hi.min(u64::from(INVALID_BLOCK_NUMBER - 1)) as u32
}

#[derive(Debug)]
pub struct BatchTailMetaNeedArgs<'a0, 'a1, 'a2> {
    pub total_extents: &'a0 [u32],
    pub extents_off: &'a1 [u32],
    pub inline_meta_len: &'a2 [u32],
    pub dir_meta: u32,
    pub nto: u32,
    pub page_payload: u32,
    pub extent_size: u32,
    pub extlist_cap: u32,
}
/// Computes metadata page need for relocating a batch of tail parts (`batch_meta_need` in `idle_tail.c`).
pub fn batch_tail_meta_need(
    BatchTailMetaNeedArgs {
        total_extents,
        extents_off,
        inline_meta_len,
        dir_meta,
        nto,
        page_payload,
        extent_size,
        extlist_cap,
    }: BatchTailMetaNeedArgs<'_, '_, '_>,
) -> u32 {
    let mut want_meta = dir_meta;
    let n = total_extents
        .len()
        .min(extents_off.len())
        .min(inline_meta_len.len());
    for i in 0..n {
        let extents = 2u32.saturating_mul(total_extents[i]).saturating_add(nto);
        let used_hdr = extents_off[i].saturating_add(inline_meta_len[i]);
        let inline_extents = page_payload.saturating_sub(used_hdr) / extent_size.max(1);
        let extra = extents.saturating_sub(inline_extents);
        want_meta = want_meta.saturating_add(1 + extra.div_ceil(extlist_cap.max(1)));
    }
    want_meta
}

/// Computes the next shrunk cut block during idle-tail relocation window search (`idle_tail.c`).
#[inline]
pub fn next_tail_shrink_cut(cut: u32, span_cut: u32, hw: u32, min_blocks: u32) -> Option<u32> {
    if cut < span_cut && hw.saturating_sub(span_cut) >= min_blocks {
        return Some(span_cut);
    }
    let gap = hw.saturating_sub(cut);
    if gap <= min_blocks {
        return None;
    }
    Some(hw.saturating_sub((gap / 2).max(min_blocks)))
}

/// Computes the next refresh resume cursor and dirty diagnostic state (`refresh.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RefreshResumeOutcome {
    pub resume: SiftDerivedResumeCursor,
    pub diag_has_dirty: bool,
    pub diag_dirty_granules: u32,
}

#[derive(Debug)]
pub struct ComputeRefreshResumeArgs {
    pub more: bool,
    pub did_work: bool,
    pub plan_budget_deferred: bool,
    pub last_planned_gen: u64,
    pub target_gen: u64,
    pub prev_cursor: SiftDerivedResumeCursor,
    pub next_cursor: SiftDerivedResumeCursor,
    pub remaining_after: bool,
    pub candidate_granules: u64,
    pub granules_read: u64,
}
pub fn compute_refresh_resume(
    ComputeRefreshResumeArgs {
        more,
        did_work,
        plan_budget_deferred,
        last_planned_gen,
        target_gen,
        prev_cursor,
        mut next_cursor,
        remaining_after,
        candidate_granules,
        granules_read,
    }: ComputeRefreshResumeArgs,
) -> RefreshResumeOutcome {
    if !did_work && plan_budget_deferred && last_planned_gen != 0 {
        next_cursor = SiftDerivedResumeCursor {
            src_gen: last_planned_gen,
            granule: 0,
            flags: 0,
        };
    }
    if next_cursor.src_gen != 0 && target_gen != 0 {
        next_cursor = SiftDerivedResumeCursor::with_target(
            next_cursor.src_gen,
            next_cursor.granule,
            target_gen,
        );
    }
    let resume = if !more {
        SiftDerivedResumeCursor::default()
    } else if !did_work && !plan_budget_deferred {
        prev_cursor
    } else if next_cursor.granule > 0 || remaining_after {
        next_cursor
    } else {
        SiftDerivedResumeCursor::default()
    };
    let diag_dirty_granules = if more {
        let rem = if candidate_granules > granules_read {
            candidate_granules - granules_read
        } else {
            1
        };
        rem.min(u64::from(u32::MAX)) as u32
    } else {
        0
    };
    RefreshResumeOutcome {
        resume,
        diag_has_dirty: more,
        diag_dirty_granules,
    }
}

/// Computes the sorted unchanged source-generation set by comparing `previous` and
/// `fresh` sorted epoch slices while excluding partitions with column deltas (`unchanged_sources`).
pub fn compute_unchanged_source_gens(
    previous: &[sift_f2_wire::epoch_wire::SiftDerivedEpoch],
    fresh: &[sift_f2_wire::epoch_wire::SiftDerivedEpoch],
    col_delta_part_ids: &[u32],
) -> Vec<u64> {
    let mut out = Vec::with_capacity(fresh.len());
    let mut j = 0usize;
    for e in fresh {
        let ek = e.key();
        while j < previous.len() && previous[j].key() < ek {
            j += 1;
        }
        if j < previous.len() && previous[j] == *e && !col_delta_part_ids.contains(&e.part_id) {
            out.push(e.src_gen);
        }
    }
    out
}

/// Merges `current` and `previous` sorted derived records, retaining any `previous`
/// non-synthetic records whose `src_gen` is in `retain_gens` and absent from `current`
/// (`sift_derived_retain_superseded` merge-join logic).
pub fn filter_retained_previous_gens(
    current_gens: &[u64],
    previous_gens: &[u64],
    retain_gens: &[u64],
    synthetic_base: u64,
) -> Vec<usize> {
    let mut cur_sorted: Vec<u64> = current_gens.to_vec();
    cur_sorted.sort_unstable();
    let mut ret_sorted: Vec<u64> = retain_gens.to_vec();
    ret_sorted.sort_unstable();
    let mut indices = Vec::new();
    for (idx, &src_gen) in previous_gens.iter().enumerate() {
        if src_gen < synthetic_base
            && ret_sorted.binary_search(&src_gen).is_ok()
            && cur_sorted.binary_search(&src_gen).is_err()
        {
            indices.push(idx);
        }
    }
    indices
}
