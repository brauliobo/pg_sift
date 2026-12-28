//! Safe Rust algorithms for core compaction (`compact.c`), delete adoption (`adopt.c`),
//! and parallel compaction (`par.c`).

use sift_host::SiftError;

use crate::tiered::{SIFT_L2_TARGET_PARTS, SIFT_MAX_PART_LEVEL};

pub(crate) const SIFT_COMPACT_FLUSH_SHARE: usize = 2;
pub(crate) const SIFT_COMPACT_FLOOR_BYTES: u64 = 256 * 1024;
pub const SIFT_EPOCH_JOIN_MAX: usize = 16;
pub(crate) const SIFT_COMPACT_PAR_MIN_GRANULES: u64 = 2;
pub(crate) const SIFT_COMPACT_PAR_SHARES: u64 = 1;

pub(crate) const SIFT_H_COMMITTED_OLD: i32 = 1;
pub(crate) const SIFT_H_ABORTED: i32 = 4;
pub(crate) const SIFT_COMPACT_PURGE_DEAD: i32 = 2;

/// One pending-delete record matching `SiftPendDelRec` (16 bytes).
pub use sift_f2_wire::common::PendDelRec as AdoptDelRec;

/// Checks whether bit `row` is set in a granule's dead-row bitmask slice.
#[inline]
pub fn bits_dead(words: Option<&[u64]>, row: u16) -> bool {
    let Some(w) = words else {
        return false;
    };
    let idx = (row >> 6) as usize;
    idx < w.len() && ((w[idx] >> (row & 63)) & 1) != 0
}

/// Returns all row indices `[0..nrows)` whose bit is set in `words`.
pub fn collect_set_bit_rows(words: &[u64], nrows: u16) -> Vec<u16> {
    let mut rows = Vec::new();
    for r in 0..nrows {
        if bits_dead(Some(words), r) {
            rows.push(r);
        }
    }
    rows
}

/// Evaluates whether a DV entry should be collected as a meanwhile delete (`dead_meanwhile`).
#[inline]
pub fn keep_meanwhile_entry(
    committed_words: Option<&[u64]>,
    row: u16,
    xmax: u32,
    xid_status: i32,
) -> bool {
    !bits_dead(committed_words, row) && !(xmax >= 3 && xid_status == SIFT_H_ABORTED)
}

/// Evaluates whether a DV entry should be collected as an unsettled delete (`unsettled_entry_keep`).
#[inline]
pub fn keep_unsettled_entry(
    all_words: Option<&[u64]>,
    settled_words: Option<&[u64]>,
    row: u16,
    xmax: u32,
    xid_status: i32,
) -> bool {
    bits_dead(all_words, row)
        && !bits_dead(settled_words, row)
        && xmax != 0
        && xid_status != SIFT_H_ABORTED
}

/// Evaluates `sift_compact_adopt_deletes` ambiguity check and executes per-output DV merge.
pub fn run_adopt_deletes<FLocate, FApply>(
    recs: &[AdoptDelRec],
    nout: usize,
    mut locate_one: FLocate,
    mut apply_one: FApply,
) -> Result<bool, SiftError>
where
    FLocate: FnMut(usize, &[AdoptDelRec], &mut [bool]) -> Result<bool, SiftError>,
    FApply: FnMut(usize) -> Result<(), SiftError>,
{
    let n = recs.len();
    let mut twice = Vec::with_capacity(n * 2);
    twice.extend_from_slice(recs);
    twice.extend_from_slice(recs);
    let mut done = vec![false; n * 2];
    let mut has_marks = vec![false; nout];

    for (k, slot) in has_marks.iter_mut().enumerate() {
        *slot = locate_one(k, &twice, &mut done)?;
    }
    if done[n..].iter().any(|&d| d) {
        return Ok(false);
    }
    for (k, &marked) in has_marks.iter().enumerate() {
        if marked {
            apply_one(k)?;
        }
    }
    Ok(true)
}

