//! Exhaustive typed columnar vectors (`ColData<'a>`, `ColVec<'a>`) and owned
//! `Arc<ByteArena>`-backed buffers (`OwnedColData`, `OwnedColVec`).

use std::sync::Arc;

pub use crate::str_view::{ByteArena, OffsetStrView, STRVIEW_INLINE_MAX, StrView};
pub(crate) use crate::str_view::{DictView, OwnedDict};
pub(crate) use crate::types::NanMask;
pub use crate::types::{
    BitMask2048, ELEM_KIND_JNULL, Interval16, Num256, PgDatum, PgTypeMeta, SEL_SLACK, Uuid16,
    VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS, Validity, vec_word_count,
};

/// Constant scalar column value (`ColData::Const`).
#[derive(Clone, Copy, Debug)]
pub enum ConstVal<'a> {
    Null,
    Bool(bool),
    I32(i32),
    I64(i64),
    F64(f64),
    Num64 { val: i64, scale: i16, is_nan: bool },
    Num128 { val: i128, scale: i16, is_nan: bool },
    Str(&'a [u8]),
}

/// Owned constant scalar column value (`OwnedColData::Const`).
#[derive(Clone, Debug)]
pub enum OwnedConstVal {
    Null,
    Bool(bool),
    I32(i32),
    I64(i64),
    F64(f64),
    Num64 { val: i64, scale: i16, is_nan: bool },
    Num128 { val: i128, scale: i16, is_nan: bool },
    Str(Vec<u8>),
}

impl OwnedConstVal {
    #[inline]
    pub(crate) fn as_const_val(&self) -> ConstVal<'_> {
        match self {
            Self::Null => ConstVal::Null,
            Self::Bool(b) => ConstVal::Bool(*b),
            Self::I32(x) => ConstVal::I32(*x),
            Self::I64(x) => ConstVal::I64(*x),
            Self::F64(x) => ConstVal::F64(*x),
            Self::Num64 { val, scale, is_nan } => ConstVal::Num64 {
                val: *val,
                scale: *scale,
                is_nan: *is_nan,
            },
            Self::Num128 { val, scale, is_nan } => ConstVal::Num128 {
                val: *val,
                scale: *scale,
                is_nan: *is_nan,
            },
            Self::Str(s) => ConstVal::Str(s.as_slice()),
        }
    }
}

/// Physical element tag mirroring `SiftVecType` in `src/agg/vec.h`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VecTag {
    Bool = 0,
    I32 = 1,
    I64 = 2,
    F64 = 3,
    Num64 = 4,
    Num128 = 5,
    Num256 = 6,
    Uuid = 7,
    Interval = 8,
    Str = 9,
    Dict32 = 10,
    Datum = 11,
    Const = 12,
}

impl VecTag {
    /// Bytes per element matching `sift_vec_cell_size`.
    #[inline]
    pub const fn cell_size(self) -> usize {
        match self {
            Self::Bool => 1,
            Self::I32 | Self::Dict32 => 4,
            Self::I64 | Self::F64 | Self::Num64 | Self::Datum => 8,
            Self::Num128 | Self::Uuid | Self::Interval | Self::Str => 16,
            Self::Num256 => 32,
            Self::Const => 0,
        }
    }
}

