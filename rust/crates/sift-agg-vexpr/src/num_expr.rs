//! Exact 1–3 affine-factor numeric product evaluation (`SVD_NUM_EXPR`) with
//! automatic `i64 -> i128 -> Num256` (192-bit) promotion and shared prefix reuse.
//!
//! Exact safe port of `src/agg/expr/num.c`.

use sift_host::SiftError;
use sift_vec::{BatchSel, BitMask2048, ColData, ColVec, Num256, OwnedColData, OwnedColVec};

use crate::arith::pow10_i64;

/// Maximum affine factors supported in one `NumExprSpec` (`SIFT_VN_MAX_FACTORS`).
pub const NUM_EXPR_MAX_FACTORS: usize = 3;
/// Maximum output decimal scale (`MAX_RESULT_SCALE`).
pub const NUM_EXPR_MAX_SCALE: i16 = 30;

/// One affine factor `k + m * col`, where `m = if neg { -10^p } else { 10^p }`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AffineFactor {
    pub col_idx: usize,
    pub col_scale: i16,
    /// Constant term scaled to `factor_scale`.
    pub k: i64,
    /// If `true`, factor is `k - 10^p * x`; otherwise `k + 10^p * x`.
    pub neg: bool,
    /// Power of 10 aligning `col` to `factor_scale` (`factor_scale - col_scale`).
    pub p: u8,
    /// Display scale of this factor.
    pub factor_scale: i16,
}

impl AffineFactor {
    /// Plain column factor `x` with scale `col_scale`.
    pub const fn col(col_idx: usize, col_scale: i16) -> Self {
        Self {
            col_idx,
            col_scale,
            k: 0,
            neg: false,
            p: 0,
            factor_scale: col_scale,
        }
    }

    /// Affine factor `const_val (+/-) col` where `const_val` has scale `const_scale`.
    pub fn affine(
        col_idx: usize,
        col_scale: i16,
        const_val: i64,
        const_scale: i16,
        neg_col: bool,
    ) -> Result<Self, SiftError> {
        let s = col_scale.max(const_scale);
        let p = u8::try_from(s - col_scale).map_err(|_| SiftError::Range {
            msg: "numeric factor scale shift out of range".to_owned(),
        })?;
        let c_shift = u32::try_from(s - const_scale).map_err(|_| SiftError::Range {
            msg: "numeric constant scale shift out of range".to_owned(),
        })?;
        let pow = pow10_i64(c_shift).ok_or_else(|| SiftError::Range {
            msg: "numeric constant scale shift exceeds 10^18".to_owned(),
        })?;
        let k = const_val.checked_mul(pow).ok_or_else(|| SiftError::Range {
            msg: "numeric affine constant overflows i64".to_owned(),
        })?;
        Ok(Self {
            col_idx,
            col_scale,
            k,
            neg: neg_col,
            p,
            factor_scale: s,
        })
    }

    #[inline]
    fn multiplier(&self) -> Result<i64, SiftError> {
        let base = pow10_i64(u32::from(self.p)).ok_or_else(|| SiftError::Range {
            msg: "numeric factor multiplier exceeds 10^18".to_owned(),
        })?;
        Ok(if self.neg { -base } else { base })
    }
}

/// Specification for an exact product of 1 to 3 affine numeric factors.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NumExprSpec {
    pub factors: Vec<AffineFactor>,
    pub result_scale: i16,
}

impl NumExprSpec {
    pub fn new(factors: Vec<AffineFactor>) -> Result<Self, SiftError> {
        if factors.is_empty() || factors.len() > NUM_EXPR_MAX_FACTORS {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "NumExprSpec requires 1..={NUM_EXPR_MAX_FACTORS} factors, got {}",
                    factors.len()
                ),
            });
        }
        let result_scale: i16 = factors.iter().map(|f| f.factor_scale).sum();
        if result_scale > NUM_EXPR_MAX_SCALE {
            return Err(SiftError::Range {
                msg: format!(
                    "NumExprSpec result scale {result_scale} exceeds {NUM_EXPR_MAX_SCALE}"
                ),
            });
        }
        Ok(Self {
            factors,
            result_scale,
        })
    }

    /// Returns `true` if `self` is a strict prefix of `other` (`sift_vn_prefix_of`),
    /// enabling `other` to multiply `self`'s precomputed vector by the trailing factors.
    pub fn is_prefix_of(&self, other: &Self) -> bool {
        self.factors.len() < other.factors.len()
            && self
                .factors
                .iter()
                .zip(other.factors.iter())
                .all(|(a, b)| a == b)
    }
}

struct PreparedFactor<'a> {
    col: &'a ColVec<'a>,
    k: i64,
    m: i64,
}

