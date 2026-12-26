//! Pure-Rust scope scan weight classification, open-addressed i64 weight lookup,
//! batch selection/decrement/extra-row kernels, cost & fallback decision engine
//! (`src/agg/scope/scan.c`).

use crate::scan_routing::scope_parallel_body_cost;

/// `SiftAggKind` ordinals verified against `src/agg/engine.h`.
pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_AND, SAGG_BOOL_OR,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SAGG_SUM_DISTINCT,
};

/// Weight handling mode matching `WeightMode` in `src/agg/scope/scan.c`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ScanWeightMode {
    Idempotent = 0,
    Scalable = 1,
    Loop = 2,
}

/// Classifies how one aggregate call handles multiplied row weights (`scan.c::weight_mode`).
#[inline]
pub const fn scan_weight_mode(kind: u32, is_f64: bool, exact_float: bool) -> ScanWeightMode {
    match kind {
        SAGG_MIN | SAGG_MAX | SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
        | SAGG_BOOL_OR | SAGG_BOOL_AND | SAGG_ARG_MAX | SAGG_ARG_MIN | SAGG_GROUPING => {
            ScanWeightMode::Idempotent
        }
        SAGG_COUNT_STAR | SAGG_COUNT => ScanWeightMode::Scalable,
        SAGG_SUM | SAGG_AVG => {
            if is_f64 && exact_float {
                ScanWeightMode::Loop
            } else {
                ScanWeightMode::Scalable
            }
        }
        _ => ScanWeightMode::Loop,
    }
}

/// True when every aggregate in `kinds` avoids per-copy replay (`scan.c::sift_agg_scope_spec_scalable`).
pub fn scan_spec_scalable(kinds: &[u32], is_f64: &[bool], exact_float: bool) -> bool {
    let n = kinds.len().min(is_f64.len());
    for i in 0..n {
        if scan_weight_mode(kinds[i], is_f64[i], exact_float) == ScanWeightMode::Loop {
            return false;
        }
    }
    true
}

/// Evaluates whether a batch fold needs extra weighted copies and whether cell scaling applies.
#[inline]
pub fn fold_agg_plan(
    kinds: &[u32],
    is_f64: &[bool],
    exact_float: bool,
    group_takes_cells: bool,
) -> (bool /* need_extra */, bool /* can_scale */) {
    let n = kinds.len().min(is_f64.len());
    let mut need_extra = false;
    let mut can_scale = group_takes_cells;
    for i in 0..n {
        match scan_weight_mode(kinds[i], is_f64[i], exact_float) {
            ScanWeightMode::Idempotent => {}
            ScanWeightMode::Scalable => {
                need_extra = true;
            }
            ScanWeightMode::Loop => {
                need_extra = true;
                can_scale = false;
            }
        }
    }
    (need_extra, can_scale)
}

/// Finalizes a 64-bit hash (`sift_fmix64` in `src/core/hash.h`).
pub use sift_abi::hash::fmix64;

/// Fast sorted-array membership check with contiguous-range shortcut (`sift_agg_sorted_member`).
#[inline]
pub fn sorted_member_contains(v: &[i64], key: i64) -> bool {
    if v.is_empty() {
        return false;
    }
    let first = v[0] as u64;
    let last = v[v.len() - 1] as u64;
    let n = v.len() as u64;
    if last.wrapping_sub(first) == n - 1 {
        return (key as u64).wrapping_sub(first) < n;
    }
    v.binary_search(&key).is_ok()
}

/// Looks up `value` in a linear-probed byval weight table (`entries_member`, `entries_count`).
#[inline]
pub fn weight_table_lookup_byval(
    entries_member: &[u64],
    entries_count: &[u32],
    mask: u32,
    value: u64,
) -> u32 {
    let len = entries_member.len().min(entries_count.len());
    if len == 0 {
        return 0;
    }
    let mut i = (fmix64(value) as u32 & mask) as usize;
    let mut probes = 0usize;
    while probes < len && i < len {
        let cnt = entries_count[i];
        if cnt == 0 {
            return 0;
        }
        if entries_member[i] == value {
            return cnt;
        }
        i = ((i as u32).wrapping_add(1) & mask) as usize;
        probes += 1;
    }
    0
}

/// Decrements active row weights by 1 and clears exhausted rows from `active_mask` (`scan.c::decrement_weights`).
pub fn decrement_weights(
    n_raw: u16,
    weight: &mut [u32],
    active_mask: &mut [u64],
    n_active: &mut u16,
) {
    let nblocks = (n_raw as usize).div_ceil(64).min(active_mask.len());
    for (block, mask_slot) in active_mask.iter_mut().enumerate().take(nblocks) {
        let mut remaining = *mask_slot;
        while remaining != 0 {
            let bit = remaining.trailing_zeros();
            remaining &= remaining - 1;
            let row = block * 64 + bit as usize;
            if row < weight.len() && weight[row] > 0 {
                weight[row] -= 1;
                if weight[row] == 0 {
                    *mask_slot &= !(1u64 << bit);
                    *n_active = n_active.saturating_sub(1);
                }
            }
        }
    }
}

