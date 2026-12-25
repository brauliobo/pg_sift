//! Unified columnar aggregate accumulators (`AggAcc`, `MinMaxAcc`, `AvgAcc`).
//!
//! Re-exports [`AccWide`], [`WelfordAcc`], [`FSumState`], [`NeumaierSum`], and [`FloatSumAcc`].

use sift_host::SiftError;
use sift_simd::agg as simd_agg;

pub use crate::acc_wide::{AGGW_NAN, AccWide, MomKind, WelfordAcc};
use crate::argext::{ArgDir, ArgExt};
use crate::batch::BatchSel;
use crate::float_ord::{NanOp, f8_takes};
pub use crate::fsum::{FSumState, FloatSumAcc, FloatSumMode, NeumaierSum, RawAcc32};
use crate::vec::{BitMask2048, ColData, ColVec, STRVIEW_INLINE_MAX, Validity};

/// Typed extremum value stored by `MinMaxAcc`.
#[derive(Clone, Debug, PartialEq)]
pub enum MinMaxVal {
    I64(i64),
    I128(i128),
    F64(f64),
    Bytes(Vec<u8>),
}

/// Exact `MIN` / `MAX` accumulator with PostgreSQL `-0.0`/NaN total-order parity.
#[derive(Clone, Debug)]
pub struct MinMaxAcc {
    pub is_min: bool,
    pub count: i64,
    pub nan_count: i64,
    pub val: Option<MinMaxVal>,
}

impl MinMaxAcc {
    pub const fn new(is_min: bool) -> Self {
        Self {
            is_min,
            count: 0,
            nan_count: 0,
            val: None,
        }
    }

    fn offer_ord<T: Ord + Copy>(
        &mut self,
        x: T,
        extract: impl FnOnce(&MinMaxVal) -> Option<T>,
        wrap: impl FnOnce(T) -> MinMaxVal,
    ) {
        let take = match &self.val {
            None => true,
            Some(cur) => extract(cur).is_some_and(|c| if self.is_min { x < c } else { x > c }),
        };
        if take {
            self.val = Some(wrap(x));
        }
        self.count += 1;
    }

    pub fn offer_i64(&mut self, x: i64) {
        self.offer_ord(
            x,
            |v| match *v {
                MinMaxVal::I64(c) => Some(c),
                _ => None,
            },
            MinMaxVal::I64,
        );
    }

    pub fn offer_i128(&mut self, x: i128) {
        self.offer_ord(
            x,
            |v| match *v {
                MinMaxVal::I128(c) => Some(c),
                _ => None,
            },
            MinMaxVal::I128,
        );
    }

    /// Offers a `float8` using PostgreSQL's `float8smaller`/`float8larger` (`f8_takes`):
    /// `NaN == NaN > +Inf`, `-0.0 == +0.0`, and on equal values the later operand wins.
    pub fn offer_f64(&mut self, x: f64) {
        let take = match &self.val {
            None => true,
            Some(MinMaxVal::F64(cur)) => f8_takes(x, *cur, self.is_min),
            _ => false,
        };
        if take {
            self.val = Some(MinMaxVal::F64(x));
        }
        self.count += 1;
    }

    pub fn offer_bytes(&mut self, bytes: &[u8]) {
        let take = match &self.val {
            None => true,
            Some(MinMaxVal::Bytes(cur)) => {
                let ord = bytes.cmp(cur.as_slice());
                if self.is_min {
                    ord.is_lt()
                } else {
                    ord.is_gt()
                }
            }
            _ => false,
        };
        if take {
            self.val = Some(MinMaxVal::Bytes(bytes.to_vec()));
        }
        self.count += 1;
    }

    pub fn offer_numeric_nan(&mut self) {
        self.nan_count += 1;
    }

    /// Returns `true` if a scaled numeric `MIN`/`MAX` resolves to PG `NaN`:
    /// `MAX` yields `NaN` whenever any `NaN` was seen; `MIN` yields `NaN` only if all rows were `NaN`.
    #[inline]
    pub const fn numeric_result_is_nan(&self) -> bool {
        if self.nan_count == 0 {
            false
        } else if self.is_min {
            self.count == 0
        } else {
            true
        }
    }