/// Exhaustive borrowed typed column payload replacing untyped `SiftVec.data`.
#[derive(Clone, Copy, Debug)]
pub enum ColData<'a> {
    Bool(&'a [u8]),
    I32(&'a [i32]),
    I64(&'a [i64]),
    F64(&'a [f64]),
    Num64 {
        vals: &'a [i64],
        scale: i16,
        nan: NanMask<'a>,
    },
    Num128 {
        vals: &'a [i128],
        scale: i16,
        nan: NanMask<'a>,
    },
    Num256 {
        vals: &'a [Num256],
        scale: i16,
        nan: NanMask<'a>,
    },
    Uuid(&'a [Uuid16]),
    Interval(&'a [Interval16]),
    Str(&'a [StrView<'a>]),
    Dict32 {
        codes: &'a [u32],
        dict: DictView<'a>,
    },
    Datum {
        vals: &'a [PgDatum],
        meta: PgTypeMeta,
    },
    Const(ConstVal<'a>),
}

impl<'a> ColData<'a> {
    #[inline]
    pub const fn tag(&self) -> VecTag {
        match self {
            Self::Bool(_) => VecTag::Bool,
            Self::I32(_) => VecTag::I32,
            Self::I64(_) => VecTag::I64,
            Self::F64(_) => VecTag::F64,
            Self::Num64 { .. } => VecTag::Num64,
            Self::Num128 { .. } => VecTag::Num128,
            Self::Num256 { .. } => VecTag::Num256,
            Self::Uuid(_) => VecTag::Uuid,
            Self::Interval(_) => VecTag::Interval,
            Self::Str(_) => VecTag::Str,
            Self::Dict32 { .. } => VecTag::Dict32,
            Self::Datum { .. } => VecTag::Datum,
            Self::Const(_) => VecTag::Const,
        }
    }

    #[inline]
    pub const fn nan_mask(&self) -> NanMask<'a> {
        match self {
            Self::Num64 { nan, .. } | Self::Num128 { nan, .. } | Self::Num256 { nan, .. } => *nan,
            _ => NanMask::None,
        }
    }

    #[inline]
    pub const fn scale(&self) -> i16 {
        match self {
            Self::Num64 { scale, .. } | Self::Num128 { scale, .. } | Self::Num256 { scale, .. } => {
                *scale
            }
            Self::Const(ConstVal::Num64 { scale, .. } | ConstVal::Num128 { scale, .. }) => *scale,
            _ => 0,
        }
    }
}

/// Borrowed columnar vector of up to `VEC_LEN` rows (`SiftVec`).
#[derive(Clone, Copy, Debug)]
pub struct ColVec<'a> {
    pub data: ColData<'a>,
    pub valid: Validity<'a>,
    pub len: u16,
}

impl<'a> ColVec<'a> {
    #[inline]
    pub const fn new(data: ColData<'a>, valid: Validity<'a>, len: u16) -> Self {
        Self { data, valid, len }
    }

    #[inline]
    pub const fn tag(&self) -> VecTag {
        self.data.tag()
    }

    #[inline]
    pub fn valid_at(&self, row: usize) -> bool {
        if let ColData::Const(c) = self.data
            && matches!(
                c,
                ConstVal::Null
                    | ConstVal::Num64 { is_nan: true, .. }
                    | ConstVal::Num128 { is_nan: true, .. }
            )
        {
            return false;
        }
        self.valid.is_valid(row)
    }

    #[inline]
    pub fn nan_at(&self, row: usize) -> bool {
        if let ColData::Const(
            ConstVal::Num64 { is_nan: true, .. } | ConstVal::Num128 { is_nan: true, .. },
        ) = self.data
        {
            return self.valid.is_valid(row);
        }
        self.data.nan_mask().is_nan(row)
    }

    /// Reads an integer-class cell (`Bool`, `I32`, `I64`, `Num64`, `Const`) as `i64`.
    #[inline]
    pub fn int_at(&self, row: usize) -> Option<i64> {
        if !self.valid_at(row) {
            return None;
        }
        match self.data {
            ColData::Bool(v) => v.get(row).map(|&b| i64::from(b != 0)),
            ColData::I32(v) => v.get(row).map(|&x| i64::from(x)),
            ColData::I64(v) => v.get(row).copied(),
            ColData::Num64 { vals, .. } => vals.get(row).copied(),
            ColData::Const(ConstVal::Bool(b)) => Some(i64::from(b)),
            ColData::Const(ConstVal::I32(x)) => Some(i64::from(x)),
            ColData::Const(ConstVal::I64(x)) => Some(x),
            ColData::Const(ConstVal::Num64 {
                val, is_nan: false, ..
            }) => Some(val),
            _ => None,
        }
    }

    /// Reads a 128-bit numeric cell (`Num128` or `Const::Num128`).
    #[inline]
    pub fn i128_at(&self, row: usize) -> Option<i128> {
        if !self.valid_at(row) {
            return None;
        }
        match self.data {
            ColData::Num128 { vals, .. } => vals.get(row).copied(),
            ColData::Const(ConstVal::Num128 {
                val, is_nan: false, ..
            }) => Some(val),
            _ => None,
        }
    }

    /// Reads a `float8` cell (`F64` or `Const::F64`).
    #[inline]
    pub fn f64_at(&self, row: usize) -> Option<f64> {
        if !self.valid_at(row) {
            return None;
        }
        match self.data {
            ColData::F64(v) => v.get(row).copied(),
            ColData::Const(ConstVal::F64(x)) => Some(x),
            _ => None,
        }
    }

    /// Reads a string cell (`Str`, `Dict32`, or `Const::Str`) into a byte slice.
    #[inline]
    pub fn str_at<'b>(
        &'b self,
        row: usize,
        inline_buf: &'b mut [u8; STRVIEW_INLINE_MAX],
    ) -> Option<&'b [u8]> {
        if !self.valid_at(row) {
            return None;
        }
        match self.data {
            ColData::Str(views) => views.get(row).map(|sv| sv.as_bytes_with(inline_buf)),
            ColData::Dict32 { codes, dict } => codes.get(row).and_then(|&c| dict.get(c)),
            ColData::Const(ConstVal::Str(s)) => Some(s),
            _ => None,
        }
    }
}

/// Self-owning columnar payload for caches (`dim_cache`), spilled batches, and shared scans.
#[derive(Clone, Debug)]
pub enum OwnedColData {
    Bool(Box<[u8]>),
    I32(Box<[i32]>),
    I64(Box<[i64]>),
    F64(Box<[f64]>),
    Num64 {
        vals: Box<[i64]>,
        scale: i16,
        nan: Option<Box<BitMask2048>>,
    },
    Num128 {
        vals: Box<[i128]>,
        scale: i16,
        nan: Option<Box<BitMask2048>>,
    },
    Num256 {
        vals: Box<[Num256]>,
        scale: i16,
        nan: Option<Box<BitMask2048>>,
    },
    Uuid(Box<[Uuid16]>),
    Interval(Box<[Interval16]>),
    Str {
        views: Box<[OffsetStrView]>,
        arena: Arc<ByteArena>,
    },
    Dict32 {
        codes: Box<[u32]>,
        dict: Arc<OwnedDict>,
    },
    Datum {
        vals: Box<[PgDatum]>,
        meta: PgTypeMeta,
    },
    Const(OwnedConstVal),
}

/// Self-owning column buffer safe to share across arms and memory-context resets.
#[derive(Clone, Debug)]
pub struct OwnedColVec {
    pub data: OwnedColData,
    pub valid: Option<Box<BitMask2048>>,
    pub len: u16,
}

impl OwnedColVec {
    #[inline]
    pub const fn tag(&self) -> VecTag {
        match &self.data {
            OwnedColData::Bool(_) => VecTag::Bool,
            OwnedColData::I32(_) => VecTag::I32,
            OwnedColData::I64(_) => VecTag::I64,
            OwnedColData::F64(_) => VecTag::F64,
            OwnedColData::Num64 { .. } => VecTag::Num64,
            OwnedColData::Num128 { .. } => VecTag::Num128,
            OwnedColData::Num256 { .. } => VecTag::Num256,
            OwnedColData::Uuid(_) => VecTag::Uuid,
            OwnedColData::Interval(_) => VecTag::Interval,
            OwnedColData::Str { .. } => VecTag::Str,
            OwnedColData::Dict32 { .. } => VecTag::Dict32,
            OwnedColData::Datum { .. } => VecTag::Datum,
            OwnedColData::Const(_) => VecTag::Const,
        }
    }

    #[inline]
    pub(crate) fn validity(&self) -> Validity<'_> {
        match &self.valid {
            None => Validity::AllValid,
            Some(m) => Validity::Bitmap(&m.words),
        }
    }

    /// Borrows this column as a lifetime-checked `ColVec<'a>`.
    pub fn as_col_vec<'a>(&'a self, scratch_views: &'a mut Vec<StrView<'a>>) -> ColVec<'a> {
        if let Some(v) = self.try_as_col_vec() {
            return v;
        }
        let valid = self.validity();
        let data = match &self.data {
            OwnedColData::Str { views, arena } => {
                scratch_views.clear();
                scratch_views.reserve(views.len());
                for ov in views.iter() {
                    scratch_views.push(ov.as_str_view(arena));
                }
                ColData::Str(scratch_views.as_slice())
            }
            _ => unreachable!("handled by try_as_col_vec"),
        };
        ColVec {
            data,
            valid,
            len: self.len,
        }
    }

    /// Zero-scratch borrow for any non-`Str` column (`None` only for `OwnedColData::Str`).
    pub(crate) fn try_as_col_vec(&self) -> Option<ColVec<'_>> {
        let valid = self.validity();
        let data = match &self.data {
            OwnedColData::Bool(v) => ColData::Bool(v),
            OwnedColData::I32(v) => ColData::I32(v),
            OwnedColData::I64(v) => ColData::I64(v),
            OwnedColData::F64(v) => ColData::F64(v),
            OwnedColData::Num64 { vals, scale, nan } => ColData::Num64 {
                vals,
                scale: *scale,
                nan: nan
                    .as_deref()
                    .map_or(NanMask::None, |m| NanMask::Bitmap(&m.words)),
            },
            OwnedColData::Num128 { vals, scale, nan } => ColData::Num128 {
                vals,
                scale: *scale,
                nan: nan
                    .as_deref()
                    .map_or(NanMask::None, |m| NanMask::Bitmap(&m.words)),
            },
            OwnedColData::Num256 { vals, scale, nan } => ColData::Num256 {
                vals,
                scale: *scale,
                nan: nan
                    .as_deref()
                    .map_or(NanMask::None, |m| NanMask::Bitmap(&m.words)),
            },
            OwnedColData::Uuid(v) => ColData::Uuid(v),
            OwnedColData::Interval(v) => ColData::Interval(v),
            OwnedColData::Str { .. } => return None,
            OwnedColData::Dict32 { codes, dict } => ColData::Dict32 {
                codes,
                dict: dict.as_view(),
            },
            OwnedColData::Datum { vals, meta } => ColData::Datum { vals, meta: *meta },
            OwnedColData::Const(c) => ColData::Const(c.as_const_val()),
        };
        Some(ColVec {
            data,
            valid,
            len: self.len,
        })
    }
}
