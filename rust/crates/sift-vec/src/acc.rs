//! Unified columnar aggregate accumulators (`AggAcc`, `MinMaxAcc`, `AvgAcc`).
//!
//! Re-exports [`AccWide`], [`WelfordAcc`], [`FSumState`], [`NeumaierSum`], and [`FloatSumAcc`].

use sift_host::SiftError;

pub use crate::acc_wide::{AccWide, MomKind, WelfordAcc};
use crate::argext::{ArgDir, ArgExt};
use crate::float_ord::{NanOp, f8_takes};
pub use crate::fsum::{FloatSumAcc, FloatSumMode, RawAcc32};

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
    pub(crate) const fn new_int() -> Self {
        Self::Int {
            count: 0,
            sum: 0,
            nan_count: 0,
        }
    }

    pub const fn new_wide() -> Self {
        Self::Wide(AccWide::ZERO)
    }

    pub(crate) const fn new_f64(mode: FloatSumMode, is_float4: bool) -> Self {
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
}
