//! Safe group accumulator folding, 192-bit wide numeric math, 26-bit binned float sum,
//! arg_max/arg_min ordering, set layout & presize planning, wide-batch chunk planning,
//! and dictionary code epoch sizing moved out of `src/agg/group/group.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::agg_root::{PG_FLOAT4OID, PG_FLOAT8OID, PG_NUMERICOID, PG_TEXTOID, PG_VARCHAROID};
use sift_abi::acc::AccOp;

pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_OSA,
    SAGG_STDDEV_POP, SAGG_STDDEV_SAMP, SAGG_STRING_AGG, SAGG_SUM, SAGG_SUM_DISTINCT, SAGG_VAR_POP, SAGG_VAR_SAMP,
};

pub(crate) const PG_BPCHAROID: u32 = 1042;

const ORD_SIGN64: u64 = 1u64 << 63;

pub(crate) const SET_INIT_SLOTS: u32 = 64;
pub const SET_PRESIZE_MAX: u64 = 131_072;
pub const SET_FILTERED_PRESIZE_MAX: u64 = 16_384;
pub(crate) const VEC_LEN: u64 = 2048;

#[inline]
pub(crate) const fn kind_base(kind: u32) -> u32 {
    match kind {
        SAGG_SUM_DISTINCT => SAGG_SUM,
        SAGG_AVG_DISTINCT => SAGG_AVG,
        _ => kind,
    }
}

