//! Columns the scan computes itself, in storage that is reused from slice to slice.

use sift_host::SiftError;

use crate::types::{Interval16, NanMask, Num256, PgDatum, PgTypeMeta, Uuid16, VEC_LEN, VEC_WORDS, Validity};
use crate::vec::{ColData, ColVec, TextRows, VecTag};

/// The values of a [`ColBuf`]. Text rows are appended in order: the bytes, then the end of the row.
#[derive(Clone, Debug)]
pub enum ColCells {
    Bool(Vec<u8>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    F64(Vec<f64>),
    Num64(Vec<i64>),
    Num128(Vec<i128>),
    Num256(Vec<Num256>),
    Uuid(Vec<Uuid16>),
    Interval(Vec<Interval16>),
    Text { ends: Vec<u32>, bytes: Vec<u8> },
    Datum(Vec<PgDatum>),
}

/// A writable column of one slice. It starts with no row NULL and no row NaN.
#[derive(Clone, Debug)]
pub struct ColBuf {
    cells: ColCells,
    scale: i16,
    meta: PgTypeMeta,
    nulls: bool,
    nans: bool,
    valid: [u64; VEC_WORDS],
    nan: [u64; VEC_WORDS],
}

impl ColBuf {
    /// `None` for the types whose values live elsewhere: borrowed strings and dictionary codes.
    pub fn new(tag: VecTag, scale: i16, meta: PgTypeMeta) -> Option<Self> {
        let cells = match tag {
            VecTag::Bool => ColCells::Bool(vec![0; VEC_LEN]),
            VecTag::I32 => ColCells::I32(vec![0; VEC_LEN]),
            VecTag::I64 => ColCells::I64(vec![0; VEC_LEN]),
            VecTag::F64 => ColCells::F64(vec![0.0; VEC_LEN]),
            VecTag::Num64 => ColCells::Num64(vec![0; VEC_LEN]),
            VecTag::Num128 => ColCells::Num128(vec![0; VEC_LEN]),
            VecTag::Num256 => ColCells::Num256(vec![Num256::default(); VEC_LEN]),
            VecTag::Uuid => ColCells::Uuid(vec![Uuid16::default(); VEC_LEN]),
            VecTag::Interval => ColCells::Interval(vec![Interval16::default(); VEC_LEN]),
            VecTag::Text => ColCells::Text { ends: Vec::with_capacity(VEC_LEN), bytes: Vec::new() },
            VecTag::Datum => ColCells::Datum(vec![PgDatum::default(); VEC_LEN]),
            VecTag::Str | VecTag::Dict32 => return None,
        };
        let valid = [u64::MAX; VEC_WORDS];
        Some(Self { cells, scale, meta, nulls: false, nans: false, valid, nan: [0; VEC_WORDS] })
    }

    /// Starts the next slice. Values stay as they are; text is emptied, since its rows are appended.
    pub fn reset(&mut self, scale: i16) {
        self.scale = scale;
        if core::mem::take(&mut self.nulls) {
            self.valid = [u64::MAX; VEC_WORDS];
        }
        if core::mem::take(&mut self.nans) {
            self.nan = [0; VEC_WORDS];
        }
        if let ColCells::Text { ends, bytes } = &mut self.cells {
            ends.clear();
            bytes.clear();
        }
    }

    #[inline]
    pub const fn cells(&mut self) -> &mut ColCells {
        &mut self.cells
    }

    #[inline]
    pub fn set_null(&mut self, row: usize) {
        self.nulls = true;
        self.valid[row >> 6] &= !(1 << (row & 63));
    }

    /// Marks a `numeric` row as NaN, which readers see as not valid as well.
    #[inline]
    pub fn set_nan(&mut self, row: usize) {
        self.set_null(row);
        self.nans = true;
        self.nan[row >> 6] |= 1 << (row & 63);
    }

    pub fn view(&self, len: usize) -> Result<ColVec<'_>, SiftError> {
        let scale = self.scale;
        let nan = if self.nans { NanMask::Bitmap(&self.nan) } else { NanMask::None };
        let valid = if self.nulls { Validity::Bitmap(&self.valid) } else { Validity::AllValid };
        let data = match &self.cells {
            ColCells::Bool(vals) => ColData::Bool(vals),
            ColCells::I32(vals) => ColData::I32(vals),
            ColCells::I64(vals) => ColData::I64(vals),
            ColCells::F64(vals) => ColData::F64(vals),
            ColCells::Num64(vals) => ColData::Num64 { vals, scale, nan },
            ColCells::Num128(vals) => ColData::Num128 { vals, scale, nan },
            ColCells::Num256(vals) => ColData::Num256 { vals, scale, nan },
            ColCells::Uuid(vals) => ColData::Uuid(vals),
            ColCells::Interval(vals) => ColData::Interval(vals),
            ColCells::Text { ends, bytes } => ColData::Text(TextRows { ends, bytes }),
            ColCells::Datum(vals) => ColData::Datum { vals, meta: self.meta },
        };
        ColVec::new(data, valid, len)
    }
}
