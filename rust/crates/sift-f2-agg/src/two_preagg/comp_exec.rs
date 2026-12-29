//! Companion index, granule-set, lookup-chain, and cell-accumulator helpers for
//! `src/col/f2/agg/two_preagg_{comp,par,shared}.c` (`#![forbid(unsafe_code)]`).

pub(crate) use crate::map_preagg::emit_cost::DIST_SRC_LIST;
use std::collections::HashSet;

use crate::preagg::plan_live::comp_index_hash;

pub(crate) const TWO_GRAN_WHOLE_PART: u32 = u32::MAX;

pub const STWO_AGG_FACT_COUNT: u8 = sift_abi::agg::FACT_COUNT as u8;
pub const STWO_AGG_DIM_COUNT: u8 = 2;
pub const STWO_AGG_FACT_NONNULL: u8 = 3;
pub const STWO_AGG_FACT_AVG: u8 = 4;
pub const STWO_AGG_ELEM_SUM: u8 = 5;
pub const STWO_AGG_ELEM_SUM_AVG: u8 = 6;
pub const STWO_AGG_ELEM_MINMAX: u8 = 7;
pub const STWO_AGG_ELEM_CNT_STAR: u8 = 8;
pub const STWO_AGG_ELEM_CNT_COL: u8 = 9;
pub const STWO_AGG_BIN_COUNT: u8 = 10;
pub const STWO_AGG_DIST_ATTR: u8 = 11;

/// Open-addressed granule membership set keyed by `(relid, part_gen, granule)` with
/// `TWO_GRAN_WHOLE_PART` matching every granule in a part.
#[derive(Debug, Default)]
pub struct TwoGranSet {
    entries: HashSet<(u32, u64, u32)>,
}

impl TwoGranSet {
    pub fn new() -> Self {
        Self {
            entries: HashSet::with_capacity(64),
        }
    }

    pub fn add(&mut self, relid: u32, part_gen: u64, granule: u32) {
        self.entries.insert((relid, part_gen, granule));
    }