impl PreparedFactor<'_> {
    #[inline]
    fn eval_i64(&self, row: usize) -> Option<i64> {
        let x = self.col.int_at(row)?;
        let prod = self.m.checked_mul(x)?;
        prod.checked_add(self.k)
    }

    #[inline]
    fn eval_i128(&self, row: usize) -> Option<i128> {
        let x = self
            .col
            .int_at(row)
            .map(i128::from)
            .or_else(|| self.col.i128_at(row))?;
        let prod = i128::from(self.m).checked_mul(x)?;
        prod.checked_add(i128::from(self.k))
    }
}

/// Signed 192-bit magnitude `[l0, l1, l2]` (< 2^191).
#[derive(Clone, Copy)]
struct Mag192([u64; 3]);

impl Mag192 {
    #[inline]
    fn from_i128(v: i128) -> (bool, Self) {
        let neg = v < 0;
        let u = v.unsigned_abs();
        (neg, Self([u as u64, (u >> 64) as u64, 0]))
    }

    fn from_prefix(v: &ColVec<'_>, row: usize) -> Result<(bool, Self), SiftError> {
        match v.data {
            ColData::Num256 { vals, .. } => {
                let x = vals[row];
                if (x.0[2] as i64) >= 0 {
                    Ok((false, Self([x.0[0], x.0[1], x.0[2]])))
                } else {
                    let n = x.wrapping_neg();
                    Ok((true, Self([n.0[0], n.0[1], n.0[2]])))
                }
            }
            ColData::Num128 { vals, .. } => Ok(Self::from_i128(vals[row])),
            ColData::Num64 { vals, .. } | ColData::I64(vals) => {
                Ok(Self::from_i128(i128::from(vals[row])))
            }
            _ => Err(SiftError::InvalidParam {
                msg: format!("unsupported prefix vector tag {:?}", v.tag()),
            }),
        }
    }

    /// Multiplies `self` by unsigned 128-bit `f`; returns `false` if result >= 2^191.
    fn checked_mul_u128(&mut self, f: u128) -> bool {
        let fl = [f as u64, (f >> 64) as u64];
        let mut r = [0u64; 5];
        for i in 0..3 {
            let mut carry = 0u128;
            for j in 0..2 {
                let t = u128::from(self.0[i]) * u128::from(fl[j]) + u128::from(r[i + j]) + carry;
                r[i + j] = t as u64;
                carry = t >> 64;
            }
            r[i + 2] = carry as u64;
        }
        if r[3] != 0 || r[4] != 0 || (r[2] >> 63) != 0 {
            return false;
        }
        self.0 = [r[0], r[1], r[2]];
        true
    }

    fn to_num256(self, neg: bool) -> Num256 {
        let raw = Num256([self.0[0], self.0[1], self.0[2], 0]);
        if neg && (self.0[0] | self.0[1] | self.0[2]) != 0 {
            raw.wrapping_neg()
        } else {
            raw
        }
    }
}

