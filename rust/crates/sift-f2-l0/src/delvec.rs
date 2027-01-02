//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails) with 100% Format 2.0–2.5 wire parity
//! matching `src/col/f2/del/delvec*.{h,c}`.

use sift_granule::GRANULE_ROWS;
use sift_host::SiftError;

use crate::wire::INVALID_XID;

pub const SIFT_DV_MAGIC: u32 = 0x4456_3230; // "DV20"
pub(crate) const SIFT_DV_VERSION_BASE: u16 = 1;
pub(crate) const SIFT_DV_VERSION_V2: u16 = 2;
pub const SIFT_DV_BITMAP_BYTES: usize = GRANULE_ROWS / 8; // 1024
pub use sift_abi::format::SIFT_DV_MASK_WORDS;

pub const SIFT_DV_HDR_SIZE: usize = 72;
pub const SIFT_DV_COV_SIZE: usize = 16;
pub const SIFT_DV_ENTRY_SIZE: usize = 24;

pub const SIFT_DV_FLAG_HAS_XMAX: u16 = 1 << 0;
pub const SIFT_DV_FLAG_DELTA_TAIL: u16 = 1 << 3;
pub(crate) const SIFT_DV_FLAG_HAS_COV: u16 = 1 << 5;

pub const SIFT_DV_DELTA_MAGIC: u16 = 0x4443; // "DC"
pub const SIFT_DV_DELTA_MAGIC32: u16 = 0x4434; // "D4"
pub(crate) const SIFT_DVG_RLE_MAX_UNIQ: usize = 32;

#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DvKind {
    Array16 = 1,
    Bitmap = 2,
    AllDead = 3,
}

/// Wire 72-byte `SiftDvHeaderData`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub ngranules: u32,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub xid_min: u64,
    pub xid_max: u64,
    pub ndead_total: u64,
    pub ndirty_granules: u32,
    pub stream_len: u32,
    pub nextents: u32,
    pub pad: u32,
}

impl DvHeader {
    #[inline]
    pub const fn is_v2(&self) -> bool {
        self.version == SIFT_DV_VERSION_V2 && (self.flags & SIFT_DV_FLAG_HAS_COV) != 0
    }

    #[inline]
    pub const fn version_ok(&self) -> bool {
        self.version == SIFT_DV_VERSION_BASE || self.is_v2()
    }
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode DvHeader, SIFT_DV_HDR_SIZE, {
    magic,
    version,
    flags,
    crc32c,
    ngranules,
    part_gen,
    dv_gen,
    xid_min,
    xid_max,
    ndead_total,
    ndirty_granules,
    stream_len,
    nextents,
    pad,
});

/// Wire 16-byte `SiftDvCoverage` (v2 dirty-granule coverage header).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvCoverage {
    pub nwords: u32,
    pub bitmap_crc: u32,
    pub entries_off: u32,
    pub coverage_flags: u32,
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode DvCoverage, SIFT_DV_COV_SIZE, {
    nwords,
    bitmap_crc,
    entries_off,
    coverage_flags,
});

/// Wire 8-byte `SiftDvXmaxEntry` (`xmax == 0` means settled / plain dead).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DvXmaxEntry {
    pub xmax: u32,
    pub cmax: u32,
}

impl DvXmaxEntry {
    pub const SETTLED: Self = Self { xmax: INVALID_XID, cmax: 0 };
}

pub(crate) fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift delvec: {msg}"))
}