    pub fn combine(&mut self, other: &Self) -> Result<(), SiftError> {
        if self.is_min != other.is_min {
            return Err(SiftError::Invariant {
                msg: "cannot combine MIN and MAX accumulators".to_owned(),
            });
        }
        self.nan_count += other.nan_count;
        if other.count == 0 {
            return Ok(());
        }
        let takes = |ord: std::cmp::Ordering| {
            if self.is_min {
                ord.is_lt()
            } else {
                ord.is_gt()
            }
        };
        match (&self.val, &other.val) {
            (None, Some(v)) => self.val = Some(v.clone()),
            (Some(MinMaxVal::I64(a)), Some(MinMaxVal::I64(b))) if takes(b.cmp(a)) => {
                self.val = Some(MinMaxVal::I64(*b));
            }
            (Some(MinMaxVal::I128(a)), Some(MinMaxVal::I128(b))) if takes(b.cmp(a)) => {
                self.val = Some(MinMaxVal::I128(*b));
            }
            (Some(MinMaxVal::F64(a)), Some(MinMaxVal::F64(b))) if f8_takes(*b, *a, self.is_min) => {
                self.val = Some(MinMaxVal::F64(*b));
            }
            (Some(MinMaxVal::Bytes(a)), Some(MinMaxVal::Bytes(b))) if takes(b.cmp(a)) => {
                self.val = Some(MinMaxVal::Bytes(b.clone()));
            }
            (Some(MinMaxVal::I64(_)), Some(MinMaxVal::I64(_)))
            | (Some(MinMaxVal::I128(_)), Some(MinMaxVal::I128(_)))
            | (Some(MinMaxVal::F64(_)), Some(MinMaxVal::F64(_)))
            | (Some(MinMaxVal::Bytes(_)), Some(MinMaxVal::Bytes(_)))
            | (Some(_), None) => {}
            _ => {
                return Err(SiftError::Invariant {
                    msg: "mismatched MinMaxAcc value types".to_owned(),
                });
            }
        }
        self.count += other.count;
        Ok(())
    }
}

/// Exact `AVG` accumulator across integer/numeric, wide 192-bit, and `float8` domains.
#[derive(Clone, Copy, Debug)]
pub enum AvgAcc {
    Int {
        count: i64,
        sum: i128,
        nan_count: i64,
    },
    Wide(AccWide),
    F64(FloatSumAcc),
}

impl AvgAcc {
    pub const fn new_int() -> Self {
        Self::Int {
            count: 0,
            sum: 0,
            nan_count: 0,
        }
    }

    pub const fn new_wide() -> Self {
        Self::Wide(AccWide::ZERO)
    }

    pub const fn new_f64(mode: FloatSumMode, is_float4: bool) -> Self {
        Self::F64(FloatSumAcc::new(mode, NanOp::for_agg(true, is_float4)))
    }

    pub fn finalize_f64(&self) -> Result<Option<f64>, SiftError> {
        match self {
            Self::Int {
                count,
                sum,
                nan_count,
            } => {
                if *nan_count > 0 {
                    Ok(Some(f64::NAN))
                } else if *count == 0 {
                    Ok(None)
                } else {
                    Ok(Some((*sum as f64) / (*count as f64)))
                }
            }
            Self::Wide(w) => {
                if w.is_nan() {
                    Ok(Some(f64::NAN))
                } else if w.count == 0 {
                    Ok(None)
                } else if let Some(v) = w.to_i128() {
                    Ok(Some((v as f64) / (w.count as f64)))
                } else {
                    Err(SiftError::Range {
                        msg: "wide average exceeds f64 conversion range".to_owned(),
                    })
                }
            }
            Self::F64(fs) => {
                let Some(s) = fs.value()? else {
                    return Ok(None);
                };
                Ok(Some(s / (fs.count as f64)))
            }
        }
    }
}

