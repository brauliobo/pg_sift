//! Safe group accumulator folding, 192-bit wide numeric math, 26-bit binned float sum,
//! arg_max/arg_min ordering, set layout & presize planning, wide-batch chunk planning,
//! and dictionary code epoch sizing moved out of `src/agg/group/group.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use sift_vec::{f8_is_signaling, f8_quiet};

pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_AND, SAGG_BOOL_OR,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_GROUPING,
    SAGG_MAX, SAGG_MIN, SAGG_OSA, SAGG_STDDEV_POP, SAGG_STDDEV_SAMP, SAGG_STRING_AGG, SAGG_SUM,
    SAGG_SUM_DISTINCT, SAGG_VAR_POP, SAGG_VAR_SAMP,
};

const PG_FLOAT4OID: u32 = 700;
const PG_FLOAT8OID: u32 = 701;
const PG_NUMERICOID: u32 = 1700;
const PG_TEXTOID: u32 = 25;
const PG_BPCHAROID: u32 = 1042;
const PG_VARCHAROID: u32 = 1043;

pub const AGGW_NAN: i64 = i64::MIN;

const FSUM_BITS: u32 = 26;
const FSUM_MASK: u64 = (1u64 << FSUM_BITS) - 1;
const FSUM_COUNT_MASK: u64 = (1u64 << 48) - 1;
const FSUM_TOP_SHIFT: u32 = 48;
const FSUM_FLAG_SHIFT: u32 = 56;
const FSUM_NAN: u64 = 1;
const FSUM_PINF: u64 = 2;
const FSUM_NINF: u64 = 4;
const FSUM_POS_ZERO: u64 = 8;
const FSUM_FLAG_MASK: u64 = 15u64 << FSUM_FLAG_SHIFT;

const ORD_SIGN64: u64 = 1u64 << 63;

pub(crate) const SET_INIT_SLOTS: u32 = 64;
pub const SET_PRESIZE_MAX: u64 = 131_072;
pub const SET_FILTERED_PRESIZE_MAX: u64 = 16_384;
pub(crate) const VEC_LEN: u64 = 2048;

/// Safe mirror of `AggAcc` (`src/agg/ffi.h`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Acc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

/// Fold / combine error condition raised back to PostgreSQL.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FoldErr {
    FloatOverflow,
    WideOverflow,
}

/// Safe mirror of `AggAccOp` (`src/agg/accumulator.h`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AccOp {
    None,
    Count,
    CountPiece,
    SumInt,
    SumWide,
    SumF64,
    SumF64Row,
    MinInt,
    MaxInt,
    MinF64,
    MaxF64,
    ArgMax,
    ArgMin,
}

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
    matches!(
        kind,
        SAGG_COUNT_DISTINCT | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT
    )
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
    matches!(
        kind,
        SAGG_COUNT
            | SAGG_SUM
            | SAGG_AVG
            | SAGG_MIN
            | SAGG_MAX
            | SAGG_SUM_DISTINCT
            | SAGG_AVG_DISTINCT
    ) || (kind == SAGG_COUNT_DISTINCT && nxcols == 0)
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
    let folds_ovf = (base == SAGG_SUM
        || base == SAGG_AVG
        || (kind >= SAGG_STDDEV_POP && kind <= SAGG_VAR_SAMP))
        && is_f64_oid(arg_typid);
    is_gen_kind(kind) || (folds_ovf && (kind_valued(kind) || exact_float))
}