#[derive(Debug)]
pub struct PlanParCompactionArgs {
    pub total_granules: u64,
    pub workers_req: i32,
    pub max_par_maint: i32,
    pub max_par_workers: i32,
    pub blocked: bool,
    pub cut_splits: bool,
    pub epoch_kind_is_none: bool,
    pub max_alloc_size: usize,
    pub part_desc_size: usize,
    pub slot_hdr_offset: usize,
}
/// Computes `participants_of` and `nshares` + `slot_cap` for parallel compaction (`par.c`).
pub fn plan_par_compaction(
    PlanParCompactionArgs {
        total_granules,
        workers_req,
        max_par_maint,
        max_par_workers,
        blocked,
        cut_splits,
        epoch_kind_is_none,
        max_alloc_size,
        part_desc_size,
        slot_hdr_offset,
    }: PlanParCompactionArgs,
) -> Option<(u32, u32, u32)> {
    if blocked || workers_req < 2 || max_par_workers < 1 {
        return None;
    }
    let lim = (workers_req as u64)
        .min((max_par_maint.max(0) as u64) + 1)
        .min(total_granules / SIFT_COMPACT_PAR_MIN_GRANULES);
    if lim < 2 {
        return None;
    }
    let n = lim as u32;
    let nshares = ((SIFT_COMPACT_PAR_SHARES * u64::from(n))
        .min(total_granules / SIFT_COMPACT_PAR_MIN_GRANULES)) as u32;
    if nshares == 0 {
        return None;
    }
    let sides: u64 = if !cut_splits {
        1
    } else if epoch_kind_is_none {
        2
    } else {
        16
    };
    let cap = sides * (total_granules.div_ceil(u64::from(nshares)) + 1);
    if cap > (max_alloc_size / part_desc_size) as u64 {
        return None;
    }
    let raw_slot = slot_hdr_offset.saturating_add((cap as usize).saturating_mul(part_desc_size));
    let aligned_slot = (raw_slot + 7) & !7;
    if aligned_slot > max_alloc_size / (nshares as usize) {
        return None;
    }
    Some((n, nshares, cap as u32))
}

/// Groups parallel share output indices into epoch buckets that exceed `SIFT_L2_TARGET_PARTS`
/// (`join_share_outputs` in `par.c`).
pub fn group_par_join_buckets(
    nrows: &[u64],
    epochs: &[Option<i64>],
    by_epoch: bool,
) -> Vec<Vec<usize>> {
    let n = nrows.len().min(epochs.len());
    let mut used = vec![false; n];
    let mut groups = Vec::new();
    for i in 0..n {
        if used[i] || nrows[i] == 0 {
            continue;
        }
        let ep0 = if by_epoch {
            match epochs[i] {
                Some(ep) => ep,
                None => continue,
            }
        } else {
            0
        };
        let mut slots = Vec::new();
        for j in i..n {
            if used[j] || nrows[j] == 0 {
                continue;
            }
            if !by_epoch || epochs[j] == Some(ep0) {
                used[j] = true;
                slots.push(j);
            }
        }
        if slots.len() > SIFT_L2_TARGET_PARTS {
            groups.push(slots);
        }
    }
    groups
}

/// Decision of `sift_compact_filter_row` (`compact.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FilterRowOutcome {
    KeepAsIs,
    KeepFreeze { mark_settled: bool, strip_xid: bool },
    Drop { dead: bool, aborted: bool },
}

/// Classifies one row in `sift_compact_filter_row`.
#[inline]
pub fn classify_filter_row(
    keep_dead: bool,
    is_dead: bool,
    xmin: u32,
    xid_status: i32,
) -> FilterRowOutcome {
    if !keep_dead && is_dead {
        return FilterRowOutcome::Drop {
            dead: true,
            aborted: false,
        };
    }
    if xmin < 3 {
        return FilterRowOutcome::KeepAsIs;
    }
    match xid_status {
        SIFT_H_ABORTED => {
            if !keep_dead {
                FilterRowOutcome::Drop {
                    dead: false,
                    aborted: true,
                }
            } else {
                FilterRowOutcome::KeepFreeze {
                    mark_settled: true,
                    strip_xid: false,
                }
            }
        }
        SIFT_H_COMMITTED_OLD => FilterRowOutcome::KeepFreeze {
            mark_settled: false,
            strip_xid: true,
        },
        _ => FilterRowOutcome::KeepAsIs,
    }
}

/// Pre-flight classification of inputs in `write_outputs` (`compact.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct WriteOutputsPlan {
    pub max_level: u16,
    pub out_level: u16,
    pub all_l2: bool,
    pub mapped: bool,
    pub drop_dead: bool,
    pub any_dead: bool,
    pub any_unsettled: bool,
    pub input_bytes: u64,
    pub total_rows: u64,
    pub dominant: i32,
    pub defer_preagg: bool,
}