/// Exhaustive, type-safe aggregate accumulator (`Count`, `SumI64`, `SumI128`, `SumWide`,
/// `SumF64`, `Avg`, `Min`, `Max`, `BoolAnd`, `BoolOr`, `Var`, `Stddev`, `ArgExt`).
#[derive(Clone, Debug)]
pub enum AggAcc {
    Count {
        count: i64,
        nan_count: i64,
    },
    SumI64 {
        count: i64,
        sum: i128,
        nan_count: i64,
    },
    SumI128 {
        count: i64,
        sum: i128,
        nan_count: i64,
    },
    SumWide(AccWide),
    SumF64(FloatSumAcc),
    Avg(AvgAcc),
    Min(MinMaxAcc),
    Max(MinMaxAcc),
    BoolAnd {
        count: i64,
        val: bool,
    },
    BoolOr {
        count: i64,
        val: bool,
    },
    Var {
        kind: MomKind,
        state: WelfordAcc,
    },
    Stddev {
        kind: MomKind,
        state: WelfordAcc,
    },
    ArgExt(ArgExt),
}

impl AggAcc {
    pub const fn count() -> Self {
        Self::Count {
            count: 0,
            nan_count: 0,
        }
    }

    pub const fn sum_i64() -> Self {
        Self::SumI64 {
            count: 0,
            sum: 0,
            nan_count: 0,
        }
    }

    pub const fn sum_i128() -> Self {
        Self::SumI128 {
            count: 0,
            sum: 0,
            nan_count: 0,
        }
    }

    pub const fn sum_wide() -> Self {
        Self::SumWide(AccWide::ZERO)
    }

    pub const fn sum_f64(mode: FloatSumMode, is_float4: bool) -> Self {
        Self::SumF64(FloatSumAcc::new(mode, NanOp::for_agg(false, is_float4)))
    }

    pub const fn avg_int() -> Self {
        Self::Avg(AvgAcc::new_int())
    }

    pub const fn avg_f64(mode: FloatSumMode, is_float4: bool) -> Self {
        Self::Avg(AvgAcc::new_f64(mode, is_float4))
    }

    pub const fn min() -> Self {
        Self::Min(MinMaxAcc::new(true))
    }

    pub const fn max() -> Self {
        Self::Max(MinMaxAcc::new(false))
    }

    pub const fn bool_and() -> Self {
        Self::BoolAnd {
            count: 0,
            val: true,
        }
    }

    pub const fn bool_or() -> Self {
        Self::BoolOr {
            count: 0,
            val: false,
        }
    }

    pub const fn var_pop() -> Self {
        Self::Var {
            kind: MomKind::VarPop,
            state: WelfordAcc::EMPTY,
        }
    }

    pub const fn var_samp() -> Self {
        Self::Var {
            kind: MomKind::VarSamp,
            state: WelfordAcc::EMPTY,
        }
    }

    pub const fn stddev_pop() -> Self {
        Self::Stddev {
            kind: MomKind::StddevPop,
            state: WelfordAcc::EMPTY,
        }
    }

    pub const fn stddev_samp() -> Self {
        Self::Stddev {
            kind: MomKind::StddevSamp,
            state: WelfordAcc::EMPTY,
        }
    }

    pub const fn arg_min() -> Self {
        Self::ArgExt(ArgExt::new(ArgDir::Min))
    }

    pub const fn arg_max() -> Self {
        Self::ArgExt(ArgExt::new(ArgDir::Max))
    }