#[inline]
pub const fn kind_distinct(kind: u32) -> bool {
    matches!(kind, SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}

#[inline]
pub(crate) const fn kind_valued(kind: u32) -> bool {
    matches!(kind, SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
}

#[inline]
pub const fn is_gen_kind(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}

#[inline]
pub const fn is_text_oid(typid: u32) -> bool {
    matches!(typid, PG_TEXTOID | PG_VARCHAROID | PG_BPCHAROID)
}

#[inline]
pub(crate) const fn is_f64_oid(typid: u32) -> bool {
    matches!(typid, PG_FLOAT4OID | PG_FLOAT8OID)
}

#[inline]
pub const fn is_ext_call(kind: u32, arg_typid: u32) -> bool {
    (kind >= SAGG_STDDEV_POP && kind <= SAGG_BOOL_AND)
        || kind == SAGG_COUNT_ROWS
        || kind == SAGG_STRING_AGG
        || ((kind == SAGG_MIN || kind == SAGG_MAX) && is_text_oid(arg_typid))
}

#[inline]
pub const fn is_sum_wide(kind: u32, arg_derive: i32, arg_typid: u32) -> bool {
    (kind == SAGG_SUM || kind == SAGG_AVG) && arg_derive > 0 && arg_typid == PG_NUMERICOID
}

#[inline]
pub const fn agg_takes_nan(kind: u32, nxcols: i32) -> bool {
    matches!(kind, SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT)
        || (kind == SAGG_COUNT_DISTINCT && nxcols == 0)
}

/// Computes `SiftNanOp` index matching `sift_agg_nan_op`.
#[inline]
pub const fn agg_nan_op_index(kind: u32, arg_typid: u32) -> usize {
    let is_avg = kind_base(kind) == SAGG_AVG;
    let is_f4 = arg_typid == PG_FLOAT4OID;
    ((is_avg as usize) << 1) | (is_f4 as usize)
}

/// Returns whether merging two partial states may raise (`sift_agg_merge_may_raise`).
#[inline]
pub const fn merge_may_raise(kind: u32, arg_typid: u32, exact_float: bool) -> bool {
    let base = kind_base(kind);
    let folds_ovf = (base == SAGG_SUM || base == SAGG_AVG || (kind >= SAGG_STDDEV_POP && kind <= SAGG_VAR_SAMP))
        && is_f64_oid(arg_typid);
    is_gen_kind(kind) || (folds_ovf && (kind_valued(kind) || exact_float))
}

/// Classifies `AggAccOp` for `group_merge_acc`.
pub const fn classify_acc_op(kind: u32, arg_typid: u32, arg_derive: i32, exact_float: bool) -> AccOp {
    let f64_arg = is_f64_oid(arg_typid);
    let sum = if !f64_arg {
        AccOp::SumInt
    } else if exact_float {
        AccOp::SumF64Row
    } else {
        AccOp::SumF64
    };
    match kind {
        SAGG_COUNT_STAR | SAGG_COUNT => AccOp::Count,
        SAGG_COUNT_DISTINCT => AccOp::CountPiece,
        SAGG_SUM | SAGG_AVG => {
            if is_sum_wide(kind, arg_derive, arg_typid) {
                AccOp::SumWide
            } else {
                sum
            }
        }
        SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT => sum,
        SAGG_MIN => {
            if f64_arg {
                AccOp::MinF64
            } else {
                AccOp::MinInt
            }
        }
        SAGG_MAX => {
            if f64_arg {
                AccOp::MaxF64
            } else {
                AccOp::MaxInt
            }
        }
        SAGG_ARG_MAX => AccOp::ArgMax,
        SAGG_ARG_MIN => AccOp::ArgMin,
        _ => AccOp::None,
    }
}

#[inline]
pub fn fsum_fast_bin_ok(bits: u64, bin: &mut i32) -> bool {
    let exp = ((bits >> 52) & 0x7ff) as i32;
    if exp == 0 || exp == 0x7ff {
        return false;
    }
    let top = (exp - 1 + 52) / 26;
    let shift = (top * 26 - (exp - 1)) as u32;
    if (*bin >= 0 && top != *bin) || (bits & ((1u64 << shift) - 1)) != 0 {
        return false;
    }
    *bin = top;
    true
}

/// Order-preserving unsigned key for `int64` (`sift_ord_u64_of_i64`).
#[inline]
pub const fn ord_u64_of_i64(v: i64) -> u64 {
    (v as u64) ^ ORD_SIGN64
}

/// Order-preserving unsigned key for `float8` (`sift_ord_u64_of_f64`).
#[inline]
pub fn ord_u64_of_f64(v: f64) -> u64 {
    let bits = if v.is_nan() {
        0x7FF8_0000_0000_0000u64
    } else if v == 0.0 {
        0u64
    } else {
        v.to_bits()
    };
    if (bits & ORD_SIGN64) != 0 { !bits } else { bits | ORD_SIGN64 }
}

/// Returns `true` if a spec has no keys/sets/bins/filters and only unfiltered `COUNT(*)`.
pub fn spec_count_only(nkeys: i32, nsets: i32, nbins: i32, nfilters: i32, calls: &[(u32, i32)]) -> bool {
    if nkeys != 0 || nsets != 0 || nbins != 0 || nfilters != 0 {
        return false;
    }
    calls.iter().all(|&(kind, fclause)| kind == SAGG_COUNT_STAR && fclause == 0)
}

/// Computes available non-distinct group budget (`g->budget - g->dist_budget`).
#[inline]
pub(crate) const fn avail_group_budget(budget: u64, dist_budget: u64) -> u64 {
    budget.saturating_sub(dist_budget)
}

/// Computes the per-slice wide-row byte cap (`grouped_batch` / `group_update_set`).
#[inline]
pub fn wide_slice_cap(budget: u64, dist_budget: u64, max_alloc_size: u64) -> u64 {
    let avail = avail_group_budget(budget, dist_budget);
    (avail / 4).min(max_alloc_size / 4).max(16 * 1024)
}

/// Computes the target slot count for `group_presize_set` (`0` = do not presize).
#[inline]
pub fn presize_target(groups_est: u32, nsets: i32, filtered: bool, room: u64, nk: i32) -> u32 {
    if nk <= 0 || nsets <= 0 {
        return 0;
    }
    let max_presize = if filtered { SET_FILTERED_PRESIZE_MAX } else { SET_PRESIZE_MAX };
    let est = (u64::from(groups_est) / (nsets as u64)).min(max_presize);
    if est >= 4 * VEC_LEN && room > u64::from(SET_INIT_SLOTS) { est.min(room) as u32 } else { 0 }
}

/// Computes next dictionary code-slot capacity & epoch (`code_epoch_next`).
/// Returns `(new_cap, need_grow, new_epoch, zero_all)`.
#[inline]
pub fn plan_code_epoch(ncodes: u32, cur_cap: u32, cur_epoch: u32) -> (u32, bool, u32, bool) {
    let (new_cap, need_grow) = if ncodes > cur_cap {
        let p2 = ncodes.checked_next_power_of_two().unwrap_or(ncodes);
        (p2.max(256), true)
    } else {
        (cur_cap, false)
    };
    let next = cur_epoch.wrapping_add(1);
    if next == 0 { (new_cap, need_grow, 1, true) } else { (new_cap, need_grow, next, false) }
}

/// Selects how many rows fit in the next wide-row chunk (`grouped_batch`).
#[inline]
pub fn plan_wide_chunk(row_bytes: &[u64], cap: u64) -> usize {
    let mut bytes = 0u64;
    let mut chunk = 0usize;
    for &rb in row_bytes {
        if chunk > 0 && bytes.saturating_add(rb) > cap {
            break;
        }
        bytes = bytes.saturating_add(rb);
        chunk += 1;
    }
    chunk
}

/// Computes the `all`-keys bitmask for `sift_agg_group_new_within`.
#[inline]
pub const fn all_keys_mask(nkeys: i32) -> u32 {
    if nkeys >= 32 {
        u32::MAX
    } else if nkeys <= 0 {
        0
    } else {
        (1u32 << (nkeys as u32)) - 1
    }
}

/// Counts set bits in `nan[w] & take[w]` across `n_raw` rows (`acc_nan_rows`).
#[inline]
pub fn count_nan_rows(nan: &[u64], take: &[u64], n_raw: u16) -> u64 {
    let nw = (n_raw as usize).div_ceil(64).min(nan.len()).min(take.len());
    let mut n = 0u64;
    for w in 0..nw {
        n += u64::from((take[w] & nan[w]).count_ones());
    }
    n
}

/// Tests whether row `r` is valid given `(all_valid, valid_bitmap)`.
#[inline]
pub fn row_is_valid(all_valid: bool, valid: Option<&[u64]>, r: usize) -> bool {
    if all_valid {
        return true;
    }
    let Some(bits) = valid else {
        return false;
    };
    let w = r >> 6;
    w < bits.len() && ((bits[w] >> (r & 63)) & 1) != 0
}
