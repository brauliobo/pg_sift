//! Vectorized `COALESCE` evaluation over heterogeneous column and constant arguments.
//!
//! Mirrors `src/agg/expr/coal.c`, tracking a remaining-NULL bitmask and exiting
//! early as soon as every active row has received a non-NULL value.

use std::sync::Arc;

use sift_host::SiftError;
use sift_vec::{
    BatchSel, BitMask2048, ByteArena, ColData, ColVec, ConstVal, Num256, OffsetStrView,
    OwnedColData, OwnedColVec, STRVIEW_INLINE_MAX, VecTag,
};

/// One argument to vectorized [`eval_coalesce`]: either a borrowed column or a scalar constant.
#[derive(Clone, Copy, Debug)]
pub enum CoalesceArg<'a> {
    Col(ColVec<'a>),
    Const(ConstVal<'a>),
}

struct CoalesceState<'a> {
    args: &'a [CoalesceArg<'a>],
    bs: &'a BatchSel,
    rem: BitMask2048,
    valid: BitMask2048,
    nan: BitMask2048,
}

impl<'a> CoalesceState<'a> {
    fn new(args: &'a [CoalesceArg<'a>], bs: &'a BatchSel) -> Self {
        let mut rem = bs.mask;
        rem.mask_tail(bs.n_raw);
        Self {
            args,
            bs,
            rem,
            valid: BitMask2048::ZERO,
            nan: BitMask2048::ZERO,
        }
    }

    fn fill<T: Copy>(
        &mut self,
        init: T,
        from_col: impl Fn(&ColVec<'_>, usize) -> Option<T>,
        from_const: impl Fn(ConstVal<'_>) -> Option<(T, bool)>,
    ) -> (Box<[T]>, bool) {
        let mut vals = vec![init; usize::from(self.bs.n_raw)];
        let mut has_nan = false;
        for arg in self.args {
            if self.rem.is_empty() {
                break;
            }
            match arg {
                CoalesceArg::Const(c) => {
                    if let Some((v, is_nan)) = from_const(*c) {
                        for r in self.rem.iter_ones(self.bs.n_raw) {
                            let i = usize::from(r);
                            if is_nan {
                                self.nan.set(i);
                                has_nan = true;
                            } else {
                                vals[i] = v;
                                self.valid.set(i);
                            }
                        }
                        self.rem = BitMask2048::ZERO;
                    }
                }
                CoalesceArg::Col(col) => {
                    let mut filled = BitMask2048::ZERO;
                    for r in self.rem.iter_ones(self.bs.n_raw) {
                        let i = usize::from(r);
                        if col.nan_at(i) {
                            self.nan.set(i);
                            has_nan = true;
                            filled.set(i);
                        } else if col.valid_at(i)
                            && let Some(v) = from_col(col, i)
                        {
                            vals[i] = v;
                            self.valid.set(i);
                            filled.set(i);
                        }
                    }
                    self.rem.andnot_assign(&filled, self.bs.n_raw);
                }
            }
        }
        (vals.into_boxed_slice(), has_nan)
    }

    fn fill_col_only<T: Copy + Default>(
        &mut self,
        from_col: impl Fn(&ColVec<'_>, usize) -> Option<T>,
    ) -> Box<[T]> {
        self.fill(T::default(), from_col, |_| None).0
    }

    fn fill_str(&mut self) -> Result<OwnedColData, SiftError> {
        let mut arena = ByteArena::new();
        let mut views = vec![OffsetStrView::EMPTY; usize::from(self.bs.n_raw)];
        let mut tmp = [0u8; STRVIEW_INLINE_MAX];
        for arg in self.args {
            if self.rem.is_empty() {
                break;
            }
            match arg {
                CoalesceArg::Const(ConstVal::Str(s)) => {
                    let ov = OffsetStrView::intern(s, &mut arena)?;
                    for r in self.rem.iter_ones(self.bs.n_raw) {
                        views[usize::from(r)] = ov;
                        self.valid.set(usize::from(r));
                    }
                    self.rem = BitMask2048::ZERO;
                }
                CoalesceArg::Col(col) => {
                    let mut filled = BitMask2048::ZERO;
                    for r in self.rem.iter_ones(self.bs.n_raw) {
                        let i = usize::from(r);
                        if let Some(s) = col.str_at(i, &mut tmp) {
                            views[i] = OffsetStrView::intern(s, &mut arena)?;
                            self.valid.set(i);
                            filled.set(i);
                        }
                    }
                    self.rem.andnot_assign(&filled, self.bs.n_raw);
                }
                CoalesceArg::Const(_) => {}
            }
        }
        Ok(OwnedColData::Str {
            views: views.into_boxed_slice(),
            arena: Arc::new(arena),
        })
    }
}

/// Evaluates `COALESCE(args[0], args[1], ...)` over active rows of `bs` into an [`OwnedColVec`].
pub fn eval_coalesce(
    args: &[CoalesceArg<'_>],
    ty: VecTag,
    scale: i16,
    bs: &BatchSel,
) -> Result<OwnedColVec, SiftError> {
    let mut st = CoalesceState::new(args, bs);

    let data = match ty {
        VecTag::Bool => OwnedColData::Bool(
            st.fill(
                0u8,
                |c, i| c.int_at(i).map(|x| u8::from(x != 0)),
                |c| {
                    if let ConstVal::Bool(b) = c {
                        Some((u8::from(b), false))
                    } else {
                        None
                    }
                },
            )
            .0,
        ),
        VecTag::I32 => OwnedColData::I32(
            st.fill(
                0i32,
                |c, i| c.int_at(i).map(|x| x as i32),
                |c| {
                    if let ConstVal::I32(x) = c {
                        Some((x, false))
                    } else {
                        None
                    }
                },
            )
            .0,
        ),
        VecTag::I64 => OwnedColData::I64(
            st.fill(
                0i64,
                |c, i| c.int_at(i),
                |c| match c {
                    ConstVal::I64(x) => Some((x, false)),
                    ConstVal::I32(x) => Some((i64::from(x), false)),
                    _ => None,
                },
            )
            .0,
        ),
        VecTag::F64 => OwnedColData::F64(
            st.fill(
                0.0f64,
                |c, i| c.f64_at(i),
                |c| {
                    if let ConstVal::F64(x) = c {
                        Some((x, false))
                    } else {
                        None
                    }
                },
            )
            .0,
        ),
        VecTag::Num64 => {
            let (vals, has_nan) = st.fill(
                0i64,
                |c, i| c.int_at(i),
                |c| match c {
                    ConstVal::Num64 { val, is_nan, .. } => Some((val, is_nan)),
                    ConstVal::I64(val) => Some((val, false)),
                    _ => None,
                },
            );
            OwnedColData::Num64 {
                vals,
                scale,
                nan: has_nan.then(|| Box::new(st.nan)),
            }
        }
        VecTag::Num128 => {
            let (vals, has_nan) = st.fill(
                0i128,
                |c, i| c.i128_at(i).or_else(|| c.int_at(i).map(i128::from)),
                |c| match c {
                    ConstVal::Num128 { val, is_nan, .. } => Some((val, is_nan)),
                    ConstVal::Num64 { val, is_nan, .. } => Some((i128::from(val), is_nan)),
                    ConstVal::I64(val) => Some((i128::from(val), false)),
                    _ => None,
                },
            );
            OwnedColData::Num128 {
                vals,
                scale,
                nan: has_nan.then(|| Box::new(st.nan)),
            }
        }
        VecTag::Num256 => {
            let (vals, has_nan) = st.fill(
                Num256::ZERO,
                |c, i| match c.data {
                    ColData::Num256 { vals, .. } => Some(vals[i]),
                    ColData::Num128 { vals, .. } => Some(Num256::from_i128(vals[i])),
                    _ => c.int_at(i).map(Num256::from_i64),
                },
                |_| None,
            );
            OwnedColData::Num256 {
                vals,
                scale,
                nan: has_nan.then(|| Box::new(st.nan)),
            }
        }
        VecTag::Uuid => OwnedColData::Uuid(st.fill_col_only(|c, i| match c.data {
            ColData::Uuid(v) => Some(v[i]),
            _ => None,
        })),
        VecTag::Interval => OwnedColData::Interval(st.fill_col_only(|c, i| match c.data {
            ColData::Interval(v) => Some(v[i]),
            _ => None,
        })),
        VecTag::Str | VecTag::Dict32 => st.fill_str()?,
        VecTag::Datum => {
            let meta = args
                .iter()
                .find_map(|a| match a {
                    CoalesceArg::Col(ColVec {
                        data: ColData::Datum { meta, .. },
                        ..
                    }) => Some(*meta),
                    _ => None,
                })
                .unwrap_or_default();
            let vals = st.fill_col_only(|c, i| match c.data {
                ColData::Datum { vals, .. } => Some(vals[i]),
                _ => None,
            });
            OwnedColData::Datum { vals, meta }
        }
        VecTag::Const => OwnedColData::Const(sift_vec::OwnedConstVal::Null),
    };

    let all_valid = bs.all_active && st.valid.popcount_prefix(bs.n_raw) == bs.n_raw;
    Ok(OwnedColVec {
        data,
        valid: (!all_valid).then(|| Box::new(st.valid)),
        len: bs.n_raw,
    })
}