    /// Combines another `AggAcc` of the same variant into `self`.
    pub fn combine(&mut self, other: &Self) -> Result<(), SiftError> {
        match (self, other) {
            (
                Self::Count { count, nan_count },
                Self::Count {
                    count: oc,
                    nan_count: on,
                },
            ) => {
                *count += *oc;
                *nan_count += *on;
                Ok(())
            }
            (
                Self::SumI64 {
                    count,
                    sum,
                    nan_count,
                },
                Self::SumI64 {
                    count: oc,
                    sum: os,
                    nan_count: on,
                },
            )
            | (
                Self::SumI128 {
                    count,
                    sum,
                    nan_count,
                },
                Self::SumI128 {
                    count: oc,
                    sum: os,
                    nan_count: on,
                },
            ) => {
                *count += *oc;
                *sum = sum.wrapping_add(*os);
                *nan_count += *on;
                Ok(())
            }
            (Self::SumWide(d), Self::SumWide(s)) => d.combine(s),
            (Self::SumF64(d), Self::SumF64(s)) => d.combine(s),
            (Self::Avg(d), Self::Avg(s)) => match (d, s) {
                (
                    AvgAcc::Int {
                        count,
                        sum,
                        nan_count,
                    },
                    AvgAcc::Int {
                        count: oc,
                        sum: os,
                        nan_count: on,
                    },
                ) => {
                    *count += *oc;
                    *sum = sum.wrapping_add(*os);
                    *nan_count += *on;
                    Ok(())
                }
                (AvgAcc::Wide(dw), AvgAcc::Wide(sw)) => dw.combine(sw),
                (AvgAcc::F64(df), AvgAcc::F64(sf)) => df.combine(sf),
                _ => Err(SiftError::Invariant {
                    msg: "mismatched AvgAcc variants".to_owned(),
                }),
            },
            (Self::Min(d), Self::Min(s)) | (Self::Max(d), Self::Max(s)) => d.combine(s),
            (Self::BoolAnd { count, val }, Self::BoolAnd { count: oc, val: ov }) => {
                if *oc > 0 {
                    *val = if *count == 0 { *ov } else { *val && *ov };
                    *count += *oc;
                }
                Ok(())
            }
            (Self::BoolOr { count, val }, Self::BoolOr { count: oc, val: ov }) => {
                if *oc > 0 {
                    *val = if *count == 0 { *ov } else { *val || *ov };
                    *count += *oc;
                }
                Ok(())
            }
            (
                Self::Var {
                    kind: dk,
                    state: ds,
                },
                Self::Var {
                    kind: sk,
                    state: ss,
                },
            )
            | (
                Self::Stddev {
                    kind: dk,
                    state: ds,
                },
                Self::Stddev {
                    kind: sk,
                    state: ss,
                },
            ) if dk == sk => {
                ds.merge(ss);
                Ok(())
            }
            (Self::ArgExt(d), Self::ArgExt(s)) if d.dir == s.dir => {
                d.merge(s);
                Ok(())
            }
            _ => Err(SiftError::Invariant {
                msg: "cannot combine AggAcc of different kinds".to_owned(),
            }),
        }
    }

    /// Folds active rows of `col` into `self`, using `sift-simd::agg` vectorized
    /// reductions whenever applicable.
    pub fn fold_batch(&mut self, col: &ColVec<'_>, sel: &BatchSel) -> Result<(), SiftError> {
        if sel.is_empty() {
            return Ok(());
        }
        let n = usize::from(sel.n_raw.min(col.len));
        let (eff_mask, eff_count) = effective_valid_mask(col, sel, n);
        let mask_opt = if eff_count as usize == n {
            None
        } else {
            Some(eff_mask.words.as_slice())
        };

        match self {
            Self::Count { count, nan_count } => {
                *count += i64::from(eff_count);
                if let crate::vec::NanMask::Bitmap(w) = col.data.nan_mask() {
                    let mut nan_m = sel.mask;
                    nan_m.bitand_assign(&BitMask2048 { words: *w }, n as u16);
                    let nc = i64::from(nan_m.popcount_prefix(n as u16));
                    *nan_count += nc;
                    *count += nc;
                }
                Ok(())
            }
            Self::SumI64 {
                count,
                sum,
                nan_count,
            }
            | Self::SumI128 {
                count,
                sum,
                nan_count,
            } => fold_sum_int(
                col, sel, n, &eff_mask, mask_opt, eff_count, count, sum, nan_count,
            ),
            Self::SumWide(w) => fold_sum_wide(col, sel, w),
            Self::SumF64(fs) => fold_sum_f64(col, sel, n, mask_opt, eff_count, fs),
            Self::Avg(avg) => match avg {
                AvgAcc::Int {
                    count,
                    sum,
                    nan_count,
                } => fold_sum_int(
                    col, sel, n, &eff_mask, mask_opt, eff_count, count, sum, nan_count,
                ),
                AvgAcc::Wide(w) => fold_sum_wide(col, sel, w),
                AvgAcc::F64(fs) => fold_sum_f64(col, sel, n, mask_opt, eff_count, fs),
            },
            Self::Min(mm) | Self::Max(mm) => fold_minmax(col, sel, n, mask_opt, eff_count, mm),
            Self::BoolAnd { count, val } => {
                for r in sel.iter() {
                    if let Some(b) = col.int_at(usize::from(r)) {
                        let bv = b != 0;
                        *val = if *count == 0 { bv } else { *val && bv };
                        *count += 1;
                    }
                }
                Ok(())
            }
            Self::BoolOr { count, val } => {
                for r in sel.iter() {
                    if let Some(b) = col.int_at(usize::from(r)) {
                        let bv = b != 0;
                        *val = if *count == 0 { bv } else { *val || bv };
                        *count += 1;
                    }
                }
                Ok(())
            }
            Self::Var { state, .. } | Self::Stddev { state, .. } => {
                for r in sel.iter() {
                    if let Some(x) = col.f64_at(usize::from(r)) {
                        state.add(x);
                    }
                }
                Ok(())
            }
            Self::ArgExt(_) => Err(SiftError::InvalidParam {
                msg: "ArgExt requires two columns (val, cmp); call ArgExt::fold_batch directly"
                    .to_owned(),
            }),
        }
    }
}