#[derive(Debug)]
pub struct PlanWriteOutputsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub levels: &'a0 [u16],
    pub nbytes: &'a1 [u64],
    pub nrows: &'a2 [u64],
    pub ndead: &'a3 [u64],
    pub has_remap: &'a4 [bool],
    pub unsettled: &'a5 [bool],
    pub action: i32,
    pub keep_level: bool,
}
/// Summarizes input descriptors for `write_outputs`.
pub fn plan_write_outputs(
    PlanWriteOutputsArgs {
        levels,
        nbytes,
        nrows,
        ndead,
        has_remap,
        unsettled,
        action,
        keep_level,
    }: PlanWriteOutputsArgs<'_, '_, '_, '_, '_, '_>,
) -> WriteOutputsPlan {
    let n = levels.len();
    let mut max_level = 0u16;
    let mut all_l2 = true;
    let mut input_bytes = 0u64;
    let mut total_rows = 0u64;
    let mut mapped = false;
    let mut drop_dead = false;
    let mut any_dead = false;
    let mut any_unsettled = false;
    let mut dominant: i32 = -1;

    for i in 0..n {
        let lvl = levels[i];
        max_level = max_level.max(lvl);
        all_l2 &= lvl >= u16::from(SIFT_MAX_PART_LEVEL);
        input_bytes = input_bytes.saturating_add(nbytes[i]);
        total_rows = total_rows.saturating_add(nrows[i]);
        mapped |= has_remap[i];
        drop_dead |= action == SIFT_COMPACT_PURGE_DEAD && ndead[i] > 0;
        any_dead |= ndead[i] > 0;
        any_unsettled |= unsettled[i];
        if !has_remap[i] {
            let cur_l2 = lvl >= u16::from(SIFT_MAX_PART_LEVEL);
            let better = if dominant < 0 {
                true
            } else {
                let dom_idx = dominant as usize;
                let dom_l2 = levels[dom_idx] >= u16::from(SIFT_MAX_PART_LEVEL);
                (cur_l2 && !dom_l2) || (cur_l2 == dom_l2 && nrows[i] > nrows[dom_idx])
            };
            if better {
                dominant = i as i32;
            }
        }
    }
    let out_level = if keep_level {
        max_level
    } else {
        (max_level + 1).min(u16::from(SIFT_MAX_PART_LEVEL))
    };
    WriteOutputsPlan {
        max_level,
        out_level,
        all_l2,
        mapped,
        drop_dead,
        any_dead,
        any_unsettled,
        input_bytes,
        total_rows,
        dominant,
        defer_preagg: max_level == 0 && input_bytes < 128 * 1024,
    }
}

/// Computes final flush levels and `single_out` for epoch sink buckets (`write_outputs`).
pub fn compute_final_flush_levels(
    bucket_rows: &[i32],
    bucket_epochs: &[i64],
    split: bool,
    epoch_kind_is_none: bool,
    sink_nout: i32,
    out_level: u16,
    bounds_hold: bool,
) -> (bool, Vec<u16>) {
    let nb = bucket_rows.len().min(bucket_epochs.len());
    let mut live_b = 0usize;
    let mut max_ep = i64::MIN;
    let mut promote_closed = false;

    for b in 0..nb {
        if bucket_rows[b] > 0 {
            live_b += 1;
            if split
                && !epoch_kind_is_none
                && sink_nout == 0
                && out_level < u16::from(SIFT_MAX_PART_LEVEL)
                && bounds_hold
            {
                if !promote_closed || bucket_epochs[b] > max_ep {
                    max_ep = bucket_epochs[b];
                }
                promote_closed = true;
            }
        }
    }
    let single_out = sink_nout == 0 && live_b == 1;
    let levels: Vec<u16> = (0..nb)
        .map(|b| {
            if promote_closed && bucket_epochs[b] < max_ep {
                u16::from(SIFT_MAX_PART_LEVEL)
            } else {
                out_level
            }
        })
        .collect();
    (single_out, levels)
}

/// Computes `granule_ends` array when `write_side` preserves input granules.
pub fn compute_granule_ends(src_nrows: &[u64], rb_nrows: u64) -> Vec<u32> {
    let mut acc = 0u64;
    src_nrows
        .iter()
        .map(|&r| {
            acc = acc.saturating_add(r);
            acc.min(rb_nrows) as u32
        })
        .collect()
}

#[derive(Debug)]
pub struct SinkFlushDueShouldFlushArgs {
    pub held: usize,
    pub used: usize,
    pub budget: usize,
    pub least_held: usize,
    pub incoming: usize,
    pub nsort: i32,
    pub largest_rb_n: i32,
    pub granule_rows: i32,
}
/// Computes `sink_flush_due` decision for one iteration of the flush loop.
pub const fn sink_flush_due_should_flush(
    SinkFlushDueShouldFlushArgs {
        held,
        used,
        budget,
        least_held,
        incoming,
        nsort,
        largest_rb_n,
        granule_rows,
    }: SinkFlushDueShouldFlushArgs,
) -> bool {
    let other = used.saturating_sub(held);
    let avail = budget.saturating_sub(other);
    let limit = avail / SIFT_COMPACT_FLUSH_SHARE;
    if held < least_held || (held < limit && used.saturating_add(incoming) < budget) {
        return false;
    }
    !(nsort == 0 && largest_rb_n < granule_rows && used.saturating_add(incoming) < budget)
}