/// Classifies `AggAccOp` for `group_merge_acc`.
#[inline]
pub const fn classify_acc_op(
    kind: u32,
    arg_typid: u32,
    arg_derive: i32,
    exact_float: bool,
) -> AccOp {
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

/// PostgreSQL float8 order comparator (`sift_f8_cmp`): NaN > +Inf, -0.0 == 0.0.
pub use sift_abi::float::f8_cmp;

/// Whether `x` replaces `cur` as min/max (`sift_f8_takes`).
#[inline]
pub fn f8_takes(x: f64, cur: f64, is_min: bool) -> bool {
    let c = f8_cmp(x, cur);
    if is_min { c <= 0 } else { c >= 0 }
}

/// Folds two NaNs according to `nan_next_mask` (`sift_nan_fold`).
#[inline]
pub(crate) fn nan_fold(nan_next_mask: u8, prev: f64, next: f64) -> f64 {
    let bit = 2 * u8::from(f8_is_signaling(prev)) + u8::from(f8_is_signaling(next));
    let keep_prev = prev.is_nan() && (!next.is_nan() || ((nan_next_mask >> bit) & 1) == 0);
    f8_quiet(if keep_prev { prev } else { next })
}

/// Exact PostgreSQL float8 addition with overflow detection (`sift_f8_add`).
#[inline]
pub fn f8_add_checked(nan_next_mask: u8, a: f64, b: f64) -> Result<f64, FoldErr> {
    if a.is_nan() || b.is_nan() {
        return Ok(nan_fold(nan_next_mask, a, b));
    }
    let res = a + b;
    if res.is_infinite() && !a.is_infinite() && !b.is_infinite() {
        return Err(FoldErr::FloatOverflow);
    }
    Ok(res)
}

#[inline]
pub fn acc_f64(a: &Acc) -> f64 {
    f64::from_bits(a.v0)
}

#[inline]
pub fn acc_f64_row(a: &Acc) -> f64 {
    if a.n == 0 { -0.0 } else { acc_f64(a) }
}

#[inline]
pub fn acc_set_f64(a: &mut Acc, d: f64) {
    a.v0 = d.to_bits();
}

#[inline]
pub fn acc_add_i128(a: &mut Acc, x: i128) {
    let cur = (((a.v1 as u64 as u128) << 64) | u128::from(a.v0)) as i128;
    let next = cur.wrapping_add(x);
    a.v0 = next as u64;
    a.v1 = (next >> 64) as i64;
}

/// Adds signed 192-bit integer `(l2, l1, l0)` into `a` (`acc_wide_add`).
#[inline]
pub(crate) fn acc_wide_add(a: &mut Acc, l0: u64, l1: u64, l2: i64) -> Result<(), FoldErr> {
    if a.aux == AGGW_NAN {
        return Ok(());
    }
    let lo = (u128::from(a.v1 as u64) << 64) | u128::from(a.v0);
    let rhs = (u128::from(l1) << 64) | u128::from(l0);
    let (sum, carry) = lo.overflowing_add(rhs);
    let (t1, ov1) = a.aux.overflowing_add(l2);
    let (top, ov2) = t1.overflowing_add(i64::from(carry));
    if ov1 || ov2 || top == AGGW_NAN {
        return Err(FoldErr::WideOverflow);
    }
    a.v0 = sum as u64;
    a.v1 = (sum >> 64) as i64;
    a.aux = top;
    Ok(())
}

#[inline]
pub fn acc_wide_add_i64(a: &mut Acc, x: i64) -> Result<(), FoldErr> {
    let sgn = x >> 63;
    acc_wide_add(a, x as u64, sgn as u64, sgn)
}

#[inline]
pub fn acc_wide_add_i128(a: &mut Acc, lo: u64, hi: i64) -> Result<(), FoldErr> {
    acc_wide_add(a, lo, hi as u64, hi >> 63)
}

#[inline]
pub fn acc_wide_add_i256(a: &mut Acc, limbs: &[u64; 4]) -> Result<(), FoldErr> {
    acc_wide_add(a, limbs[0], limbs[1], limbs[2] as i64)
}

#[inline]
pub fn acc_wide_combine(d: &mut Acc, s: &Acc) -> Result<(), FoldErr> {
    d.n += s.n;
    if s.aux == AGGW_NAN {
        d.aux = AGGW_NAN;
        Ok(())
    } else {
        acc_wide_add(d, s.v0, s.v1 as u64, s.aux)
    }
}

#[inline]
const fn fsum_count(a: &Acc) -> i64 {
    ((a.n as u64) & FSUM_COUNT_MASK) as i64
}

#[inline]
const fn fsum_top(a: &Acc) -> i32 {
    ((((a.n as u64) >> FSUM_TOP_SHIFT) & 0xff) as i32) - 1
}

#[inline]
const fn fsum_flags(a: &Acc) -> u64 {
    (a.n as u64) >> FSUM_FLAG_SHIFT
}

#[inline]
fn fsum_set_top(a: &mut Acc, top: i32) {
    let cur = a.n as u64;
    let cleared = cur & !(0xffu64 << FSUM_TOP_SHIFT);
    a.n = (cleared | (((top + 1) as u64) << FSUM_TOP_SHIFT)) as i64;
}

#[inline]
fn fsum_shift(c: &mut [i64; 3], delta: i32) {
    for k in (0..3).rev() {
        let ki = k as i32;
        c[k] = if ki >= delta {
            c[(ki - delta) as usize]
        } else {
            0
        };
    }
}

#[inline]
fn fsum_raise(a: &mut Acc, top: i32) {
    let cur = fsum_top(a);
    if cur >= 0 {
        let mut c = [a.v0 as i64, a.v1, a.aux];
        fsum_shift(&mut c, top - cur);
        a.v0 = c[0] as u64;
        a.v1 = c[1];
        a.aux = c[2];
    }
    fsum_set_top(a, top);
}

#[inline]
fn fsum_deposit(a: &mut Acc, x: f64) {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7ff) as i32;
    let m = (u & ((1u64 << 52) - 1)) | if e != 0 { 1u64 << 52 } else { 0 };
    let pos = if e != 0 { e - 1 } else { 0 };
    let top = (pos + 52) / (FSUM_BITS as i32);
    if top > fsum_top(a) {
        fsum_raise(a, top);
    }
    let s = pos - (FSUM_BITS as i32) * (fsum_top(a) - 2);
    let t: u128 = if s >= 0 {
        u128::from(m) << (s as u32)
    } else if -s < 64 {
        u128::from(m >> ((-s) as u32))
    } else {
        0
    };
    let d0 = (t >> (2 * FSUM_BITS)) as i64;
    let d1 = ((t >> FSUM_BITS) as u64 & FSUM_MASK) as i64;
    let d2 = (t as u64 & FSUM_MASK) as i64;
    let mut c = [a.v0 as i64, a.v1, a.aux];
    if (u >> 63) != 0 {
        c[0] -= d0;
        c[1] -= d1;
        c[2] -= d2;
    } else {
        c[0] += d0;
        c[1] += d1;
        c[2] += d2;
    }
    a.v0 = c[0] as u64;
    a.v1 = c[1];
    a.aux = c[2];
}