fn effective_valid_mask(col: &ColVec<'_>, sel: &BatchSel, n: usize) -> (BitMask2048, u16) {
    let mut m = sel.mask;
    let n16 = n as u16;
    m.mask_tail(n16);
    if let Validity::Bitmap(v) = col.valid {
        let vm = BitMask2048 { words: *v };
        m.bitand_assign(&vm, n16);
    }
    let cnt = m.popcount_prefix(n16);
    (m, cnt)
}

#[allow(clippy::too_many_arguments)]
fn fold_sum_int(
    col: &ColVec<'_>,
    sel: &BatchSel,
    n: usize,
    eff_mask: &BitMask2048,
    mask_opt: Option<&[u64]>,
    eff_count: u16,
    count: &mut i64,
    sum: &mut i128,
    nan_count: &mut i64,
) -> Result<(), SiftError> {
    if col.data.nan_mask().is_present() {
        for r in sel.iter() {
            if col.nan_at(usize::from(r)) {
                *nan_count += 1;
            }
        }
    }
    match col.data {
        ColData::I64(vals) | ColData::Num64 { vals, .. } => {
            *sum = sum.wrapping_add(simd_agg::sum_i64(&vals[..n], mask_opt));
            *count += i64::from(eff_count);
            Ok(())
        }
        ColData::I32(vals) => {
            let mut s = 0i128;
            for r in eff_mask.iter_ones(n as u16) {
                s += i128::from(vals[usize::from(r)]);
            }
            *sum = sum.wrapping_add(s);
            *count += i64::from(eff_count);
            Ok(())
        }
        ColData::Num128 { vals, .. } => {
            let mut s = 0i128;
            for r in eff_mask.iter_ones(n as u16) {
                s = s.wrapping_add(vals[usize::from(r)]);
            }
            *sum = sum.wrapping_add(s);
            *count += i64::from(eff_count);
            Ok(())
        }
        _ => {
            for r in sel.iter() {
                let idx = usize::from(r);
                if col.nan_at(idx) {
                    *nan_count += 1;
                } else if let Some(x) = col.int_at(idx) {
                    *sum = sum.wrapping_add(i128::from(x));
                    *count += 1;
                } else if let Some(x) = col.i128_at(idx) {
                    *sum = sum.wrapping_add(x);
                    *count += 1;
                }
            }
            Ok(())
        }
    }
}

