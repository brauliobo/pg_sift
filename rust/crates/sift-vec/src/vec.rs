//! Typed columns of one slice of at most [`VEC_LEN`] rows.

use sift_host::SiftError;

pub use crate::str_view::{DictId, DictView, STRVIEW_INLINE_MAX, StrView};
pub use crate::types::{
    BitMask2048, ELEM_KIND_JNULL, Interval16, NanMask, Num256, PgDatum, PgTypeMeta, SEL_SLACK, Uuid16, VEC_ALIGN,
    VEC_LEN, VEC_PAD, VEC_WORDS, Validity, vec_word_count,
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VecTag {
    Bool,
    I32,
    I64,
    F64,
    Num64,
    Num128,
    Num256,
    Uuid,
    Interval,
    Str,
    Text,
    Dict32,
    Datum,
}

/// Text the scan produced itself: row `r` ends at `ends[r]` and starts where the row before it ends.
#[derive(Clone, Copy, Debug)]
pub struct TextRows<'a> {
    pub ends: &'a [u32],
    pub bytes: &'a [u8],
}

impl<'a> TextRows<'a> {
    #[inline]
    pub fn get(&self, row: usize) -> Option<&'a [u8]> {
        let start = if row == 0 { 0 } else { *self.ends.get(row - 1)? };
        self.bytes.get(start as usize..*self.ends.get(row)? as usize)
    }
}

/// The values of a column, one per row. A NULL row of `Dict32` holds the code `dict.len()`.
#[derive(Clone, Copy, Debug)]
pub enum ColData<'a> {
    Bool(&'a [u8]),
    I32(&'a [i32]),
    I64(&'a [i64]),
    F64(&'a [f64]),
    Num64 { vals: &'a [i64], scale: i16, nan: NanMask<'a> },
    Num128 { vals: &'a [i128], scale: i16, nan: NanMask<'a> },
    Num256 { vals: &'a [Num256], scale: i16, nan: NanMask<'a> },
    Uuid(&'a [Uuid16]),
    Interval(&'a [Interval16]),
    Str(&'a [StrView<'a>]),
    Text(TextRows<'a>),
    Dict32 { codes: &'a [u32], dict: DictView<'a> },
    Datum { vals: &'a [PgDatum], meta: PgTypeMeta },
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
            Self::Text(_) => VecTag::Text,
            Self::Dict32 { .. } => VecTag::Dict32,
            Self::Datum { .. } => VecTag::Datum,
        }
    }

    #[inline]
    pub const fn nan(&self) -> NanMask<'a> {
        match self {
            Self::Num64 { nan, .. } | Self::Num128 { nan, .. } | Self::Num256 { nan, .. } => *nan,
            _ => NanMask::None,
        }
    }

    #[inline]
    pub const fn scale(&self) -> i16 {
        match self {
            Self::Num64 { scale, .. } | Self::Num128 { scale, .. } | Self::Num256 { scale, .. } => *scale,
            _ => 0,
        }
    }

    /// The first `len` rows, `None` when a buffer holds fewer.
    fn first(self, len: usize) -> Option<Self> {
        Some(match self {
            Self::Bool(vals) => Self::Bool(vals.get(..len)?),
            Self::I32(vals) => Self::I32(vals.get(..len)?),
            Self::I64(vals) => Self::I64(vals.get(..len)?),
            Self::F64(vals) => Self::F64(vals.get(..len)?),
            Self::Num64 { vals, scale, nan } => Self::Num64 { vals: vals.get(..len)?, scale, nan: nan.first(len)? },
            Self::Num128 { vals, scale, nan } => Self::Num128 { vals: vals.get(..len)?, scale, nan: nan.first(len)? },
            Self::Num256 { vals, scale, nan } => Self::Num256 { vals: vals.get(..len)?, scale, nan: nan.first(len)? },
            Self::Uuid(vals) => Self::Uuid(vals.get(..len)?),
            Self::Interval(vals) => Self::Interval(vals.get(..len)?),
            Self::Str(vals) => Self::Str(vals.get(..len)?),
            Self::Text(TextRows { ends, bytes }) => Self::Text(TextRows { ends: ends.get(..len)?, bytes }),
            Self::Dict32 { codes, dict } => Self::Dict32 { codes: codes.get(..len)?, dict },
            Self::Datum { vals, meta } => Self::Datum { vals: vals.get(..len)?, meta },
        })
    }
}

/// A column of a slice: every buffer covers exactly its rows, so a loop over them needs no check per row.
#[derive(Clone, Copy, Debug)]
pub struct ColVec<'a> {
    data: ColData<'a>,
    valid: Validity<'a>,
    len: u16,
}

impl<'a> ColVec<'a> {
    /// Takes the first `len` rows of the buffers. Bitmap bits past `len` have no meaning.
    pub fn new(data: ColData<'a>, valid: Validity<'a>, len: usize) -> Result<Self, SiftError> {
        let rows = (len <= VEC_LEN).then(|| Some((data.first(len)?, valid.first(len)?))).flatten();
        let (data, valid) =
            rows.ok_or_else(|| SiftError::invariant(format!("a {:?} column does not hold {len} rows", data.tag())))?;
        Ok(Self { data, valid, len: len as u16 })
    }

    #[inline]
    pub const fn data(&self) -> &ColData<'a> {
        &self.data
    }

    #[inline]
    pub const fn valid(&self) -> Validity<'a> {
        self.valid
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn tag(&self) -> VecTag {
        self.data.tag()
    }

    /// An integer, boolean or scaled `numeric` value; `None` for NULL and for every other type.
    #[inline]
    pub fn int_at(&self, row: usize) -> Option<i64> {
        if !self.valid.is_valid(row) {
            return None;
        }
        match self.data {
            ColData::Bool(vals) => vals.get(row).map(|&v| i64::from(v != 0)),
            ColData::I32(vals) => vals.get(row).map(|&v| i64::from(v)),
            ColData::I64(vals) | ColData::Num64 { vals, .. } => vals.get(row).copied(),
            _ => None,
        }
    }

    /// A text value; `None` for NULL and for every other type.
    #[inline]
    pub fn text_at<'b>(&'b self, row: usize, inline: &'b mut [u8; STRVIEW_INLINE_MAX]) -> Option<&'b [u8]> {
        if !self.valid.is_valid(row) {
            return None;
        }
        match &self.data {
            ColData::Str(vals) => vals.get(row).map(|v| v.as_bytes_with(inline)),
            ColData::Text(rows) => rows.get(row),
            ColData::Dict32 { codes, dict } => codes.get(row).and_then(|&code| dict.get(code)),
            _ => None,
        }
    }
}
