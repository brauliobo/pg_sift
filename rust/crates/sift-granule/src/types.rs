//! Core `GRN2` granule wire headers and column descriptors.

use sift_codec::CcAlg;

use crate::{COLTAG_NONE, COLTAG_UNKNOWN};

/// Compression effort tier (`SiftCompressTier`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum CompressTier {
    HotSlab = 0,
    HotL0 = 1,
    #[default]
    WarmL1 = 2,
    ColdL2 = 3,
}

impl CompressTier {
    #[inline]
    pub const fn is_cold(self) -> bool {
        (self as u8) >= (Self::WarmL1 as u8)
    }
}

/// Column physical cell kind (`SiftCellKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColKind {
    Int = 0,
    F8 = 1,
    Str = 2,
}

/// Exact 16-byte chunk reference inside `SiftGranuleHeader` (`SiftChunkRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

/// Chunk-level encoder options (`SiftChunkOpts`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ChunkOpts {
    pub tier: CompressTier,
    pub alg: Option<CcAlg>,
    pub framed: bool,
    pub framed_large: bool,
}

/// Whether a JSONB key is present on a row (`sift_key_row_present`).
#[inline]
pub const fn key_row_present(isnull: bool, tag: u8) -> bool {
    !isnull || (tag != COLTAG_UNKNOWN && tag != COLTAG_NONE)
}