fn fold_sum_wide(col: &ColVec<'_>, sel: &BatchSel, w: &mut AccWide) -> Result<(), SiftError> {
    for r in sel.iter() {
        let idx = usize::from(r);
        if col.nan_at(idx) {
            w.add_nan();
            continue;
        }
        if !col.valid_at(idx) {
            continue;
        }
        match col.data {
            ColData::Num256 { vals, .. } => w.add_num256(&vals[idx])?,
            ColData::Num128 { vals, .. } => w.add_i128(vals[idx])?,
            ColData::Num64 { vals, .. } | ColData::I64(vals) => w.add_i64(vals[idx])?,
            ColData::I32(vals) => w.add_i64(i64::from(vals[idx]))?,
            _ => {
                if let Some(x) = col.int_at(idx) {
                    w.add_i64(x)?;
                } else if let Some(x) = col.i128_at(idx) {
                    w.add_i128(x)?;
                }
            }
        }
    }
    Ok(())
}

fn fold_sum_f64(
    col: &ColVec<'_>,
    sel: &BatchSel,
    n: usize,
    mask_opt: Option<&[u64]>,
    eff_count: u16,
    fs: &mut FloatSumAcc,
) -> Result<(), SiftError> {
    if let ColData::F64(vals) = col.data {
        return fs.fold_slice(&vals[..n], mask_opt, i64::from(eff_count));
    }
    for r in sel.iter() {
        if let Some(x) = col.f64_at(usize::from(r)) {
            fs.add(x)?;
        }
    }
    Ok(())
}

fn fold_minmax(
    col: &ColVec<'_>,
    sel: &BatchSel,
    n: usize,
    mask_opt: Option<&[u64]>,
    eff_count: u16,
    mm: &mut MinMaxAcc,
) -> Result<(), SiftError> {
    if col.data.nan_mask().is_present() {
        for r in sel.iter() {
            if col.nan_at(usize::from(r)) {
                mm.offer_numeric_nan();
            }
        }
    }
    match col.data {
        ColData::I64(vals) | ColData::Num64 { vals, .. } => {
            if let Some((lo, hi)) = simd_agg::minmax_i64(&vals[..n], mask_opt) {
                let best = if mm.is_min { lo } else { hi };
                let prev = mm.count;
                mm.offer_i64(best);
                mm.count = prev + i64::from(eff_count);
            }
            Ok(())
        }
        ColData::F64(vals) => {
            if let Some((lo, hi)) = simd_agg::minmax_f64(&vals[..n], mask_opt) {
                let best = if mm.is_min { lo } else { hi };
                let prev = mm.count;
                mm.offer_f64(best);
                mm.count = prev + i64::from(eff_count);
            }
            Ok(())
        }
        ColData::I32(vals) => {
            for r in sel.iter() {
                let idx = usize::from(r);
                if col.valid_at(idx) {
                    mm.offer_i64(i64::from(vals[idx]));
                }
            }
            Ok(())
        }
        ColData::Num128 { vals, .. } => {
            for r in sel.iter() {
                let idx = usize::from(r);
                if col.valid_at(idx) {
                    mm.offer_i128(vals[idx]);
                }
            }
            Ok(())
        }
        ColData::Str(_) | ColData::Dict32 { .. } => {
            let mut buf = [0u8; STRVIEW_INLINE_MAX];
            for r in sel.iter() {
                if let Some(s) = col.str_at(usize::from(r), &mut buf) {
                    mm.offer_bytes(s);
                }
            }
            Ok(())
        }
        _ => {
            let mut buf = [0u8; STRVIEW_INLINE_MAX];
            for r in sel.iter() {
                let idx = usize::from(r);
                if col.nan_at(idx) {
                    mm.offer_numeric_nan();
                } else if let Some(x) = col.int_at(idx) {
                    mm.offer_i64(x);
                } else if let Some(x) = col.f64_at(idx) {
                    mm.offer_f64(x);
                } else if let Some(x) = col.i128_at(idx) {
                    mm.offer_i128(x);
                } else if let Some(s) = col.str_at(idx, &mut buf) {
                    mm.offer_bytes(s);
                }
            }
            Ok(())
        }
    }
}