#[inline]
const fn fsum_has_nan(a: &Acc) -> bool {
    (fsum_flags(a) & FSUM_NAN) != 0
}

#[inline]
fn fsum_set_nan(a: &mut Acc, nan: f64) {
    a.v0 = nan.to_bits();
    a.v1 = 0;
    a.aux = 0;
    fsum_set_top(a, -1);
    a.n = ((a.n as u64) | (FSUM_NAN << FSUM_FLAG_SHIFT)) as i64;
}

#[inline]
fn fsum_nan_sum(a: &Acc) -> f64 {
    let nan = f64::from_bits(a.v0);
    if fsum_count(a) == 1 {
        nan
    } else {
        f8_quiet(nan)
    }
}

#[inline]
fn fsum_put(a: &mut Acc, x: f64) {
    if x.is_nan() {
        fsum_set_nan(a, x);
    } else if x.is_infinite() {
        let fl = if x > 0.0 { FSUM_PINF } else { FSUM_NINF };
        a.n = ((a.n as u64) | (fl << FSUM_FLAG_SHIFT)) as i64;
    } else if x != 0.0 {
        fsum_deposit(a, x);
    } else if !x.is_sign_negative() {
        a.n = ((a.n as u64) | (FSUM_POS_ZERO << FSUM_FLAG_SHIFT)) as i64;
    }
}

/// Folds one float8 into binned accumulator `a` (`fsum_add`).
#[inline]
pub fn fsum_add(a: &mut Acc, x: f64, nan_next_mask: u8) {
    if !fsum_has_nan(a) {
        fsum_put(a, x);
    } else if x.is_nan() {
        fsum_set_nan(a, nan_fold(nan_next_mask, fsum_nan_sum(a), x));
    }
}

/// Combines two binned float8 accumulators (`fsum_combine`).
pub fn fsum_combine(d: &mut Acc, s: &Acc, nan_next_mask: u8) {
    let stop = fsum_top(s);
    let n = fsum_count(d) + fsum_count(s);
    let flags = (fsum_flags(d) | fsum_flags(s)) << FSUM_FLAG_SHIFT;

    if fsum_has_nan(s) {
        let nan = if fsum_has_nan(d) {
            nan_fold(nan_next_mask, fsum_nan_sum(d), fsum_nan_sum(s))
        } else {
            f64::from_bits(s.v0)
        };
        fsum_set_nan(d, nan);
    } else if !fsum_has_nan(d) && stop >= 0 {
        if stop > fsum_top(d) {
            fsum_raise(d, stop);
        }
        let mut sc = [s.v0 as i64, s.v1, s.aux];
        fsum_shift(&mut sc, fsum_top(d) - stop);
        d.v0 = ((d.v0 as i64) + sc[0]) as u64;
        d.v1 += sc[1];
        d.aux += sc[2];
    }
    let cleared = (d.n as u64) & !(FSUM_COUNT_MASK | FSUM_FLAG_MASK);
    d.n = (cleared | (n as u64) | flags) as i64;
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
    if (bits & ORD_SIGN64) != 0 {
        !bits
    } else {
        bits | ORD_SIGN64
    }
}

