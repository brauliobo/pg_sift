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