/// Builds the selection mask of rows with `weight[r] > 1` (`scan.c::sift_agg_scope_fold`).
///
/// Returns `(n_active, last_row)`.
pub fn build_extra_sel(
    n_raw: u16,
    active_mask: &[u64],
    weight: &[u32],
    extra_mask: &mut [u64],
) -> (u16, u16) {
    let nblocks = (n_raw as usize)
        .div_ceil(64)
        .min(active_mask.len())
        .min(extra_mask.len());
    for slot in extra_mask.iter_mut().take(nblocks) {
        *slot = 0;
    }
    let mut n_active: u16 = 0;
    let mut last_row: u16 = 0;
    for (block, &amask) in active_mask.iter().enumerate().take(nblocks) {
        let mut rem = amask;
        while rem != 0 {
            let bit = rem.trailing_zeros();
            rem &= rem - 1;
            let r = block * 64 + bit as usize;
            if r < weight.len() && weight[r] > 1 {
                extra_mask[block] |= 1u64 << bit;
                n_active += 1;
                last_row = r as u16;
            }
        }
    }
    (n_active, last_row)
}

/// Weighs active rows against a sorted `i64` member slice (`scan.c::weigh_rows` sorted fast path).
///
/// Returns `(n_active, max_weight)`.
#[allow(clippy::too_many_arguments)]
pub fn weigh_rows_sorted(
    sorted: &[i64],
    n_raw: u16,
    bs_mask: &[u64],
    all_valid: bool,
    member_valid: &[u64],
    member_vals_i64: &[i64],
    member_vals_i32: &[i32],
    weight: &mut [u32],
    active_mask: &mut [u64],
) -> (u16, u32) {
    let nblocks = (n_raw as usize).div_ceil(64).min(active_mask.len());
    for slot in active_mask.iter_mut().take(nblocks) {
        *slot = 0;
    }
    let use_i32 = member_vals_i64.is_empty() && !member_vals_i32.is_empty();
    let val_len = if use_i32 {
        member_vals_i32.len()
    } else {
        member_vals_i64.len()
    };
    let mut n_active: u16 = 0;
    let mut max_w: u32 = 0;
    let limit = (n_raw as usize).min(weight.len()).min(val_len);
    for r in 0..limit {
        let blk = r >> 6;
        let bit = 1u64 << (r & 63);
        if blk < bs_mask.len() && (bs_mask[blk] & bit) != 0 {
            let valid = all_valid || (blk < member_valid.len() && (member_valid[blk] & bit) != 0);
            let key = if use_i32 {
                i64::from(member_vals_i32[r])
            } else {
                member_vals_i64[r]
            };
            let w = u32::from(valid && sorted_member_contains(sorted, key));
            weight[r] = w;
            if w != 0 {
                if blk < active_mask.len() {
                    active_mask[blk] |= bit;
                }
                n_active += 1;
                if w > max_w {
                    max_w = w;
                }
            }
        }
    }
    (n_active, max_w)
}

/// Counts total `(member, key)` pairs (`scan.c::member_pairs`).
pub fn member_pairs_count(n: u32, nkeys: Option<&[u32]>) -> i64 {
    match nkeys {
        None => i64::from(n),
        Some(ks) => ks.iter().take(n as usize).map(|&c| i64::from(c)).sum(),
    }
}

/// Decides whether member filtering should use a hash table instead of a PG `ArrayType` (`scan.c::use_hash_filter`).
#[inline]
pub const fn use_hash_filter(
    is_table: bool,
    unnest: bool,
    has_members: bool,
    array_bytes: usize,
    max_bytes: usize,
) -> bool {
    !is_table && !unnest && has_members && array_bytes > max_bytes
}

/// Computes power-of-two capacity for the scope member weight table (`scan.c::weight_capacity`).
#[inline]
pub const fn weight_capacity(
    n: u32,
    is_table: bool,
    unnest: bool,
    once: bool,
    hash_filter: bool,
    pairs: i64,
) -> u64 {
    let n64 = n as u64;
    if n64 == 0 {
        return 0;
    }
    let need = is_table || (unnest && !once) || hash_filter || (!once && pairs > (n64 as i64));
    if !need {
        return 0;
    }
    let doubled = n64.saturating_mul(2);
    let p2 = doubled.next_power_of_two();
    let max_cap = 1u64 << 32;
    if p2 < max_cap { p2 } else { max_cap }
}