    pub fn contains(&self, relid: u32, part_gen: u64, is_whole_part: bool, granule: u32) -> bool {
        if is_whole_part {
            self.entries
                .contains(&(relid, part_gen, TWO_GRAN_WHOLE_PART))
        } else {
            self.entries.contains(&(relid, part_gen, granule))
                || self
                    .entries
                    .contains(&(relid, part_gen, TWO_GRAN_WHOLE_PART))
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Companion cube open-addressing hash-table size (power of two >= 8).
pub fn comp_index_table_size(ncells: u32) -> u32 {
    let base = ncells.max(4).saturating_mul(2);
    base.next_power_of_two()
}

/// Builds linear-probing companion-index `slots` (`-1` empty) from cell key/null-mask/filter rows.
pub fn comp_index_build(
    ncells: u32,
    ndims: usize,
    comp_filter_dim: usize,
    comp_dim_map: &[i32],
    slots: &mut [i32],
    mut read_cell: impl FnMut(u32) -> (u64, u16, [i64; 16]),
) {
    slots.fill(-1);
    let mask = slots.len().saturating_sub(1);
    if slots.is_empty() || !slots.len().is_power_of_two() {
        return;
    }
    for c in 0..ncells {
        let (row_count, c_null_mask, c_keys) = read_cell(c);
        if row_count == 0 || ((c_null_mask >> comp_filter_dim) & 1) != 0 {
            continue;
        }
        let mut nm: u16 = 0;
        let mut keys = [0i64; 16];
        for d in 0..ndims.min(comp_dim_map.len()).min(16) {
            let md = comp_dim_map[d] as usize;
            if md < 16 {
                if ((c_null_mask >> md) & 1) != 0 {
                    nm |= 1u16 << d;
                } else {
                    keys[d] = c_keys[md];
                }
            }
        }
        let fval = if comp_filter_dim < 16 {
            c_keys[comp_filter_dim]
        } else {
            0
        };
        let mut at = (comp_index_hash(nm, &keys[..ndims.min(16)], fval) as usize) & mask;
        while slots[at] >= 0 {
            at = (at + 1) & mask;
        }
        slots[at] = c as i32;
    }
}

/// Probes companion-index `slots` for a matching cell and returns its count (or 0 if absent).
pub fn comp_index_probe(
    ndims: usize,
    comp_filter_dim: usize,
    comp_dim_map: &[i32],
    slots: &[i32],
    grp_null_mask: u16,
    grp_keys: &[i64],
    fval: i64,
    mut read_cell: impl FnMut(u32) -> (u16, [i64; 16], u64),
) -> u64 {
    if slots.is_empty() || !slots.len().is_power_of_two() {
        return 0;
    }
    let mask = slots.len() - 1;
    let nd = ndims.min(grp_keys.len()).min(comp_dim_map.len()).min(16);
    let mut at = (comp_index_hash(grp_null_mask, &grp_keys[..nd], fval) as usize) & mask;
    while slots[at] >= 0 {
        let (c_null_mask, c_keys, count) = read_cell(slots[at] as u32);
        let mut same = comp_filter_dim < 16 && c_keys[comp_filter_dim] == fval;
        if same {
            for d in 0..nd {
                let md = comp_dim_map[d] as usize;
                let n0 = ((grp_null_mask >> d) & 1) != 0;
                let n1 = md < 16 && ((c_null_mask >> md) & 1) != 0;
                if n0 != n1 || (!n0 && (md >= 16 || grp_keys[d] != c_keys[md])) {
                    same = false;
                    break;
                }
            }
        }
        if same {
            return count;
        }
        at = (at + 1) & mask;
    }
    0
}

/// Looks up a target hash in the 4-slot per-fact enum table (`two_preagg_comp_count` enum path).
pub fn enum_hash_slot_count(
    hashes: &[u64; 4],
    cnts: &[u32; 4],
    nn_cnts: Option<&[u32; 4]>,
    target: u64,
) -> u64 {
    for s in 0..4 {
        if hashes[s] == target {
            return match nn_cnts {
                Some(nn) => u64::from(nn[s]),
                None => u64::from(cnts[s]),
            };
        }
    }
    0
}

/// Verifies every hash bucket chain in a non-unique lookup dimension agrees on `group_pay`
/// whenever `common_pay` matches (`lookup_common_distinct`).
pub fn lookup_common_distinct(
    unique_keys: bool,
    group_pay: u32,
    common_pay: u32,
    head: &[u32],
    next: &[u32],
    mut pay_eq: impl FnMut(u32, u32, u32) -> bool,
) -> bool {
    if unique_keys || group_pay == common_pay {
        return true;
    }
    for &h in head {
        let mut r1 = h;
        if r1 == 0 {
            continue;
        }
        let i1 = (r1 - 1) as usize;
        if i1 >= next.len() || next[i1] == 0 {
            continue;
        }
        while r1 != 0 {
            let idx1 = (r1 - 1) as usize;
            let mut r2 = if idx1 < next.len() { next[idx1] } else { 0 };
            while r2 != 0 {
                let common_match = common_pay == 0 || pay_eq(r1 - 1, r2 - 1, common_pay);
                if common_match && !pay_eq(r1 - 1, r2 - 1, group_pay) {
                    return false;
                }
                let idx2 = (r2 - 1) as usize;
                r2 = if idx2 < next.len() { next[idx2] } else { 0 };
            }
            r1 = if idx1 < next.len() { next[idx1] } else { 0 };
        }
    }
    true
}

/// Multiplicity of row `r` (1-based) along its collision chain for `pay_mask`.
pub fn lookup_row_mult(
    unique_keys: bool,
    next: &[u32],
    r: u32,
    pay_mask: u32,
    mut pay_eq: impl FnMut(u32, u32, u32) -> bool,
) -> u32 {
    if unique_keys || r == 0 {
        return 1;
    }
    let idx = (r - 1) as usize;
    if idx >= next.len() || next[idx] == 0 {
        return 1;
    }
    let mut mult = 1u32;
    let mut q = next[idx];
    while q != 0 {
        if pay_mask == 0 || pay_eq(r - 1, q - 1, pay_mask) {
            mult = mult.saturating_add(1);
        }
        let qi = (q - 1) as usize;
        q = if qi < next.len() { next[qi] } else { 0 };
    }
    mult
}

/// Advances the multi-dimension Cartesian lookup iterator (`two_preagg_lookup_next`).
pub fn lookup_advance_cartesian(
    lookup_expand: u32,
    first: &[u32],
    lookup_row: &mut [u32],
    lookup_dim_mult: &mut [u32],
    mut next_of: impl FnMut(usize, u32) -> u32,
    mut pay_eq: impl FnMut(usize, u32, u32) -> bool,
    mut row_mult: impl FnMut(usize, u32) -> u32,
) -> Option<u64> {
    let mut m = lookup_expand;
    while m != 0 {
        let d = m.trailing_zeros() as usize;
        m &= m - 1;
        if d >= lookup_row.len() || d >= first.len() || d >= lookup_dim_mult.len() {
            continue;
        }
        let mut nxt = next_of(d, lookup_row[d]);
        while nxt != 0 {
            let mut seen = false;
            let mut p = first[d];
            while p != nxt && p != 0 {
                if pay_eq(d, p - 1, nxt - 1) {
                    seen = true;
                    break;
                }
                p = next_of(d, p);
            }
            if !seen {
                break;
            }
            nxt = next_of(d, nxt);
        }
        lookup_row[d] = if nxt != 0 { nxt } else { first[d] };
        lookup_dim_mult[d] = row_mult(d, lookup_row[d]);
        if nxt != 0 {
            let mut mult = 1u64;
            let mut mm = lookup_expand;
            while mm != 0 {
                let dm = mm.trailing_zeros() as usize;
                mm &= mm - 1;
                if dm < lookup_dim_mult.len() {
                    mult = mult.saturating_mul(u64::from(lookup_dim_mult[dm]));
                }
            }
            return Some(mult);
        }
    }
    None
}

#[derive(Debug)]
pub struct TwoNeedNnElemsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub agg_src: &'a0 [u8],
    pub agg_has_bin: &'a1 [bool],
    pub agg_fclause: &'a2 [i32],
    pub pb_meas: &'a3 [i32],
    pub pb_dist_mode: &'a4 [u8],
    pub nn_meas: i32,
    pub bin_meas: u8,
    pub enum_used: bool,
    pub has_nn_enum: bool,
}
/// Evaluates whether any aggregate in a two-level plan requires every element in a cell
/// to have non-null `nn_meas` (`two_preagg_verify_ext_gran`).
pub fn two_need_nn_elems(
    TwoNeedNnElemsArgs {
        agg_src,
        agg_has_bin,
        agg_fclause,
        pb_meas,
        pb_dist_mode,
        nn_meas,
        bin_meas,
        enum_used,
        has_nn_enum,
    }: TwoNeedNnElemsArgs<'_, '_, '_, '_, '_>,
) -> bool {
    if nn_meas < 0 {
        return false;
    }
    let nn_m1 = (nn_meas + 1) as u8;
    let n = agg_src
        .len()
        .min(agg_has_bin.len())
        .min(agg_fclause.len())
        .min(pb_meas.len())
        .min(pb_dist_mode.len());
    for j in 0..n {
        let src = agg_src[j];
        if (src == STWO_AGG_BIN_COUNT || (src == STWO_AGG_DIST_ATTR && agg_has_bin[j]))
            && bin_meas != nn_m1
        {
            return true;
        }
        if matches!(
            src,
            STWO_AGG_FACT_AVG
                | STWO_AGG_FACT_NONNULL
                | STWO_AGG_ELEM_SUM
                | STWO_AGG_ELEM_SUM_AVG
                | STWO_AGG_ELEM_MINMAX
                | STWO_AGG_ELEM_CNT_COL
        ) && pb_meas[j] != nn_meas
        {
            return true;
        }
        if src == STWO_AGG_DIST_ATTR && pb_dist_mode[j] == DIST_SRC_LIST && bin_meas != nn_m1 {
            return true;
        }
        if src == STWO_AGG_ELEM_CNT_STAR && agg_fclause[j] > 0 && enum_used && !has_nn_enum {
            return true;
        }
    }
    false
}

/// Sums matching bin counts plus the NULL bin (bit 5) from `fcnt - total_nonnull`.
pub fn two_bin_count_sum(bins: &[u32; 5], mask: u8, fcnt: u64) -> u64 {
    let mut sum = 0u64;
    let mut tot = 0u64;
    for (b, &cnt) in bins.iter().enumerate() {
        let c = u64::from(cnt);
        tot = tot.wrapping_add(c);
        if ((mask >> b) & 1) != 0 {
            sum = sum.wrapping_add(c);
        }
    }
    if (mask & 32) != 0 {
        sum = sum.wrapping_add(fcnt.wrapping_sub(tot));
    }
    sum
}

/// Exact disposition for Arm 0's `(category, NULL)` cell on a `STWO_AGG_BIN_COUNT`
/// aggregate when paired with Arm 1's `(category)` rollup cell.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NullSubBinAction {
    /// `A ⊆ B` is proven: zero Arm 0's cell so total = `0 + b = |A ∪ B|`.
    ZeroArm0,
    /// `A ∩ B = ∅` is proven: keep Arm 0's cell so total = `a + b = |A ∪ B|`.
    KeepArm0,
    /// Neither `A ⊆ B` nor `A ∩ B = ∅` can be proven from cell bin summaries alone.
    Ambiguous,
}

#[derive(Copy, Clone, Debug)]
pub struct NullSubBinVerifyArgs {
    pub fcnt0: u64,
    pub bins0: [u32; 5],
    pub n1: u64,
    pub bins1: [u32; 5],
    pub s_fcnt: u64,
    pub nonnull_bins: [u64; 6],
    pub mask: u8,
}

/// Proves whether Arm 0's `subrating IS NULL` cell can be zeroed (`A ⊆ B`) or
/// kept (`A ∩ B = ∅`) for a `STWO_AGG_BIN_COUNT` aggregate with 6-bit `mask`
/// (`0..5` = value bins, bit `5` = NULL bin).
pub fn verify_null_sub_bin_action(
    NullSubBinVerifyArgs {
        fcnt0,
        bins0,
        n1,
        bins1,
        s_fcnt,
        nonnull_bins,
        mask,
    }: NullSubBinVerifyArgs,
) -> NullSubBinAction {
    let a = two_bin_count_sum(&bins0, mask, fcnt0);
    let b = two_bin_count_sum(&bins1, mask, n1);
    if a == 0 || s_fcnt == n1 || b == n1 {
        return NullSubBinAction::ZeroArm0;
    }
    if b == 0 {
        return NullSubBinAction::KeepArm0;
    }
    if s_fcnt < n1 {
        return NullSubBinAction::Ambiguous;
    }

    let m5 = mask & 0x1F;
    let has_null = (mask & 32) != 0;

    if m5 == 0 {
        // NULL-only mask: a review in A (NULL favg_0) stays NULL in favg_1 unless a
        // non-null subrating has a non-null score and lands in a non-null rollup bin.
        // Also every review in B \ A must come from a non-null subrating with NULL score.
        let u_nonnull: u64 = nonnull_bins[..5].iter().sum();
        let b1_nonnull: u64 = bins1.iter().map(|&x| u64::from(x)).sum();
        if u_nonnull == 0 || b1_nonnull == 0 || b >= a.saturating_add(nonnull_bins[5]) {
            return NullSubBinAction::ZeroArm0;
        }
        return NullSubBinAction::Ambiguous;
    }

    let shifted = m5 >> m5.trailing_zeros();
    if (shifted & (shifted + 1)) != 0 {
        // Non-contiguous value-bin mask: convex combinations can escape into the gap.
        return NullSubBinAction::Ambiguous;
    }

    let lo = m5.trailing_zeros() as usize;
    let hi = (7 - m5.leading_zeros()) as usize;
    let (mut u_below, mut u_in, mut u_above) = (0u64, 0u64, 0u64);
    let (mut a_below, mut a_above) = (0u64, 0u64);
    let (mut b1_below, mut b1_above) = (0u64, 0u64);
    for k in 0..5usize {
        if k < lo {
            u_below = u_below.saturating_add(nonnull_bins[k]);
            a_below = a_below.saturating_add(u64::from(bins0[k]));
            b1_below = b1_below.saturating_add(u64::from(bins1[k]));
        } else if k > hi {
            u_above = u_above.saturating_add(nonnull_bins[k]);
            a_above = a_above.saturating_add(u64::from(bins0[k]));
            b1_above = b1_above.saturating_add(u64::from(bins1[k]));
        } else {
            u_in = u_in.saturating_add(nonnull_bins[k]);
        }
    }

    // Convexity / no-escape: a review in A can drop below `lo` only if both
    // `u_below > 0` and `b1_below > 0`, and rise above `hi` only if both
    // `u_above > 0` and `b1_above > 0`. Holds with or without bit 5 (NULL).
    if (u_below == 0 || b1_below == 0) && (u_above == 0 || b1_above == 0) {
        return NullSubBinAction::ZeroArm0;
    }

    // Generalized support pigeonhole for contiguous non-null masks:
    // Every review in B \ A either has a non-null subrating in [lo, hi] (<= u_in),
    // or has no subrating in [lo, hi] and averages across (< lo) and (> hi),
    // which requires at least one (< lo) pair, one (> hi) pair, one non-null outside
    // pair, and >= 2 subratings (<= s_fcnt - n1).
    if !has_null {
        let cross_cap = a_below
            .saturating_add(u_below)
            .min(a_above.saturating_add(u_above))
            .min(u_below.saturating_add(u_above))
            .min(s_fcnt - n1);
        let max_b_minus_a = u_in.saturating_add(cross_cap);
        if b >= a.saturating_add(max_b_minus_a) {
            return NullSubBinAction::ZeroArm0;
        }
    }

    NullSubBinAction::Ambiguous
}

#[derive(Debug)]
pub struct TwoInitDistSlotsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub naggs: usize,
    pub nbins: usize,
    pub has_bin_meas: bool,
    pub dist_mode: &'a0 [u8],
    pub dist_idx: &'a1 [i32],
    pub bin_mask: &'a2 [u8],
    pub dist_cap: &'a3 [u32],
    pub set_slot: &'a4 mut [i8],
    pub out_dim: &'a5 mut [u8],
    pub out_bin: &'a6 mut [u8],
    pub out_cap: &'a7 mut [u32],
}
/// Assigns unique `(dim, bin)` distinct-input slots for a two-level fold granule (`two_preagg_init_dist`).
pub fn two_init_dist_slots(
    TwoInitDistSlotsArgs {
        naggs,
        nbins,
        has_bin_meas,
        dist_mode,
        dist_idx,
        bin_mask,
        dist_cap,
        set_slot,
        out_dim,
        out_bin,
        out_cap,
    }: TwoInitDistSlotsArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> usize {
    set_slot.fill(-1);
    let mut nsets = 0usize;
    let max_sets = out_dim.len().min(out_bin.len()).min(out_cap.len());
    for j in 0..naggs
        .min(dist_mode.len())
        .min(dist_idx.len())
        .min(bin_mask.len())
        .min(dist_cap.len())
    {
        if dist_mode[j] != DIST_SRC_LIST {
            continue;
        }
        let d = dist_idx[j];
        if d < 0 {
            continue;
        }
        let du = d as usize;
        for b in 0..nbins {
            if has_bin_meas && ((bin_mask[j] >> b) & 1) == 0 {
                continue;
            }
            let flat = du * 6 + b;
            if flat < set_slot.len() && set_slot[flat] < 0 && nsets < max_sets {
                out_dim[nsets] = du as u8;
                out_bin[nsets] = b as u8;
                out_cap[nsets] = dist_cap[j];
                set_slot[flat] = nsets as i8;
                nsets += 1;
            }
        }
    }
    nsets
}

/// Evaluates whether a contiguous distinct-payload span `[lo, hi)` is worth reading in one I/O.
pub fn two_dist_span_ok(
    lo: u64,
    hi: u64,
    used: u64,
    budget: u64,
    blcksz: u64,
    max_alloc: u64,
) -> u64 {
    if used == 0 || hi < lo {
        return 0;
    }
    let span = hi - lo;
    let limit = budget.min(used.saturating_mul(4).max(blcksz));
    if span > limit || span > max_alloc {
        return 0;
    }
    span
}

/// Decides whether a two-level context needs hybrid month/raw splitting (`two_preagg_ctx_needs_hybrid_month`).
pub fn two_ctx_needs_hybrid_month(
    allow_partial_month: bool,
    range_month_aligned: bool,
    rejected_mask: u64,
    is_granule_grain: &[bool],
    has_monthly_dim: &[bool],
) -> bool {
    if !allow_partial_month || range_month_aligned || is_granule_grain.is_empty() {
        return false;
    }
    let n = is_granule_grain.len().min(has_monthly_dim.len());
    let mut any_monthly = false;
    for i in 0..n {
        let rej = i < 64 && ((rejected_mask >> i) & 1) != 0;
        if rej {
            continue;
        }
        if is_granule_grain[i] && !has_monthly_dim[i] {
            return false;
        }
        if has_monthly_dim[i] {
            any_monthly = true;
        }
    }
    any_monthly
}

/// Checks if a two-level aggregate plan is multiplicity-invariant (`plan_mult_invariant`).
pub fn two_plan_mult_invariant(agg_src: &[u8]) -> bool {
    !agg_src.iter().any(|&s| {
        matches!(
            s,
            STWO_AGG_ELEM_SUM
                | STWO_AGG_ELEM_SUM_AVG
                | STWO_AGG_ELEM_CNT_STAR
                | STWO_AGG_ELEM_CNT_COL
        )
    })
}

/// Evaluates a zero-key star join dimension for two-level preagg (`two_preagg_joins_ok`).
pub fn two_join_zero_key_ok(mode: u32, has_on: bool, nrows: u32, npay: i32) -> bool {
    const SAGG_J_INNER_EQUI: u32 = 1;
    const SAGG_J_LEFT_EQUI: u32 = 2;
    const SAGG_J_SEMI_EQUI: u32 = 3;
    if mode == SAGG_J_LEFT_EQUI && !has_on && nrows == 0 && npay == 0 {
        return true;
    }
    if (mode != SAGG_J_INNER_EQUI && mode != SAGG_J_SEMI_EQUI) || has_on {
        return false;
    }
    if mode == SAGG_J_INNER_EQUI {
        nrows == 1
    } else {
        nrows != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUT: [f64; 2] = [6.0, 8.0];
    const MASK_NEG: u8 = 0b00_0001; // < 6
    const MASK_NEU: u8 = 0b00_0110; // [6, 8)
    const MASK_POS: u8 = 0b01_1000; // >= 8
    const MASK_NULL: u8 = 0b10_0000; // IS NULL

    fn bin_of(v: Option<f64>) -> usize {
        match v {
            None => 5,
            Some(x) if x.is_nan() || x > CUT[1] => 4,
            Some(x) if x == CUT[1] => 3,
            Some(x) if x > CUT[0] => 2,
            Some(x) if x == CUT[0] => 1,
            Some(_) => 0,
        }
    }

    #[test]
    fn mixed_bucket_separate_reviews_upper_and_lower_tails_zero_arm0() {
        // R1: (NULL, 9.0); R2: ('a', 4.0) + ('b', 5.0) => s_fcnt=3 != n1=2, 0 < b < n1.
        let args = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 1],
            n1: 2,
            bins1: [1, 0, 0, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [2, 0, 0, 0, 0, 0],
            mask: MASK_POS,
        };
        assert_eq!(verify_null_sub_bin_action(args), NullSubBinAction::ZeroArm0);

        // Symmetric lower-tail: R1: (NULL, 4.0); R2: ('a', 9.0) + ('b', 9.5).
        let args_low = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [1, 0, 0, 0, 0],
            n1: 2,
            bins1: [1, 0, 0, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [0, 0, 0, 0, 2, 0],
            mask: MASK_NEG,
        };
        assert_eq!(
            verify_null_sub_bin_action(args_low),
            NullSubBinAction::ZeroArm0
        );
    }

    #[test]
    fn mixed_bucket_separate_reviews_middle_interval_zero_arm0() {
        // R1: (NULL, 7.0); R2: ('a', 9.0) + ('b', 9.5) => middle bucket [6, 8).
        let args = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 1, 0, 0],
            n1: 2,
            bins1: [0, 0, 1, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [0, 0, 0, 0, 2, 0],
            mask: MASK_NEU,
        };
        assert_eq!(verify_null_sub_bin_action(args), NullSubBinAction::ZeroArm0);
    }

    #[test]
    fn mixed_bucket_convexity_and_asymmetric_no_escape_zero_arm0() {
        // R1: (NULL, 9.0) + ('a', 8.5); R2: (NULL, 4.0) => nonnull all in >=8.
        let pos_args = NullSubBinVerifyArgs {
            fcnt0: 2,
            bins0: [1, 0, 0, 0, 1],
            n1: 2,
            bins1: [1, 0, 0, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [0, 0, 0, 0, 1, 0],
            mask: MASK_POS,
        };
        assert_eq!(
            verify_null_sub_bin_action(pos_args),
            NullSubBinAction::ZeroArm0
        );
        let neg_args = NullSubBinVerifyArgs {
            mask: MASK_NEG,
            ..pos_args
        };
        assert_eq!(
            verify_null_sub_bin_action(neg_args),
            NullSubBinAction::ZeroArm0
        );

        // Asymmetric no-escape for [6, 8): u_below=1 but b1_below=0; u_above=0 and b1_above=1.
        // R1: (NULL, 7.0) + ('a', 5.0) [2 ops at 7, 1 op at 5 -> avg 6.33]; R2: (NULL, 9.0).
        let asym_args = NullSubBinVerifyArgs {
            fcnt0: 2,
            bins0: [0, 0, 1, 0, 1],
            n1: 2,
            bins1: [0, 0, 1, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [1, 0, 0, 0, 0, 0],
            mask: MASK_NEU,
        };
        assert_eq!(
            verify_null_sub_bin_action(asym_args),
            NullSubBinAction::ZeroArm0
        );
    }

    #[test]
    fn mixed_bucket_null_only_mask_zero_arm0() {
        // R1: (NULL, score=NULL); R2: ('a', 9.0) + ('b', 9.0) => u_null=0, b=1, a=1.
        let args = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 0],
            n1: 2,
            bins1: [0, 0, 0, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [0, 0, 0, 0, 2, 0],
            mask: MASK_NULL,
        };
        assert_eq!(verify_null_sub_bin_action(args), NullSubBinAction::ZeroArm0);
    }

    #[test]
    fn genuinely_ambiguous_mixed_cells_must_reject() {
        // World 1: R1=(NULL,9)+('a',4)[avg 6.5], R2=('b',9) -> |A u B| = 2.
        // World 2: R1=(NULL,9), R2=('a',4)+('b',9)[avg 6.5] -> |A u B| = 1.
        let world_1_or_2 = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 1],
            n1: 2,
            bins1: [0, 0, 1, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [1, 0, 0, 0, 1, 0],
            mask: MASK_POS,
        };
        assert_eq!(
            verify_null_sub_bin_action(world_1_or_2),
            NullSubBinAction::Ambiguous
        );

        // Weighted-average counterexample:
        // R1=(NULL,9)[1 op]+('a',1)[2 ops] (avg 3.67), R2=('b',9) -> |A u B| = 2.
        // vs R1=(NULL,9)+('a',9), R2=('b',1) -> |A u B| = 1.
        let weighted_ambig = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 1],
            n1: 2,
            bins1: [1, 0, 0, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [1, 0, 0, 0, 1, 0],
            mask: MASK_POS,
        };
        assert_eq!(
            verify_null_sub_bin_action(weighted_ambig),
            NullSubBinAction::Ambiguous
        );

        // Non-contiguous mask (< 6 OR > 8): NOT convex!
        // R1=(NULL,9)+('a',4)[avg 6.5 leaves mask!], R2=('b',9) -> |A u B| = 2.
        let non_contig = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 1],
            n1: 2,
            bins1: [0, 0, 1, 0, 1],
            s_fcnt: 3,
            nonnull_bins: [1, 0, 0, 0, 1, 0],
            mask: 0b01_0001,
        };
        assert_eq!(
            verify_null_sub_bin_action(non_contig),
            NullSubBinAction::Ambiguous
        );
    }

    #[test]
    fn disjoint_b_zero_keeps_arm0() {
        let args = NullSubBinVerifyArgs {
            fcnt0: 1,
            bins0: [0, 0, 0, 0, 1],
            n1: 1,
            bins1: [0, 0, 1, 0, 0],
            s_fcnt: 2,
            nonnull_bins: [1, 0, 0, 0, 0, 0],
            mask: MASK_POS,
        };
        assert_eq!(verify_null_sub_bin_action(args), NullSubBinAction::KeepArm0);
    }

    #[test]
    fn randomized_soundness_across_all_64_masks() {
        // Deterministic xorshift64 over 5,000 multi-review, multi-subrating,
        // variable-weight, nullable-score scenarios x all 64 masks = 320,000 checks.
        let mut seed: u64 = 0x51F7_B1AC_2026_0001;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let score_choices: [Option<f64>; 8] = [
            Some(1.0),
            Some(4.5),
            Some(6.0),
            Some(7.0),
            Some(8.0),
            Some(9.5),
            Some(10.0),
            None,
        ];
        let mut proven_zero = 0u64;
        let mut proven_keep = 0u64;

        for _ in 0..5_000 {
            let n_reviews = (next_u64() % 5) as usize + 1;
            let mut fcnt0 = 0u64;
            let mut bins0 = [0u32; 5];
            let mut bins1 = [0u32; 5];
            let mut nonnull_bins = [0u64; 6];
            let mut s_fcnt = 0u64;
            let mut r_bin0: Vec<Option<usize>> = vec![None; n_reviews];
            let mut r_bin1: Vec<usize> = vec![5; n_reviews];

            for r in 0..n_reviews {
                // Choose which of 4 subratings (0 = NULL, 1..4 = non-null) this review has.
                let mut smask = (next_u64() % 15) as u8 + 1;
                if r == 0 {
                    // Ensure at least one review has NULL subrating so the cell exists.
                    smask |= 1;
                }
                let mut tot_sum = 0.0f64;
                let mut tot_cnt = 0u32;
                for s in 0..4usize {
                    if ((smask >> s) & 1) == 0 {
                        continue;
                    }
                    s_fcnt += 1;
                    let n_ops = (next_u64() % 3) as usize + 1;
                    let mut sub_sum = 0.0f64;
                    let mut sub_cnt = 0u32;
                    for _ in 0..n_ops {
                        let sc = score_choices[(next_u64() as usize) % score_choices.len()];
                        if let Some(v) = sc {
                            sub_sum += v;
                            sub_cnt += 1;
                            tot_sum += v;
                            tot_cnt += 1;
                        }
                    }
                    let sub_avg = (sub_cnt > 0).then(|| sub_sum / f64::from(sub_cnt));
                    let sb = bin_of(sub_avg);
                    if s == 0 {
                        fcnt0 += 1;
                        if sb < 5 {
                            bins0[sb] += 1;
                        }
                        r_bin0[r] = Some(sb);
                    } else {
                        nonnull_bins[sb] += 1;
                    }
                }
                let tot_avg = (tot_cnt > 0).then(|| tot_sum / f64::from(tot_cnt));
                let tb = bin_of(tot_avg);
                if tb < 5 {
                    bins1[tb] += 1;
                }
                r_bin1[r] = tb;
            }

            let n1 = n_reviews as u64;
            for mask in 0u8..64u8 {
                let mut truth = 0u64;
                for r in 0..n_reviews {
                    let in_a = r_bin0[r].is_some_and(|b| ((mask >> b) & 1) != 0);
                    let in_b = ((mask >> r_bin1[r]) & 1) != 0;
                    if in_a || in_b {
                        truth += 1;
                    }
                }
                let a = two_bin_count_sum(&bins0, mask, fcnt0);
                let b = two_bin_count_sum(&bins1, mask, n1);
                match verify_null_sub_bin_action(NullSubBinVerifyArgs {
                    fcnt0,
                    bins0,
                    n1,
                    bins1,
                    s_fcnt,
                    nonnull_bins,
                    mask,
                }) {
                    NullSubBinAction::ZeroArm0 => {
                        proven_zero += 1;
                        assert_eq!(
                            b, truth,
                            "UNSOUND ZeroArm0: mask={mask:#08b} fcnt0={fcnt0} n1={n1} s_fcnt={s_fcnt} bins0={bins0:?} nonnull={nonnull_bins:?} bins1={bins1:?} b={b} truth={truth}"
                        );
                    }
                    NullSubBinAction::KeepArm0 => {
                        proven_keep += 1;
                        assert_eq!(
                            a + b,
                            truth,
                            "UNSOUND KeepArm0: mask={mask:#08b} fcnt0={fcnt0} n1={n1} s_fcnt={s_fcnt} bins0={bins0:?} nonnull={nonnull_bins:?} bins1={bins1:?} a={a} b={b} truth={truth}"
                        );
                    }
                    NullSubBinAction::Ambiguous => {}
                }
            }
        }
        assert!(proven_zero > 0 && proven_keep > 0);
    }
}
