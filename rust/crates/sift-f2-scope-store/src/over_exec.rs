//! Safe overlay rowset permutation, key-run selection, added-months collection,
//! manifest/slab time-span pruning, live-row complement, slab exactness masks,
//! and MVCC DV-signature hashing replacing stateful C logic in
//! `src/col/f2/scope/over.c` and `src/col/f2/scope/over_delta.c`.

use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::shape::scope_month_of;

use crate::delta_plan::SpanBounds;
use crate::list_meas::{MEAS_ASIDE, path_tag_exact};

pub const OVERLAY_PCT: u64 = 10;
pub const OVERLAY_MIN_ROWS: u64 = 16_384;
pub const OVERLAY_MAX_ROWS: u64 = 4 << 20;

/// Scales raw timestamp/date value `v` by `time_unit` (matching `sift_scope_scale_time`, saturating on overflow).
#[inline]
pub const fn scale_time(v: i64, unit: i64) -> i64 {
    if unit <= 1 { v } else { v.saturating_mul(unit) }
}

/// Computes the stable-by-index permutation ordering rows by ascending `members[i]`.
pub fn rowset_sort_perm(members: &[i64]) -> Vec<u32> {
    let mut perm: Vec<u32> = (0..members.len() as u32).collect();
    perm.sort_unstable_by(|&a, &b| {
        members[a as usize]
            .cmp(&members[b as usize])
            .then_with(|| a.cmp(&b))
    });
    perm
}

/// Applies permutation `perm` in-place to a contiguous byte buffer of `perm.len()`
/// elements of `width` bytes each, following cycles with O(n/8) visited bits.
pub fn permute_column_in_place(col: &mut [u8], width: usize, perm: &[u32]) {
    let n = perm.len();
    if n <= 1 || width == 0 {
        return;
    }
    let mut seen = vec![0u8; n / 8 + 1];
    let mut hold = vec![0u8; width];
    for i in 0..n {
        if ((seen[i / 8] >> (i % 8)) & 1) != 0 {
            continue;
        }
        let mut j = i;
        hold.copy_from_slice(&col[i * width..(i + 1) * width]);
        loop {
            let k = perm[j] as usize;
            seen[j / 8] |= 1u8 << (j % 8);
            if k == i {
                col[j * width..(j + 1) * width].copy_from_slice(&hold);
                break;
            }
            col.copy_within(k * width..(k + 1) * width, j * width);
            j = k;
        }
    }
}

/// Builds `run_first[0..=nruns]` from a member-sorted `members` slice.
pub fn compute_run_first(members: &[i64]) -> Vec<u32> {
    let mut run_first = Vec::with_capacity(members.len() + 1);
    for i in 0..members.len() {
        if i == 0 || members[i] != members[i - 1] {
            run_first.push(i as u32);
        }
    }
    run_first.push(members.len() as u32);
    run_first
}