/// Computes source scan cost with router share and leading-key NDV refinement (`scan.c::source_scan_price`).
#[allow(clippy::too_many_arguments)]
pub fn source_scan_price(
    members_n: u32,
    has_router: bool,
    kept_granules: i64,
    total_granules: i64,
    router_nparts: f64,
    source_parts: f64,
    lead_member_ndv: f64,
    open_cost: f64,
    body_cost: f64,
    part_cost: f64,
    out_cost: f64,
    with_out: bool,
    par_workers: i32,
    is_table: bool,
    parallel_scan: bool,
    leader_participation: bool,
    parallel_setup_cost: f64,
) -> f64 {
    if members_n == 0 {
        return 0.0;
    }
    let mut share = 1.0f64;
    let mut parts = source_parts;
    if has_router {
        share = if total_granules > 0 {
            (kept_granules as f64) / (total_granules as f64)
        } else {
            0.0
        };
        parts = router_nparts;
        if total_granules > 0 && lead_member_ndv > 0.0 {
            let ndv_share = (f64::from(members_n) / lead_member_ndv)
                .min(1.0)
                .max(1.0 / (total_granules as f64));
            if ndv_share < share {
                share = ndv_share;
            }
        }
    }
    let par_body = scope_parallel_body_cost(
        par_workers,
        is_table,
        parallel_scan,
        leader_participation,
        parallel_setup_cost,
        share * body_cost,
    );
    open_cost + par_body + parts * part_cost + if with_out { out_cost } else { 0.0 }
}

/// Fallback verdict for `scan_run` / `scan_run_groups`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ScanRunVerdict {
    RunScan = 0,
    TooManyKeys = 1,
    ExceedsWorkMem = 2,
    JoinCheaper = 3,
}

/// Evaluates whether a scope scan should run or fall back to the join child.
#[allow(clippy::too_many_arguments)]
pub fn scan_run_verdict(
    by_key: bool,
    nkeys: i32,
    max_keys: i32,
    over_mem: bool,
    bytes: usize,
    work_mem_bytes: usize,
    cost: f64,
    join_cost: f64,
    est_pairs: f64,
    actual_pairs: i64,
) -> ScanRunVerdict {
    if by_key && nkeys > max_keys {
        return ScanRunVerdict::TooManyKeys;
    }
    if over_mem || bytes > work_mem_bytes {
        return ScanRunVerdict::ExceedsWorkMem;
    }
    let scale = if est_pairs > 0.0 {
        ((actual_pairs as f64) / est_pairs).max(1.0)
    } else {
        1.0
    };
    if cost > join_cost * scale {
        return ScanRunVerdict::JoinCheaper;
    }
    ScanRunVerdict::RunScan
}

/// Serial-execution explanation code for `scan_begin`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum ScanSerialReason {
    ParallelOk = 0,
    MultiPartition = 1,
    NoWorkersPlanned = 2,
}

/// Determines serial-execution reason and effective worker count for `scan_begin`.
#[inline]
pub const fn scan_begin_parallel_cfg(
    nscopes: i32,
    parallel_safe: bool,
    planned_workers: i32,
) -> (ScanSerialReason, i32) {
    if nscopes > 1 {
        (ScanSerialReason::MultiPartition, 0)
    } else if !parallel_safe {
        (ScanSerialReason::NoWorkersPlanned, 0)
    } else {
        (ScanSerialReason::ParallelOk, planned_workers)
    }
}

/// Multiplies a 64-bit integer by a 32-bit weight as 128-bit `(lo, hi)`.
#[inline]
pub const fn scale_i64_to_i128(val: i64, extra: u32) -> (u64, i64) {
    let u = (val as i128) * (extra as i128);
    (u as u64, (u >> 64) as i64)
}

/// Scales the 3-column exact float-sum accumulator by `extra`.
#[inline]
pub const fn scale_fsum_cols(cols: &mut [i64; 3], extra: u32) {
    let e = extra as i64;
    cols[0] = cols[0].wrapping_mul(e);
    cols[1] = cols[1].wrapping_mul(e);
    cols[2] = cols[2].wrapping_mul(e);
}

/// Per-source statistics gathered during `scan_run_groups`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScanGroupCell {
    pub members_n: u32,
    pub pairs: i64,
    pub over_mem: bool,
    pub bytes: usize,
    pub price: f64,
}

/// Evaluates all `(source, group)` cells for `scan_run_groups` and returns
/// `(total_members, verdict)` (`scan.c::scan_run_groups`).
#[allow(clippy::too_many_arguments)]
pub fn eval_scan_groups(
    by_key: bool,
    nkeys: i32,
    max_keys: i32,
    work_mem_bytes: usize,
    join_cost: f64,
    est_pairs: f64,
    first_out_cost: f64,
    cells: &[ScanGroupCell],
) -> (i64, ScanRunVerdict) {
    let mut total_members: i64 = 0;
    let mut cost: f64 = 0.0;
    let mut pairs: i64 = 0;
    let mut bytes: usize = 0;
    let mut over_mem = false;
    for c in cells {
        total_members += c.pairs;
        over_mem |= c.over_mem;
        bytes = bytes.saturating_add(c.bytes);
        cost += c.price;
        pairs = if by_key {
            pairs + c.pairs
        } else {
            pairs.max(c.pairs)
        };
    }
    if by_key && pairs > 0 {
        cost += first_out_cost;
    }
    let verdict = scan_run_verdict(
        by_key,
        nkeys,
        max_keys,
        over_mem,
        bytes,
        work_mem_bytes,
        cost,
        join_cost,
        est_pairs,
        pairs,
    );
    (total_members, verdict)
}