/// Offers one row to an `arg_max`/`arg_min` accumulator (`sift_argacc_offer`).
#[inline]
pub fn argacc_offer(acc: &mut Acc, is_max: bool, cmp_key: u64, val: i64, val_null: bool) {
    let better = if is_max {
        cmp_key > acc.v0
    } else {
        cmp_key < acc.v0
    };
    if acc.n == 0 || better {
        acc.v0 = cmp_key;
        acc.v1 = val;
        acc.aux = i64::from(val_null);
    }
    acc.n += 1;
}

/// Combines two `arg_max`/`arg_min` accumulators (`sift_argacc_merge`).
#[inline]
pub fn argacc_merge(d: &mut Acc, s: &Acc, is_max: bool) {
    if s.n == 0 {
        return;
    }
    let better = if is_max { s.v0 > d.v0 } else { s.v0 < d.v0 };
    if d.n == 0 || better {
        d.v0 = s.v0;
        d.v1 = s.v1;
        d.aux = s.aux;
    }
    d.n += s.n;
}

/// Folds `rows` NaN rows into `acc` (`fold_nan`).
#[inline]
pub fn fold_nan(acc: &mut Acc, sum_wide: bool, rows: u64) {
    if rows == 0 {
        return;
    }
    if sum_wide {
        acc.aux = AGGW_NAN;
    } else {
        acc.aux += rows as i64;
    }
}

/// Combines partial accumulator `s` into `d` (`sift_agg_acc_combine`).
pub fn acc_combine(op: AccOp, nan_next_mask: u8, d: &mut Acc, s: &Acc) -> Result<(), FoldErr> {
    match op {
        AccOp::Count => {
            d.n += s.n;
            d.aux += s.aux;
        }
        AccOp::CountPiece => {
            d.v0 = d.v0.wrapping_add(s.v0);
            d.aux |= s.aux;
        }
        AccOp::SumF64 => fsum_combine(d, s, nan_next_mask),
        AccOp::SumF64Row => {
            let sum = f8_add_checked(nan_next_mask, acc_f64_row(d), acc_f64_row(s))?;
            acc_set_f64(d, sum);
            d.n += s.n;
            d.aux += s.aux;
        }
        AccOp::SumInt => {
            let rhs = (((s.v1 as u64 as u128) << 64) | u128::from(s.v0)) as i128;
            acc_add_i128(d, rhs);
            d.n += s.n;
            d.aux += s.aux;
        }
        AccOp::SumWide => acc_wide_combine(d, s)?,
        AccOp::MinInt | AccOp::MaxInt => {
            d.aux += s.aux;
            if s.n != 0 {
                let takes = if op == AccOp::MinInt {
                    (s.v0 as i64) < (d.v0 as i64)
                } else {
                    (s.v0 as i64) > (d.v0 as i64)
                };
                if d.n == 0 || takes {
                    d.v0 = s.v0;
                }
                d.n += s.n;
            }
        }
        AccOp::MinF64 | AccOp::MaxF64 => {
            d.aux += s.aux;
            if s.n != 0 {
                if d.n == 0 || f8_takes(acc_f64(s), acc_f64(d), op == AccOp::MinF64) {
                    d.v0 = s.v0;
                }
                d.n += s.n;
            }
        }
        AccOp::ArgMax => argacc_merge(d, s, true),
        AccOp::ArgMin => argacc_merge(d, s, false),
        AccOp::None => {}
    }
    Ok(())
}

/// Returns `true` if a spec has no keys/sets/bins/filters and only unfiltered `COUNT(*)`.
pub fn spec_count_only(
    nkeys: i32,
    nsets: i32,
    nbins: i32,
    nfilters: i32,
    calls: &[(u32, i32)],
) -> bool {
    if nkeys != 0 || nsets != 0 || nbins != 0 || nfilters != 0 {
        return false;
    }
    calls
        .iter()
        .all(|&(kind, fclause)| kind == SAGG_COUNT_STAR && fclause == 0)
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
    let max_presize = if filtered {
        SET_FILTERED_PRESIZE_MAX
    } else {
        SET_PRESIZE_MAX
    };
    let est = (u64::from(groups_est) / (nsets as u64)).min(max_presize);
    if est >= 4 * VEC_LEN && room > u64::from(SET_INIT_SLOTS) {
        est.min(room) as u32
    } else {
        0
    }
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
    if next == 0 {
        (new_cap, need_grow, 1, true)
    } else {
        (new_cap, need_grow, next, false)
    }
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