/// Binary-searches member runs for `member`, returning the run index if present.
#[inline]
pub fn find_member_run(members: &[i64], run_first: &[u32], member: i64) -> Option<u32> {
    if run_first.len() <= 1 {
        return None;
    }
    let nruns = run_first.len() - 1;
    let mut lo = 0usize;
    let mut hi = nruns;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if members[run_first[mid] as usize] < member {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo < nruns && members[run_first[lo] as usize] == member {
        Some(lo as u32)
    } else {
        None
    }
}

/// Collects the runs belonging to `key` under current pairs: base inverted-index runs
/// minus `pair_changed`, plus any `pair_changed` member that `owns_member(member)` says
/// belongs to `key`.
#[allow(clippy::too_many_arguments)]
pub fn select_key_runs<E>(
    key_val: &[i64],
    key_off: &[u32],
    key_run: &[u32],
    members: &[i64],
    run_first: &[u32],
    pair_changed: &[i64],
    key: i64,
    mut owns_member: impl FnMut(i64) -> Result<bool, E>,
) -> Result<Vec<u32>, E> {
    let (first, last) = match key_val.binary_search(&key) {
        Ok(ord) => (key_off[ord] as usize, key_off[ord + 1] as usize),
        Err(_) => (0, 0),
    };
    let mut out = Vec::with_capacity((last - first) + pair_changed.len());
    let mut c = 0usize;
    for &run in &key_run[first..last] {
        let member = members[run_first[run as usize] as usize];
        while c < pair_changed.len() && pair_changed[c] < member {
            c += 1;
        }
        if c == pair_changed.len() || pair_changed[c] != member {
            out.push(run);
        }
    }
    for &cm in pair_changed {
        if let Some(j) = find_member_run(members, run_first, cm)
            && owns_member(cm)?
        {
            out.push(j);
        }
    }
    Ok(out)
}

/// Extracts and sorts all non-null month IDs across the selected `runs`.
pub fn collect_added_months(
    runs: &[u32],
    run_first: &[u32],
    time: &[i64],
    time_null: &[u8],
) -> Vec<i32> {
    let mut nrows = 0usize;
    for &r in runs {
        let ru = r as usize;
        nrows += (run_first[ru + 1] - run_first[ru]) as usize;
    }
    let mut out = Vec::with_capacity(nrows);
    for &r in runs {
        let ru = r as usize;
        let a = run_first[ru] as usize;
        let b = run_first[ru + 1] as usize;
        for i in a..b {
            if time_null[i] == 0 {
                out.push(scope_month_of(time[i]));
            }
        }
    }
    out.sort_unstable();
    out
}

/// Overlay row cap for a summary covering `object_rows`.
#[inline]
pub const fn overlay_row_cap(object_rows: u64) -> u64 {
    let pct = (object_rows / 100) * OVERLAY_PCT;
    let lo = if pct > OVERLAY_MIN_ROWS {
        pct
    } else {
        OVERLAY_MIN_ROWS
    };
    if lo < OVERLAY_MAX_ROWS {
        lo
    } else {
        OVERLAY_MAX_ROWS
    }
}

/// Computes the complement `0..nrows \ gone` for sorted `gone` row ordinals.
pub fn live_granule_rows(nrows: u32, gone: &[u16]) -> Vec<u16> {
    let mut live = Vec::with_capacity((nrows as usize).saturating_sub(gone.len()));
    let mut gi = 0usize;
    for r in 0..nrows {
        let ru = r as u16;
        while gi < gone.len() && gone[gi] < ru {
            gi += 1;
        }
        if gi < gone.len() && gone[gi] == ru {
            gi += 1;
        } else {
            live.push(ru);
        }
    }
    live
}

/// Checks whether a span meets closed interval `[lo, hi]` scaled by `time_unit`.
#[inline]
pub const fn span_meets_scaled(span: SpanBounds, time_min: i64, time_max: i64, unit: i64) -> bool {
    if span.all {
        return true;
    }
    if time_max < time_min {
        return false;
    }
    let lo = scale_time(time_min, unit);
    let hi = scale_time(time_max, unit);
    if hi < span.lo {
        return false;
    }
    span.hi_open || lo < span.hi
}

/// Exactness triple `(path, dim, map)` mirroring `SiftSlabExact`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SlabExactBits {
    pub path: SiftMeasMask,
    pub dim: u32,
    pub map: SiftMeasMask,
}

impl SlabExactBits {
    #[inline]
    pub fn covers(self, need: Self) -> bool {
        !need.path.andnot(self.path).any()
            && (need.dim & !self.dim) == 0
            && !need.map.andnot(self.map).any()
    }
}

/// Computes slab null/aside byte for a row cell.
#[inline]
pub const fn slab_meas_null_code(is_null: bool, tag: Option<u8>) -> u8 {
    if !is_null {
        return 0;
    }
    match tag {
        Some(t) if !path_tag_exact(t) => MEAS_ASIDE,
        _ => 1,
    }
}

/// Checks whether all span-matching rows in a slab have exact path tags (`0` or `JNULL`).
pub fn slab_path_tags_exact(
    tags: &[u8],
    span: SpanBounds,
    time_unit: i64,
    time_vals: Option<&[i64]>,
    time_null: Option<&[bool]>,
) -> bool {
    for (r, &tag) in tags.iter().enumerate() {
        let in_span = if span.all {
            true
        } else if let (Some(tv), Some(tn)) = (time_vals, time_null) {
            !tn[r] && span.has(scale_time(tv[r], time_unit), false)
        } else {
            true
        };
        if in_span && !path_tag_exact(tag) {
            return false;
        }
    }
    true
}

