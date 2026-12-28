#![forbid(unsafe_code)]

//! Safe callback-driven ledger query, retirement-diff, source-finish accounting,
//! and idle-tail / dirty-plan decision helpers backing
//! `src/col/f2/derived/{ledger,idle_tail,dirty_plan}.c`.

use sift_f2_wire::caps::{SIFT_DERIVED_PAYLOAD_SLICE, SiftDerivedLinkMode};
use sift_host::SiftError;

use crate::record::DerivedRecord;

use super::{DerivedRecReader, rec_cmp, rec_key_fields};

/// Lower-bound search by `src_gen` with sequential hint cache (`sift_derived_lower`).
pub fn lower_bound_io<R: DerivedRecReader>(
    reader: &mut R,
    n: usize,
    hint_valid: bool,
    hint_pos: usize,
    hint_gen: u64,
    target_gen: u64,
) -> Result<usize, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let mut lo = 0usize;
    let mut hi = n;
    if hint_valid {
        if hint_gen == target_gen {
            return Ok(hint_pos);
        }
        if hint_gen < target_gen {
            let mut p = hint_pos;
            while p < n && rec_key_fields(&reader.get_raw(p)?).0 < target_gen {
                p += 1;
            }
            return Ok(p);
        }
        hi = hint_pos.min(n);
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if rec_key_fields(&reader.get_raw(mid)?).0 < target_gen {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

/// Binary search for granule `g` of `src_gen` in a granule-linked ledger (`sift_derived_granule_record`).
pub fn granule_record_pos_io<R: DerivedRecReader>(
    reader: &mut R,
    n: usize,
    src_gen: u64,
    g: u32,
) -> Result<usize, SiftError> {
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let (sg, _, gran, span) = rec_key_fields(&reader.get_raw(mid)?);
        if sg < src_gen || (sg == src_gen && u64::from(gran) + u64::from(span) <= u64::from(g)) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

/// Checks if two ledgers have identical `(derived_gen, payload_slice, part.nbytes)` sequences
/// (`ledger_payloads_identical` in `ledger.c`).
pub fn ledgers_payloads_identical_io<A: DerivedRecReader, B: DerivedRecReader>(
    a: &mut A,
    b: &mut B,
    n: usize,
) -> Result<bool, SiftError> {
    for i in 0..n {
        let ra = DerivedRecord::decode(&a.get_raw(i)?)?;
        let rb = DerivedRecord::decode(&b.get_raw(i)?)?;
        if ra.link.derived_gen != rb.link.derived_gen
            || ra.payload_slice != rb.payload_slice
            || ra.part.nbytes != rb.part.nbytes
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Checks byte-for-byte equality of all records in two ledgers (`sift_derived_same_records`).
pub fn ledgers_same_records_io<A: DerivedRecReader, B: DerivedRecReader>(
    a: &mut A,
    b: &mut B,
    n: usize,
) -> Result<bool, SiftError> {
    for i in 0..n {
        if a.get_raw(i)? != b.get_raw(i)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Sink for retirement diff items (`retirement_diff` in `ledger.c`).
pub trait RetireDiffSink {
    fn put_live_gen(&mut self, derived_gen: u64) -> Result<(), SiftError>;
    fn put_retired_part(&mut self, derived_gen: u64, part_raw: &[u8; 312])
    -> Result<(), SiftError>;
}

/// Merge-walks `cur` and `prev` ledgers emitting live `derived_gen` markers and retired
/// `SiftPartDesc` payloads (`retirement_diff` in `src/col/f2/derived/ledger.c`).
pub fn retirement_diff_io<C: DerivedRecReader, P: DerivedRecReader, S: RetireDiffSink>(
    cur: &mut C,
    cur_n: usize,
    prev: &mut P,
    prev_n: usize,
    link_mode: u8,
    sink: &mut S,
) -> Result<(), SiftError> {
    let mut i = 0usize;
    let mut j = 0usize;
    let mut next_rec = [0u8; 384];
    let mut have_next = false;

    while j < prev_n {
        let old = prev.get_raw(j)?;
        let (old_sg, old_dg, _, _) = rec_key_fields(&old);
        let old_flags = u32::from_le_bytes(old[28..32].try_into().unwrap_or([0; 4]));
        while i < cur_n {
            if !have_next {
                next_rec = cur.get_raw(i)?;
                have_next = true;
            }
            if rec_cmp(link_mode, &next_rec, &old) >= 0 {
                break;
            }
            let (_, ndg, _, _) = rec_key_fields(&next_rec);
            if ndg != 0 {
                sink.put_live_gen(ndg)?;
            }
            i += 1;
            have_next = false;
        }
        if i < cur_n {
            if !have_next {
                next_rec = cur.get_raw(i)?;
                have_next = true;
            }
            let (nsg, ndg, _, _) = rec_key_fields(&next_rec);
            let nflags = u32::from_le_bytes(next_rec[28..32].try_into().unwrap_or([0; 4]));
            if nsg == old_sg && ndg == old_dg {
                if ndg != 0 && ((old_flags | nflags) & SIFT_DERIVED_PAYLOAD_SLICE) != 0 {
                    sink.put_live_gen(ndg)?;
                }
                i += 1;
                have_next = false;
                j += 1;
                continue;
            }
        }
        if old_dg != 0 {
            let mut part_raw = [0u8; 312];
            part_raw.copy_from_slice(&old[32..344]);
            sink.put_retired_part(old_dg, &part_raw)?;
        }
        j += 1;
    }
    while i < cur_n {
        let r = if have_next {
            have_next = false;
            next_rec
        } else {
            cur.get_raw(i)?
        };
        let (_, ndg, _, _) = rec_key_fields(&r);
        if ndg != 0 {
            sink.put_live_gen(ndg)?;
        }
        i += 1;
    }
    Ok(())
}

/// Accounting outputs of `sift_derived_finish_source`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FinishSourceOutcome {
    pub add_scanned_bytes: u64,
    pub inc_reused_batches: bool,
    pub add_written_bytes: u64,
    pub next_cursor_gen: u64,
    pub next_cursor_granule: u32,
    pub set_yielded: bool,
    pub set_more: bool,
    pub copy_suffix: bool,
    pub preagg_stat_merges: u64,
    pub preagg_stat_granules: u64,
}

#[derive(Debug)]
pub struct ComputeFinishSourceArgs {
    pub is_preagg: bool,
    pub link_mode: u8,
    pub src_gen: u64,
    pub src_nbytes: u64,
    pub src_ngranules: u32,
    pub has_old: bool,
    pub delta_bytes: u64,
    pub delta_written: u64,
    pub before_scanned: u64,
    pub cur_scanned: u64,
    pub merged: bool,
    pub build_yielded: bool,
    pub yield_granule: u32,
    pub budget_hit: bool,
}
/// Pure accounting logic for `sift_derived_finish_source` in `src/col/f2/derived/ledger.c`.
pub const fn compute_finish_source(
    ComputeFinishSourceArgs {
        is_preagg,
        link_mode,
        src_gen,
        src_nbytes,
        src_ngranules,
        has_old,
        delta_bytes,
        delta_written,
        before_scanned,
        cur_scanned,
        merged,
        build_yielded,
        yield_granule,
        budget_hit,
    }: ComputeFinishSourceArgs,
) -> FinishSourceOutcome {
    let add_scanned_bytes = if merged {
        delta_bytes
    } else if !is_preagg {
        src_nbytes
    } else if cur_scanned == before_scanned && delta_written > 0 {
        delta_written
    } else {
        0
    };
    let inc_reused_batches =
        merged && (link_mode == SiftDerivedLinkMode::GranuleLinks as u8 || delta_written == 0);
    let add_written_bytes = if inc_reused_batches { 0 } else { delta_written };
    let (next_cursor_granule, set_yielded, set_more, copy_suffix) = if build_yielded {
        (yield_granule, true, true, has_old)
    } else {
        (0, budget_hit, false, false)
    };
    FinishSourceOutcome {
        add_scanned_bytes,
        inc_reused_batches,
        add_written_bytes,
        next_cursor_gen: src_gen,
        next_cursor_granule,
        set_yielded,
        set_more,
        copy_suffix,
        preagg_stat_merges: if merged && is_preagg { 1 } else { 0 },
        preagg_stat_granules: if merged && is_preagg {
            src_ngranules as u64
        } else {
            0
        },
    }
}

/// Pure decision for `sift_derived_fresh_tail` in `src/col/f2/derived/idle_tail.c`.
#[inline]
pub const fn is_fresh_tail(
    nblocks: u32,
    blocks_before: u32,
    high_water: u32,
    post_free: u64,
    min_blocks: u64,
) -> bool {
    if nblocks <= blocks_before || high_water < nblocks {
        return false;
    }
    post_free < min_blocks || post_free.saturating_mul(100) < (nblocks as u64) * 15
}

/// Pure eligibility check for `sift_derived_records_unsettled_carry_ok` (`dirty_plan.c`).
pub fn records_unsettled_carry_ok<R: DerivedRecReader>(
    reader: &mut R,
    n: usize,
    start_pos: usize,
    src_gen: u64,
    by_granule: bool,
) -> Result<bool, SiftError> {
    const BAD_FLAGS: u32 = (1 << 5) | (1 << 4) | (1 << 12); // SRC_PATCHED | GRANULE_PAYLOAD | BATCH_CD
    const UNSETTLED_DV: u32 = 1 << 6;
    let mut pos = start_pos;
    let mut any = false;
    while pos < n {
        let r = DerivedRecord::decode(&reader.get_raw(pos)?)?;
        if r.link.src_gen != src_gen {
            break;
        }
        any = true;
        if (r.link.flags & BAD_FLAGS) != 0 {
            return Ok(false);
        }
        if by_granule && (r.part.ngranules == 0 || r.granule_span() == 0) {
            return Ok(false);
        }
        if r.link.src_dv_gen != 0 && (r.link.flags & UNSETTLED_DV) == 0 {
            return Ok(false);
        }
        if !by_granule {
            break;
        }
        pos += 1;
    }
    Ok(any)
}

#[derive(Debug)]
pub struct EvalReclaimPreCoarseArgs {
    pub blocks: u32,
    pub is_preagg: bool,
    pub reusable: u64,
    pub quarantine: u64,
    pub struct_pending: u64,
    pub total: u64,
    pub min_blocks: u64,
    pub pre_bloat_pct: u64,
    pub free_pct: u64,
}
/// Evaluates `sift_derived_reclaim_pre` thresholds (`src/col/f2/derived/idle_tail.c`).
/// Returns `(clean, need_bloat_check, quarantined_bloat)`.
#[inline]
pub const fn eval_reclaim_pre_coarse(
    EvalReclaimPreCoarseArgs {
        blocks,
        is_preagg,
        reusable,
        quarantine,
        struct_pending,
        total,
        min_blocks,
        pre_bloat_pct,
        free_pct,
    }: EvalReclaimPreCoarseArgs,
) -> (bool, bool, bool) {
    let clean = reusable == 0 && quarantine == 0 && struct_pending == 0;
    let need_bloat = is_preagg
        && total >= min_blocks
        && total.saturating_mul(100) >= (blocks as u64) * pre_bloat_pct;
    let q_bloat =
        quarantine >= min_blocks && quarantine.saturating_mul(100) >= (blocks as u64) * free_pct;
    (clean, need_bloat, q_bloat)
}

#[derive(Debug)]
pub struct EvalTailCutFinalArgs {
    pub eff_hw: u32,
    pub reusable: u64,
    pub avail2: u64,
    pub top: u32,
    pub rehome_cut: u32,
    pub min_blocks: u64,
    pub pieces_pct: u64,
    pub free_pct: u64,
    pub move_blocks: u64,
}
/// Evaluates `sift_derived_tail_cut` final cut calculation (`src/col/f2/derived/idle_tail.c`).
/// Returns `Some((cut, need_rehome_cut))` or `None` if cut does not qualify.
pub const fn eval_tail_cut_final(
    EvalTailCutFinalArgs {
        eff_hw,
        reusable,
        avail2,
        top,
        rehome_cut,
        min_blocks,
        pieces_pct,
        free_pct,
        move_blocks,
    }: EvalTailCutFinalArgs,
) -> Option<u32> {
    let invalid = u32::MAX;
    if reusable < min_blocks || reusable.saturating_mul(100) < (eff_hw as u64) * pieces_pct {
        if top == invalid
            || eff_hw <= top
            || avail2 < min_blocks
            || avail2.saturating_mul(100) < (eff_hw as u64) * free_pct
        {
            return None;
        }
        return if rehome_cut < eff_hw {
            Some(rehome_cut)
        } else {
            None
        };
    }
    let span = if reusable < move_blocks {
        reusable
    } else {
        move_blocks
    };
    if span < min_blocks {
        return None;
    }
    let mut cut = if (eff_hw as u64) > span {
        eff_hw - span as u32
    } else {
        0
    };
    if top != invalid && top < cut && rehome_cut < cut {
        cut = rehome_cut;
    }
    Some(cut)
}

/// Evaluates `plan_set_full_part` dirty-row and reason calculation (`dirty_plan.c`).
pub const fn compute_full_part_dirty_rows(
    has_old: bool,
    src_nrows: u64,
    src_ndead: u64,
    old_ndead: u64,
    lookup_dirty_granules: u32,
    rebuild_reasons: u16,
    patched: bool,
) -> (u64, u16) {
    const REBUILD_NEW_PART: u16 = 1 << 0;
    const REBUILD_FULL_PART: u16 = 1 << 5;
    const REBUILD_LOOKUP: u16 = 1 << 3;
    const REBUILD_DICT_OR_META: u16 = 1 << 4;
    const REBUILD_COL_DELTA: u16 = 1 << 2;
    if !has_old {
        return (src_nrows, rebuild_reasons | REBUILD_NEW_PART);
    }
    let dead_delta = src_ndead.abs_diff(old_ndead);
    let has_non_dead = lookup_dirty_granules > 0
        || (rebuild_reasons & (REBUILD_LOOKUP | REBUILD_DICT_OR_META)) != 0
        || (src_ndead == 0 && (patched || (rebuild_reasons & REBUILD_COL_DELTA) != 0));
    let dead = if dead_delta > 0 {
        dead_delta
    } else {
        src_ndead
    };
    let dirty = crate::refresh::effective_dirty_rows(dead, src_nrows, has_non_dead);
    (dirty, rebuild_reasons | REBUILD_FULL_PART)
}