/// Evaluates `spec` over `bs`, automatically promoting `Num64 -> Num128 -> Num256`
/// only when an active valid row overflows the narrower integer tier.
///
/// Propagates `NULL` over `NaN` (`NULL * NaN = NULL`; non-NULL `NaN * finite = NaN`).
pub fn eval_num_expr(
    spec: &NumExprSpec,
    cols: &[ColVec<'_>],
    prefix: Option<(&ColVec<'_>, usize)>,
    bs: &BatchSel,
) -> Result<OwnedColVec, SiftError> {
    let n = usize::from(bs.n_raw);
    let nprefix = prefix.map_or(0, |(_, k)| k);
    if nprefix >= spec.factors.len() {
        return Err(SiftError::InvalidParam {
            msg: "prefix factor count must be strictly less than spec factors".to_owned(),
        });
    }

    let mut prepared = Vec::with_capacity(spec.factors.len() - nprefix);
    for f in &spec.factors[nprefix..] {
        let col = cols.get(f.col_idx).ok_or_else(|| SiftError::InvalidParam {
            msg: format!("NumExprSpec factor column {} out of bounds", f.col_idx),
        })?;
        prepared.push(PreparedFactor {
            col,
            k: f.k,
            m: f.multiplier()?,
        });
    }

    let mut valid = BitMask2048::ZERO;
    let mut nan_mask = BitMask2048::ZERO;
    let mut has_nan = false;
    let mut all_valid = bs.all_active;

    for r in bs.iter() {
        let idx = usize::from(r);
        let mut is_null = false;
        let mut is_nan = false;

        if let Some((pre, _)) = prefix {
            if pre.nan_at(idx) {
                is_nan = true;
            } else if !pre.valid_at(idx) {
                is_null = true;
            }
        }
        for pf in &prepared {
            if pf.col.nan_at(idx) {
                is_nan = true;
            } else if !pf.col.valid_at(idx) {
                is_null = true;
                break;
            }
        }

        if is_null {
            all_valid = false;
        } else if is_nan {
            nan_mask.set(idx);
            has_nan = true;
            all_valid = false;
        } else {
            valid.set(idx);
        }
    }

    let valid_opt = if all_valid {
        None
    } else {
        Some(Box::new(valid))
    };
    let nan_opt = if has_nan {
        Some(Box::new(nan_mask))
    } else {
        None
    };

    let pre_allows_64 = prefix
        .is_none_or(|(p, _)| matches!(p.tag(), sift_vec::VecTag::Num64 | sift_vec::VecTag::I64));
    let pre_allows_128 = prefix.is_none_or(|(p, _)| {
        matches!(
            p.tag(),
            sift_vec::VecTag::Num64 | sift_vec::VecTag::I64 | sift_vec::VecTag::Num128
        )
    });

    if pre_allows_64 && let Some(v64) = try_eval_i64(&prepared, prefix.map(|(p, _)| p), &valid, n) {
        return Ok(OwnedColVec {
            data: OwnedColData::Num64 {
                vals: v64.into_boxed_slice(),
                scale: spec.result_scale,
                nan: nan_opt,
            },
            valid: valid_opt,
            len: bs.n_raw,
        });
    }

    if pre_allows_128
        && let Some(v128) = try_eval_i128(&prepared, prefix.map(|(p, _)| p), &valid, n)
    {
        return Ok(OwnedColVec {
            data: OwnedColData::Num128 {
                vals: v128.into_boxed_slice(),
                scale: spec.result_scale,
                nan: nan_opt,
            },
            valid: valid_opt,
            len: bs.n_raw,
        });
    }

    let v256 = eval_num256(&prepared, prefix.map(|(p, _)| p), &valid, n)?;
    Ok(OwnedColVec {
        data: OwnedColData::Num256 {
            vals: v256.into_boxed_slice(),
            scale: spec.result_scale,
            nan: nan_opt,
        },
        valid: valid_opt,
        len: bs.n_raw,
    })
}

fn try_eval_i64(
    factors: &[PreparedFactor<'_>],
    prefix: Option<&ColVec<'_>>,
    valid: &BitMask2048,
    n: usize,
) -> Option<Vec<i64>> {
    let mut out = vec![0i64; n];
    for r in valid.iter_ones(n as u16) {
        let idx = usize::from(r);
        let mut acc = match prefix {
            Some(p) => p.int_at(idx)?,
            None => factors[0].eval_i64(idx)?,
        };
        let start = usize::from(prefix.is_none());
        for pf in &factors[start..] {
            let x = pf.eval_i64(idx)?;
            acc = acc.checked_mul(x)?;
        }
        out[idx] = acc;
    }
    Some(out)
}

fn try_eval_i128(
    factors: &[PreparedFactor<'_>],
    prefix: Option<&ColVec<'_>>,
    valid: &BitMask2048,
    n: usize,
) -> Option<Vec<i128>> {
    let mut out = vec![0i128; n];
    for r in valid.iter_ones(n as u16) {
        let idx = usize::from(r);
        let mut acc = match prefix {
            Some(p) => p.i128_at(idx).or_else(|| p.int_at(idx).map(i128::from))?,
            None => factors[0].eval_i128(idx)?,
        };
        let start = usize::from(prefix.is_none());
        for pf in &factors[start..] {
            let x = pf.eval_i128(idx)?;
            acc = acc.checked_mul(x)?;
        }
        out[idx] = acc;
    }
    Some(out)
}

fn eval_num256(
    factors: &[PreparedFactor<'_>],
    prefix: Option<&ColVec<'_>>,
    valid: &BitMask2048,
    n: usize,
) -> Result<Vec<Num256>, SiftError> {
    let mut out = vec![Num256::ZERO; n];
    for r in valid.iter_ones(n as u16) {
        let idx = usize::from(r);
        let (mut neg, mut mag) = match prefix {
            Some(p) => Mag192::from_prefix(p, idx)?,
            None => {
                let x = factors[0].eval_i128(idx).ok_or_else(num_expr_range_err)?;
                Mag192::from_i128(x)
            }
        };
        let start = usize::from(prefix.is_none());
        for pf in &factors[start..] {
            let x = pf.eval_i128(idx).ok_or_else(num_expr_range_err)?;
            neg ^= x < 0;
            if !mag.checked_mul_u128(x.unsigned_abs()) {
                return Err(num_expr_range_err());
            }
        }
        out[idx] = mag.to_num256(neg);
    }
    Ok(out)
}

fn num_expr_range_err() -> SiftError {
    SiftError::Range {
        msg: "a numeric expression is out of the range the aggregate scan computes".to_owned(),
    }
}