/// Counts rows in a cached slab that fall within `span` (short-circuiting on zone bounds).
pub fn count_cached_slab_matches(
    nrows: u32,
    span: SpanBounds,
    has_time: bool,
    time_min: i64,
    time_max: i64,
    time: &[i64],
    time_null: &[u8],
) -> u64 {
    if nrows == 0 {
        return 0;
    }
    if span.all || !has_time {
        return u64::from(nrows);
    }
    if time_min <= time_max && !span_meets_scaled(span, time_min, time_max, 1) {
        return 0;
    }
    let mut matched = 0u64;
    for i in 0..(nrows as usize) {
        if time_null[i] == 0 && span.has(time[i], false) {
            matched += 1;
        }
    }
    matched
}

/// 64-bit mixing step matching `mix64` in `over_delta.c`.
#[inline]
pub const fn mix64(h: u64, v: u64) -> u64 {
    h ^ v
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2)
}

/// Computes the deterministic DV-signature over dirty part stamps `(part_gen, dv_gen, lsn, count, pages)`.
pub fn compute_live_dv_sig(stamps: &[(u64, u64, u64, u64, u32)]) -> u64 {
    let mut sig = 0x517C_C1B7_2722_0A95u64;
    for &(part_gen, dv_gen, lsn, count, pages) in stamps {
        sig = mix64(sig, part_gen);
        sig = mix64(sig, dv_gen);
        sig = mix64(sig, lsn);
        sig = mix64(sig, count);
        sig = mix64(sig, u64::from(pages));
    }
    if sig == 0 { 1 } else { sig }
}

/// Computes the next capacity for growing an overlay rowset by doubling (`sift_f2s_rowset_room`).
/// Returns `None` if current capacity already fits `cur_n + extra`.
#[inline]
pub const fn rowset_next_cap(cur_n: u32, cur_cap: u32, extra: u32) -> Option<u32> {
    let need = cur_n.saturating_add(extra);
    if need <= cur_cap {
        return None;
    }
    let doubled = cur_cap.saturating_mul(2);
    Some(if need > doubled { need } else { doubled })
}

/// Checks whether a partition entry's time bounds overlap `span`, accounting for
/// dirty column-delta time flags (`entry_meets_span` in `over.c`).
#[allow(clippy::too_many_arguments)]
pub fn span_meets_entry_bounds(
    span: SpanBounds,
    time_leaf: i32,
    time_unit: i64,
    time_cols: [i16; 2],
    entry_flags: u32,
    has_time_flags: [u32; 2],
    dirty_time_flags: [u32; 2],
    time_min: [i64; 2],
    time_max: [i64; 2],
    has_col_delta: bool,
    cd_flags: u32,
) -> bool {
    if span.all || time_leaf < 0 {
        return true;
    }
    for i in 0..2 {
        if i32::from(time_cols[i]) - 1 == time_leaf && (entry_flags & has_time_flags[i]) != 0 {
            if has_col_delta && (cd_flags & dirty_time_flags[i]) != 0 {
                return true;
            }
            if time_max[i] < time_min[i]
                || !span_meets_scaled(span, time_min[i], time_max[i], time_unit)
            {
                return false;
            }
        }
    }
    true
}

/// Matches each wanted TID in `want_tids` against `rb_tids`, returning the matching
/// row index for each wanted TID or `Err(missing_tid)` if any is absent (`sift_f2s_cached_slab_cells`).
pub fn match_cached_slab_tids(want_tids: &[u64], rb_tids: &[u64]) -> Result<Vec<u32>, u64> {
    let mut out = Vec::with_capacity(want_tids.len());
    for &want in want_tids {
        match rb_tids.iter().position(|&t| t == want) {
            Some(pos) => out.push(pos as u32),
            None => return Err(want),
        }
    }
    Ok(out)
}

/// Evaluates membership of each `member` in `keys`, consulting `edited_owns` for
/// members present in `changed` and `ckpt_lookup` otherwise (`probe_members_with_meta` in `route.c`).
pub fn probe_members_against_keys<E, FEdit, FCkpt>(
    keys: &[i64],
    changed: &[i64],
    members: &[i64],
    mut edited_owns: FEdit,
    mut ckpt_lookup: FCkpt,
) -> Result<Vec<bool>, E>
where
    FEdit: FnMut(i64, &[i64]) -> Result<bool, E>,
    FCkpt: FnMut(i64, &[i64]) -> Result<bool, E>,
{
    let mut skeys = keys.to_vec();
    skeys.sort_unstable();
    let mut schanged = changed.to_vec();
    schanged.sort_unstable();
    let mut keep = Vec::with_capacity(members.len());
    for &m in members {
        let hit = if !schanged.is_empty() && schanged.binary_search(&m).is_ok() {
            edited_owns(m, &skeys)?
        } else {
            ckpt_lookup(m, &skeys)?
        };
        keep.push(hit);
    }
    Ok(keep)
}

