//! Extended per-group aggregate states: `TextArena`, `STRING_AGG`, `SAGG_COUNT_ROWS`,
//! Welford `STDDEV`/`VARIANCE`, `BOOL_OR`/`BOOL_AND`, `arg_min`/`arg_max`, and
//! unified [`GroupAggState`] folding, merging, and finalization.
//!
//! Mirrors `src/agg/group/ext.{h,c}` and `src/agg/group/out.c`.

use sift_host::SiftError;
use sift_vec::{
    AggAcc, ArgExtVal, AvgAcc, ColData, ColVec, MinMaxVal, STRVIEW_INLINE_MAX, VecTag,
    argext_cmp_key,
};

use crate::osa::OsaState;
use crate::spec::{AggCallSpec, AggKind, GroupVal};

/// Safe bump arena for text `MIN`/`MAX` and `STRING_AGG` payloads (`SiftTextArena`).
#[derive(Clone, Debug, Default)]
pub struct TextArena {
    buf: Vec<u8>,
}

impl TextArena {
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    #[inline]
    pub fn bytes_used(&self) -> usize {
        self.buf.len()
    }

    pub fn push(&mut self, bytes: &[u8]) -> Result<(u32, u32), SiftError> {
        let off = u32::try_from(self.buf.len())
            .map_err(|_| SiftError::limit("TextArena exceeded 4 GiB", "Spill groups to disk."))?;
        let len = u32::try_from(bytes.len()).map_err(|_| {
            SiftError::limit("Text value exceeded u32 length", "Reduce text length.")
        })?;
        self.buf.extend_from_slice(bytes);
        Ok((off, len))
    }

    #[inline]
    pub fn slice(&self, off: u32, len: u32) -> &[u8] {
        let s = off as usize;
        &self.buf[s..s + (len as usize)]
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

/// Per-group `STRING_AGG(text, delimiter)` accumulator.
#[derive(Clone, Debug)]
pub struct StringAggState {
    pub count: i64,
    pub delimiter: Vec<u8>,
    pub buf: Vec<u8>,
}

impl StringAggState {
    pub fn new(delimiter: Vec<u8>) -> Self {
        Self {
            count: 0,
            delimiter,
            buf: Vec::new(),
        }
    }

    pub fn offer(&mut self, val: &[u8], delim_override: Option<&[u8]>) {
        if self.count > 0 {
            let d = delim_override.unwrap_or(&self.delimiter);
            self.buf.extend_from_slice(d);
        }
        self.buf.extend_from_slice(val);
        self.count += 1;
    }

    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 {
            return;
        }
        if self.count > 0 {
            self.buf.extend_from_slice(&self.delimiter);
        }
        self.buf.extend_from_slice(&other.buf);
        self.count += other.count;
    }

    pub fn finalize(&self) -> GroupVal {
        if self.count == 0 {
            GroupVal::Null
        } else {
            GroupVal::Bytes(self.buf.clone())
        }
    }
}

/// Complete per-group accumulator state for one aggregate call.
#[derive(Clone, Debug)]
pub enum GroupAggState {
    /// Core numeric/float/boolean/minmax/welford/argext accumulator from `sift-vec`.
    Acc(AggAcc),
    /// `SAGG_COUNT_ROWS`: counts all active rows in the group (ignoring NULLs).
    CountRows(i64),
    /// `STRING_AGG(col, delim)`.
    StringAgg(StringAggState),
    /// `COUNT`/`SUM`/`AVG(DISTINCT)` placeholder (finalized by [`crate::dist_fold::DistFoldEngine`]).
    Distinct {
        slot_idx: usize,
        count: i64,
        sum_i128: i128,
        sum_f64: f64,
        nan_count: i64,
        populated: bool,
    },
    /// `GROUPING(k1, k2, ...)` bitmask constant for this grouping set.
    Grouping(i64),
    /// Ordered-set / hypothetical-set / T-Digest aggregate state.
    Osa(Box<OsaState>),
}

impl GroupAggState {
    /// Constructs an initialized empty state for `spec` and grouping-set `set_mask`.
    pub fn new(spec: &AggCallSpec, set_mask: u64, dist_slot: usize) -> Result<Self, SiftError> {
        let state = match spec.kind {
            AggKind::CountStar | AggKind::Count => Self::Acc(AggAcc::count()),
            AggKind::CountRows => Self::CountRows(0),
            AggKind::Sum => match spec.arg_type {
                VecTag::F64 => Self::Acc(AggAcc::sum_f64(spec.float_mode, spec.is_float4)),
                VecTag::Num256 => Self::Acc(AggAcc::sum_wide()),
                VecTag::Num128 => Self::Acc(AggAcc::sum_i128()),
                _ => Self::Acc(AggAcc::sum_i64()),
            },
            AggKind::Avg => match spec.arg_type {
                VecTag::F64 => Self::Acc(AggAcc::avg_f64(spec.float_mode, spec.is_float4)),
                VecTag::Num256 => Self::Acc(AggAcc::Avg(AvgAcc::new_wide())),
                _ => Self::Acc(AggAcc::avg_int()),
            },
            AggKind::Min => Self::Acc(AggAcc::min()),
            AggKind::Max => Self::Acc(AggAcc::max()),
            AggKind::BoolAnd => Self::Acc(AggAcc::bool_and()),
            AggKind::BoolOr => Self::Acc(AggAcc::bool_or()),
            AggKind::VarPop => Self::Acc(AggAcc::var_pop()),
            AggKind::VarSamp => Self::Acc(AggAcc::var_samp()),
            AggKind::StddevPop => Self::Acc(AggAcc::stddev_pop()),
            AggKind::StddevSamp => Self::Acc(AggAcc::stddev_samp()),
            AggKind::StringAgg => Self::StringAgg(StringAggState::new(
                spec.delimiter.clone().unwrap_or_default(),
            )),
            AggKind::ArgMin => Self::Acc(AggAcc::arg_min()),
            AggKind::ArgMax => Self::Acc(AggAcc::arg_max()),
            AggKind::CountDistinct | AggKind::SumDistinct | AggKind::AvgDistinct => {
                Self::Distinct {
                    slot_idx: dist_slot,
                    count: 0,
                    sum_i128: 0,
                    sum_f64: 0.0,
                    nan_count: 0,
                    populated: false,
                }
            }
            AggKind::Grouping => {
                let mut bits = 0i64;
                for &key_idx in &spec.grouping_cols {
                    bits <<= 1;
                    if key_idx >= 64 || ((set_mask >> key_idx) & 1) == 0 {
                        bits |= 1;
                    }
                }
                Self::Grouping(bits)
            }
            kind if kind.is_osa() => Self::Osa(Box::new(OsaState::from_spec(spec)?)),
            _ => Self::Acc(AggAcc::count()),
        };
        Ok(state)
    }

