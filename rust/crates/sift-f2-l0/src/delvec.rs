//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails) with 100% Format 2.0–2.5 wire parity
//! matching `src/col/f2/del/delvec*.{h,c}`.

use sift_granule::GRANULE_ROWS;
use sift_host::SiftError;

use crate::wire::{INVALID_XID, put_u16, put_u32, put_u64, read_u16, read_u32, read_u64};

pub const SIFT_DV_MAGIC: u32 = 0x4456_3230; // "DV20"
pub(crate) const SIFT_DV_VERSION_BASE: u16 = 1;
pub(crate) const SIFT_DV_VERSION_V2: u16 = 2;
pub const SIFT_DV_BITMAP_BYTES: usize = GRANULE_ROWS / 8; // 1024
pub use sift_abi::format::SIFT_DV_MASK_WORDS;

pub const SIFT_DV_HDR_SIZE: usize = 72;
pub const SIFT_DV_COV_SIZE: usize = 16;
pub const SIFT_DV_ENTRY_SIZE: usize = 24;

pub const SIFT_DV_FLAG_ALL_SETTLED: u16 = 1 << 1;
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

    pub fn encode(&self, dst: &mut [u8]) {
        put_u32(dst, 0, self.magic);
        put_u16(dst, 4, self.version);
        put_u16(dst, 6, self.flags);
        put_u32(dst, 8, self.crc32c);
        put_u32(dst, 12, self.ngranules);
        put_u64(dst, 16, self.part_gen);
        put_u64(dst, 24, self.dv_gen);
        put_u64(dst, 32, self.xid_min);
        put_u64(dst, 40, self.xid_max);
        put_u64(dst, 48, self.ndead_total);
        put_u32(dst, 56, self.ndirty_granules);
        put_u32(dst, 60, self.stream_len);
        put_u32(dst, 64, self.nextents);
        put_u32(dst, 68, self.pad);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_DV_HDR_SIZE {
            return Err(corrupt("deletion vector header truncated"));
        }
        Ok(Self {
            magic: read_u32(buf, 0)?,
            version: read_u16(buf, 4)?,
            flags: read_u16(buf, 6)?,
            crc32c: read_u32(buf, 8)?,
            ngranules: read_u32(buf, 12)?,
            part_gen: read_u64(buf, 16)?,
            dv_gen: read_u64(buf, 24)?,
            xid_min: read_u64(buf, 32)?,
            xid_max: read_u64(buf, 40)?,
            ndead_total: read_u64(buf, 48)?,
            ndirty_granules: read_u32(buf, 56)?,
            stream_len: read_u32(buf, 60)?,
            nextents: read_u32(buf, 64)?,
            pad: read_u32(buf, 68)?,
        })
    }
}

/// Wire 16-byte `SiftDvCoverage` (v2 dirty-granule coverage header).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvCoverage {
    pub nwords: u32,
    pub bitmap_crc: u32,
    pub entries_off: u32,
    pub coverage_flags: u32,
}

impl DvCoverage {
    pub fn encode(&self, dst: &mut [u8]) {
        put_u32(dst, 0, self.nwords);
        put_u32(dst, 4, self.bitmap_crc);
        put_u32(dst, 8, self.entries_off);
        put_u32(dst, 12, self.coverage_flags);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_DV_COV_SIZE {
            return Err(corrupt("v2 deletion vector coverage header truncated"));
        }
        Ok(Self {
            nwords: read_u32(buf, 0)?,
            bitmap_crc: read_u32(buf, 4)?,
            entries_off: read_u32(buf, 8)?,
            coverage_flags: read_u32(buf, 12)?,
        })
    }
}

/// Wire 8-byte `SiftDvXmaxEntry` (`xmax == 0` means settled / plain dead).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct DvXmaxEntry {
    pub xmax: u32,
    pub cmax: u32,
}

impl DvXmaxEntry {
    pub const SETTLED: Self = Self {
        xmax: INVALID_XID,
        cmax: 0,
    };
}

pub(crate) fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift delvec: {msg}"))
}