/// Extracts non-null values from `(vals, nulls)`, sorts and deduplicates them
/// (`member_list_router` in `route.c`).
pub fn collect_unique_sorted_nonnull_i64(vals: &[i64], nulls: &[bool]) -> Vec<i64> {
    let mut out: Vec<i64> = vals
        .iter()
        .zip(nulls.iter())
        .filter_map(|(&v, &nl)| if nl { None } else { Some(v) })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Checks whether a partition's L0 slab bounds meet `span` (`slab_meets_span` in `over.c`).
#[allow(clippy::too_many_arguments)]
#[inline]
pub fn slab_bounds_meets_span(
    span: SpanBounds,
    time_leaf: i32,
    time_unit: i64,
    time_cols: [i16; 2],
    l0_flags: u32,
    has_time_flags: [u32; 2],
    time_min: [i64; 2],
    time_max: [i64; 2],
) -> bool {
    if span.all || time_leaf < 0 || l0_flags == 0 {
        return true;
    }
    let mut i = 0usize;
    while i < 2 {
        if i32::from(time_cols[i]) - 1 == time_leaf
            && (l0_flags & has_time_flags[i]) != 0
            && !span_meets_scaled(span, time_min[i], time_max[i], time_unit)
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Filters decoded member column rows in `added_part_granule` (`over.c`),
/// keeping non-excluded, non-null rows owned by the queried key set and
/// mapping indices through `live` when `ngone > 0`.
pub fn filter_added_granule_members<E>(
    members: &[i64],
    member_null: &[u8],
    excluded: Option<&[u8]>,
    live: Option<&[u16]>,
    filter_keys: bool,
    mut owns_any: impl FnMut(i64) -> Result<bool, E>,
) -> Result<(Vec<i64>, Vec<u16>), E> {
    let mut out_members = Vec::with_capacity(members.len());
    let mut out_rows = Vec::with_capacity(members.len());
    for i in 0..members.len() {
        if excluded.is_some_and(|ex| ex[i] != 0) || member_null[i] != 0 {
            continue;
        }
        let m = members[i];
        if filter_keys && !owns_any(m)? {
            continue;
        }
        out_members.push(m);
        let row = match live {
            Some(lv) => lv[i],
            None => i as u16,
        };
        out_rows.push(row);
    }
    Ok((out_members, out_rows))
}

/// Selects up to `max_batch` remote slot indices eligible for tier priming
/// (`sift_f2s_prime_slots` in `over.c`).
pub fn collect_remote_prime_indices(
    pruned: &[bool],
    has_part: &[bool],
    is_remote: &[bool],
    dirty: &[bool],
    in_mask: &[bool],
    gone: bool,
    need_summary_excl: bool,
    max_batch: usize,
) -> Vec<usize> {
    let n = pruned
        .len()
        .min(has_part.len())
        .min(is_remote.len())
        .min(dirty.len())
        .min(in_mask.len());
    let mut out = Vec::with_capacity(n.min(max_batch));
    for i in 0..n {
        if pruned[i]
            || has_part[i]
            || !is_remote[i]
            || (gone && !dirty[i] && !need_summary_excl)
            || !in_mask[i]
        {
            continue;
        }
        out.push(i);
        if out.len() >= max_batch {
            break;
        }
    }
    out
}

/// Checks whether a single slab row falls within `added_span` (`slab_row_in_span` in `over.c`).
#[inline]
pub const fn slab_row_in_span(
    span: SpanBounds,
    has_time_leaf: bool,
    time_isnull: bool,
    raw_time: i64,
    time_unit: i64,
) -> bool {
    if span.all || !has_time_leaf {
        return true;
    }
    if time_isnull {
        return false;
    }
    span.has(scale_time(raw_time, time_unit), false)
}