    /// Folds a single active row `row` from `cols` into `self`.
    pub fn fold_row(
        &mut self,
        spec: &AggCallSpec,
        cols: &[ColVec<'_>],
        row: usize,
        text_arena: &mut TextArena,
    ) -> Result<(), SiftError> {
        match self {
            Self::CountRows(c) => {
                *c += 1;
                Ok(())
            }
            Self::Grouping(_) | Self::Distinct { .. } => Ok(()),
            Self::StringAgg(sa) => {
                let Some(col_idx) = spec.arg_col else {
                    return Ok(());
                };
                let mut tmp = [0u8; STRVIEW_INLINE_MAX];
                let mut tmp2 = [0u8; STRVIEW_INLINE_MAX];
                if let Some(s) = cols[col_idx].str_at(row, &mut tmp) {
                    let delim = spec.arg2_col.and_then(|c2| cols[c2].str_at(row, &mut tmp2));
                    sa.offer(s, delim);
                    let _ = text_arena.push(s)?;
                }
                Ok(())
            }
            Self::Osa(osa) => {
                if let Some(col_idx) = spec.arg_col {
                    let val = col_val_at(&cols[col_idx], row);
                    osa.offer(val);
                }
                Ok(())
            }
            Self::Acc(acc) => fold_agg_acc_row(acc, spec, cols, row, text_arena),
        }
    }

    /// Merges another partial [`GroupAggState`] of the same spec into `self`.
    pub fn merge(&mut self, other: &Self) -> Result<(), SiftError> {
        match (self, other) {
            (Self::Acc(d), Self::Acc(s)) => d.combine(s),
            (Self::CountRows(d), Self::CountRows(s)) => {
                *d += *s;
                Ok(())
            }
            (Self::StringAgg(d), Self::StringAgg(s)) => {
                d.merge(s);
                Ok(())
            }
            (
                Self::Distinct {
                    count: dc,
                    sum_i128: dsi,
                    sum_f64: dsf,
                    nan_count: dn,
                    populated: dp,
                    ..
                },
                Self::Distinct {
                    count: sc,
                    sum_i128: ssi,
                    sum_f64: ssf,
                    nan_count: sn,
                    populated: sp,
                    ..
                },
            ) => {
                *dc += *sc;
                *dsi = dsi.wrapping_add(*ssi);
                *dsf += *ssf;
                *dn += *sn;
                *dp |= *sp;
                Ok(())
            }
            (Self::Grouping(_), Self::Grouping(_)) => Ok(()),
            (Self::Osa(d), Self::Osa(s)) => d.merge(s),
            _ => Err(SiftError::Invariant {
                msg: "cannot merge mismatched GroupAggState variants".to_owned(),
            }),
        }
    }

    /// Produces the finalized PostgreSQL-compatible [`GroupVal`] for `spec`.
    pub fn finalize(&mut self, spec: &AggCallSpec) -> Result<GroupVal, SiftError> {
        match self {
            Self::CountRows(c) => Ok(GroupVal::I64(*c)),
            Self::Grouping(bits) => Ok(GroupVal::I64(*bits)),
            Self::StringAgg(sa) => Ok(sa.finalize()),
            Self::Osa(osa) => Ok(osa.finalize()),
            Self::Distinct {
                count,
                sum_i128,
                sum_f64,
                nan_count,
                ..
            } => match spec.kind {
                AggKind::SumDistinct => {
                    if *count == 0 {
                        Ok(GroupVal::Null)
                    } else if *nan_count > 0 {
                        Ok(if spec.arg_type == VecTag::F64 {
                            GroupVal::F64(f64::NAN)
                        } else {
                            GroupVal::Nan
                        })
                    } else if spec.arg_type == VecTag::F64 {
                        Ok(GroupVal::F64(*sum_f64))
                    } else if spec.scale > 0
                        || matches!(spec.arg_type, VecTag::Num64 | VecTag::Num128)
                    {
                        Ok(GroupVal::I128 {
                            val: *sum_i128,
                            scale: spec.scale,
                        })
                    } else {
                        Ok(GroupVal::I64(*sum_i128 as i64))
                    }
                }
                AggKind::AvgDistinct => {
                    if *count == 0 {
                        Ok(GroupVal::Null)
                    } else if *nan_count > 0 {
                        Ok(GroupVal::F64(f64::NAN))
                    } else if spec.arg_type == VecTag::F64 {
                        Ok(GroupVal::F64(*sum_f64 / (*count as f64)))
                    } else {
                        let scale_div = 10f64.powi(i32::from(spec.scale));
                        Ok(GroupVal::F64(
                            (*sum_i128 as f64) / scale_div / (*count as f64),
                        ))
                    }
                }
                _ => Ok(GroupVal::I64(*count)),
            },
            Self::Acc(acc) => finalize_agg_acc(acc, spec),
        }
    }
}

/// Extracts a typed [`GroupVal`] from `col` at `row`.
pub(crate) fn col_val_at(col: &ColVec<'_>, row: usize) -> GroupVal {
    if col.nan_at(row) {
        return GroupVal::Nan;
    }
    if !col.valid_at(row) {
        return GroupVal::Null;
    }
    match col.data {
        ColData::Bool(v) => GroupVal::Bool(v[row] != 0),
        ColData::I32(v) => GroupVal::I32(v[row]),
        ColData::I64(v) => GroupVal::I64(v[row]),
        ColData::F64(v) => GroupVal::F64(v[row]),
        ColData::Num64 { vals, scale, .. } => GroupVal::I128 {
            val: i128::from(vals[row]),
            scale,
        },
        ColData::Num128 { vals, scale, .. } => GroupVal::I128 {
            val: vals[row],
            scale,
        },
        ColData::Num256 { vals, scale, .. } => GroupVal::Num256 {
            val: vals[row],
            scale,
        },
        ColData::Uuid(v) => GroupVal::Uuid(v[row]),
        ColData::Interval(v) => GroupVal::Interval(v[row]),
        ColData::Str(_) | ColData::Dict32 { .. } => {
            let mut tmp = [0u8; STRVIEW_INLINE_MAX];
            col.str_at(row, &mut tmp)
                .map_or(GroupVal::Null, |b| GroupVal::Bytes(b.to_vec()))
        }
        ColData::Datum { vals, .. } => GroupVal::Datum(vals[row]),
        ColData::Const(c) => match c {
            sift_vec::ConstVal::Null => GroupVal::Null,
            sift_vec::ConstVal::Bool(b) => GroupVal::Bool(b),
            sift_vec::ConstVal::I32(x) => GroupVal::I32(x),
            sift_vec::ConstVal::I64(x) => GroupVal::I64(x),
            sift_vec::ConstVal::F64(x) => GroupVal::F64(x),
            sift_vec::ConstVal::Num64 { val, scale, is_nan } => {
                if is_nan {
                    GroupVal::Nan
                } else {
                    GroupVal::I128 {
                        val: i128::from(val),
                        scale,
                    }
                }
            }
            sift_vec::ConstVal::Num128 { val, scale, is_nan } => {
                if is_nan {
                    GroupVal::Nan
                } else {
                    GroupVal::I128 { val, scale }
                }
            }
            sift_vec::ConstVal::Str(s) => GroupVal::Bytes(s.to_vec()),
        },
    }
}

fn fold_agg_acc_row(
    acc: &mut AggAcc,
    spec: &AggCallSpec,
    cols: &[ColVec<'_>],
    row: usize,
    text_arena: &mut TextArena,
) -> Result<(), SiftError> {
    if spec.kind == AggKind::CountStar {
        if let AggAcc::Count { count, .. } = acc {
            *count += 1;
        }
        return Ok(());
    }
    let Some(col_idx) = spec.arg_col else {
        return Ok(());
    };
    let col = &cols[col_idx];

    match acc {
        AggAcc::Count { count, nan_count } => {
            if col.nan_at(row) {
                *nan_count += 1;
                *count += 1;
            } else if col.valid_at(row) {
                *count += 1;
            }
        }
        AggAcc::SumI64 {
            count,
            sum,
            nan_count,
        }
        | AggAcc::SumI128 {
            count,
            sum,
            nan_count,
        }
        | AggAcc::Avg(AvgAcc::Int {
            count,
            sum,
            nan_count,
        }) => {
            if col.nan_at(row) {
                *nan_count += 1;
            } else if let Some(x) = col.int_at(row) {
                *sum = sum.wrapping_add(i128::from(x));
                *count += 1;
            } else if let Some(x) = col.i128_at(row) {
                *sum = sum.wrapping_add(x);
                *count += 1;
            }
        }
        AggAcc::SumWide(w) | AggAcc::Avg(AvgAcc::Wide(w)) => {
            if col.nan_at(row) {
                w.add_nan();
            } else if col.valid_at(row) {
                match col.data {
                    ColData::Num256 { vals, .. } => w.add_num256(&vals[row])?,
                    ColData::Num128 { vals, .. } => w.add_i128(vals[row])?,
                    _ => {
                        if let Some(x) = col.int_at(row) {
                            w.add_i64(x)?;
                        }
                    }
                }
            }
        }
        AggAcc::SumF64(fs) | AggAcc::Avg(AvgAcc::F64(fs)) => {
            if let Some(x) = col.f64_at(row) {
                fs.add(x)?;
            } else if let Some(x) = col.int_at(row) {
                fs.add(x as f64)?;
            }
        }
        AggAcc::Min(mm) | AggAcc::Max(mm) => {
            if col.nan_at(row) {
                mm.offer_numeric_nan();
            } else if col.valid_at(row) {
                match col.data {
                    ColData::F64(v) => mm.offer_f64(v[row]),
                    ColData::Num128 { vals, .. } => mm.offer_i128(vals[row]),
                    ColData::Str(_) | ColData::Dict32 { .. } => {
                        let mut tmp = [0u8; STRVIEW_INLINE_MAX];
                        if let Some(s) = col.str_at(row, &mut tmp) {
                            mm.offer_bytes(s);
                            let _ = text_arena.push(s)?;
                        }
                    }
                    _ => {
                        if let Some(x) = col.int_at(row) {
                            mm.offer_i64(x);
                        }
                    }
                }
            }
        }
        AggAcc::BoolAnd { count, val } => {
            if let Some(x) = col.int_at(row) {
                let bv = x != 0;
                *val = if *count == 0 { bv } else { *val && bv };
                *count += 1;
            }
        }
        AggAcc::BoolOr { count, val } => {
            if let Some(x) = col.int_at(row) {
                let bv = x != 0;
                *val = if *count == 0 { bv } else { *val || bv };
                *count += 1;
            }
        }
        AggAcc::Var { state, .. } | AggAcc::Stddev { state, .. } => {
            if let Some(x) = col.f64_at(row) {
                state.add(x);
            } else if let Some(x) = col.int_at(row) {
                state.add(x as f64);
            }
        }
        AggAcc::ArgExt(ae) => {
            let Some(cmp_idx) = spec.arg2_col else {
                return Ok(());
            };
            let cmp_col = &cols[cmp_idx];
            let Some(cmp_key) = argext_cmp_key(cmp_col, row) else {
                return Ok(());
            };
            let val = if !col.valid_at(row) {
                ArgExtVal::Null
            } else if let Some(x) = col.int_at(row) {
                ArgExtVal::Int(x)
            } else if let Some(x) = col.f64_at(row) {
                ArgExtVal::Float(x)
            } else {
                let mut tmp = [0u8; STRVIEW_INLINE_MAX];
                col.str_at(row, &mut tmp)
                    .map_or(ArgExtVal::Null, |b| ArgExtVal::Bytes(b.to_vec()))
            };
            ae.offer(cmp_key, val);
        }
    }
    Ok(())
}

fn finalize_agg_acc(acc: &AggAcc, spec: &AggCallSpec) -> Result<GroupVal, SiftError> {
    match acc {
        AggAcc::Count { count, .. } => Ok(GroupVal::I64(*count)),
        AggAcc::SumI64 {
            count,
            sum,
            nan_count,
        }
        | AggAcc::SumI128 {
            count,
            sum,
            nan_count,
        } => {
            if *nan_count > 0 {
                Ok(GroupVal::Nan)
            } else if *count == 0 {
                Ok(GroupVal::Null)
            } else if spec.scale > 0 || matches!(spec.arg_type, VecTag::Num64 | VecTag::Num128) {
                Ok(GroupVal::I128 {
                    val: *sum,
                    scale: spec.scale,
                })
            } else if let Ok(v64) = i64::try_from(*sum) {
                Ok(GroupVal::I64(v64))
            } else {
                Ok(GroupVal::I128 {
                    val: *sum,
                    scale: 0,
                })
            }
        }
        AggAcc::SumWide(w) => {
            if w.is_nan() {
                Ok(GroupVal::Nan)
            } else if w.count == 0 {
                Ok(GroupVal::Null)
            } else {
                Ok(GroupVal::Num256 {
                    val: sift_vec::Num256::from_i192(w.l0, w.l1, w.l2),
                    scale: spec.scale,
                })
            }
        }
        AggAcc::SumF64(fs) => Ok(fs.value()?.map_or(GroupVal::Null, GroupVal::F64)),
        AggAcc::Avg(avg) => Ok(avg.finalize_f64()?.map_or(GroupVal::Null, |v| {
            let scaled = if spec.scale > 0 && !v.is_nan() {
                v / 10f64.powi(i32::from(spec.scale))
            } else {
                v
            };
            GroupVal::F64(scaled)
        })),
        AggAcc::Min(mm) | AggAcc::Max(mm) => {
            if mm.numeric_result_is_nan() {
                return Ok(GroupVal::Nan);
            }
            match &mm.val {
                None => Ok(GroupVal::Null),
                Some(MinMaxVal::I64(v)) => {
                    if spec.scale > 0 {
                        Ok(GroupVal::I128 {
                            val: i128::from(*v),
                            scale: spec.scale,
                        })
                    } else if spec.arg_type == VecTag::I32 {
                        Ok(GroupVal::I32(*v as i32))
                    } else {
                        Ok(GroupVal::I64(*v))
                    }
                }
                Some(MinMaxVal::I128(v)) => Ok(GroupVal::I128 {
                    val: *v,
                    scale: spec.scale,
                }),
                Some(MinMaxVal::F64(v)) => Ok(GroupVal::F64(*v)),
                Some(MinMaxVal::Bytes(b)) => Ok(GroupVal::Bytes(b.clone())),
            }
        }
        AggAcc::BoolAnd { count, val } | AggAcc::BoolOr { count, val } => {
            if *count == 0 {
                Ok(GroupVal::Null)
            } else {
                Ok(GroupVal::Bool(*val))
            }
        }
        AggAcc::Var { kind, state } | AggAcc::Stddev { kind, state } => {
            Ok(state.finalize(*kind)?.map_or(GroupVal::Null, GroupVal::F64))
        }
        AggAcc::ArgExt(ae) => Ok(match &ae.best_val {
            ArgExtVal::Null => GroupVal::Null,
            ArgExtVal::Bool(b) => GroupVal::Bool(*b),
            ArgExtVal::Int(v) => GroupVal::I64(*v),
            ArgExtVal::Float(v) => GroupVal::F64(*v),
            ArgExtVal::Bytes(b) => GroupVal::Bytes(b.clone()),
        }),
    }
}
