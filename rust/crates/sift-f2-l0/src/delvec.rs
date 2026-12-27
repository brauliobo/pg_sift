//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails) with 100% Format 2.0–2.5 wire parity
//! matching `src/col/f2/del/delvec*.{h,c}`.

use sift_granule::GRANULE_ROWS;
use sift_host::SiftError;

use crate::delvec_codec::{apply_delta_tail, check_stream, decode_granule, encode_dv};
use crate::wire::{
    INVALID_FULL_XID, INVALID_XID, XidOracle, fxid_is_valid, put_u16, put_u32, put_u64, read_u16,
    read_u32, read_u64,
};

pub use crate::delvec_codec::{append_delta_tail, check_v2_coverage, dv_base_crc};

pub const SIFT_DV_MAGIC: u32 = 0x4456_3230; // "DV20"
pub(crate) const SIFT_DV_VERSION_BASE: u16 = 1;
pub(crate) const SIFT_DV_VERSION_V2: u16 = 2;
pub(crate) const SIFT_DV_ARRAY_MAX: usize = 512;
pub const SIFT_DV_BITMAP_BYTES: usize = GRANULE_ROWS / 8; // 1024
pub use sift_abi::format::SIFT_DV_MASK_WORDS;

pub const SIFT_DV_HDR_SIZE: usize = 72;
pub const SIFT_DV_COV_SIZE: usize = 16;
pub const SIFT_DV_ENTRY_SIZE: usize = 24;
pub(crate) const SIFT_DV_XMAX_SIZE: usize = 8;

pub(crate) const SIFT_DV_FLAG_HAS_XMAX: u16 = 1 << 0;
pub const SIFT_DV_FLAG_ALL_SETTLED: u16 = 1 << 1;
pub(crate) const SIFT_DV_FLAG_SINGLE_XMAX: u16 = 1 << 2;
pub const SIFT_DV_FLAG_DELTA_TAIL: u16 = 1 << 3;
pub(crate) const SIFT_DV_FLAG_RLE_XMAX: u16 = 1 << 4;
pub(crate) const SIFT_DV_FLAG_HAS_COV: u16 = 1 << 5;

pub(crate) const SIFT_DVG_KIND_MASK: u16 = 0x00FF;
pub(crate) const SIFT_DVG_SINGLE_XMAX: u16 = 0x0100;
pub(crate) const SIFT_DVG_RLE_XMAX: u16 = 0x0200;
pub(crate) const SIFT_DVG_RLE_MAX_UNIQ: usize = 32;

pub const SIFT_DV_DELTA_MAGIC: u16 = 0x4443; // "DC"
pub const SIFT_DV_DELTA_MAGIC32: u16 = 0x4434; // "D4"
pub(crate) const SIFT_DV_DELTA_HDR_SIZE: usize = 16;
pub(crate) const SIFT_DV_DELTA_HDR32_SIZE: usize = 20;
pub(crate) const SIFT_DV_DELTA_MAX_MARKS: usize = 2048;
pub(crate) const SIFT_DV_DELTA_SETTLED: u16 = 1;

/// Container encoding for dead rows of a granule (`SiftDvKind`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum DvKind {
    Empty = 0,
    Array16 = 1,
    Bitmap = 2,
    AllDead = 3,
}

impl DvKind {
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0 => Some(Self::Empty),
            1 => Some(Self::Array16),
            2 => Some(Self::Bitmap),
            3 => Some(Self::AllDead),
            _ => None,
        }
    }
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

/// Wire 24-byte `SiftDvGranuleEntry`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DvGranuleEntry {
    pub granule_id: u32,
    pub kind: u16,
    pub ndead: u16,
    pub payload_off: u32,
    pub xmax_off: u32,
    pub xid_max: u64,
}

impl DvGranuleEntry {
    pub fn encode(&self, dst: &mut [u8]) {
        put_u32(dst, 0, self.granule_id);
        put_u16(dst, 4, self.kind);
        put_u16(dst, 6, self.ndead);
        put_u32(dst, 8, self.payload_off);
        put_u32(dst, 12, self.xmax_off);
        put_u64(dst, 16, self.xid_max);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < SIFT_DV_ENTRY_SIZE {
            return Err(corrupt("deletion vector granule entry truncated"));
        }
        Ok(Self {
            granule_id: read_u32(buf, 0)?,
            kind: read_u16(buf, 4)?,
            ndead: read_u16(buf, 6)?,
            payload_off: read_u32(buf, 8)?,
            xmax_off: read_u32(buf, 12)?,
            xid_max: read_u64(buf, 16)?,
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

/// One deletion mark `(granule, row, xmax, cmax)` (`SiftDvMark`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvMark {
    pub granule: u32,
    pub row: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// In-memory dead rows of one granule, ascending (`SiftDvGran`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub rows: Vec<u16>,
    pub xmax: Vec<DvXmaxEntry>,
    pub xid_max: u64,
}

impl DvGran {
    #[inline]
    pub fn ndead(&self) -> usize {
        self.rows.len()
    }

    /// Finds the deleter for `row` via binary search, returning `None` if alive.
    pub fn find(&self, row: u16) -> Option<DvXmaxEntry> {
        self.rows.binary_search(&row).ok().map(|i| self.xmax[i])
    }

    /// Merges `other` into `self` (both ascending); existing rows retain their first deleter
    /// (`sift_dvd_gran_union`).
    pub(crate) fn union_with(&mut self, other: &Self) {
        let mut nr = Vec::with_capacity(self.rows.len() + other.rows.len());
        let mut nx = Vec::with_capacity(self.rows.len() + other.rows.len());
        let (mut a, mut b) = (0usize, 0usize);
        while a < self.rows.len() || b < other.rows.len() {
            if b == other.rows.len() || (a < self.rows.len() && self.rows[a] <= other.rows[b]) {
                if b < other.rows.len() && self.rows[a] == other.rows[b] {
                    b += 1;
                }
                nr.push(self.rows[a]);
                nx.push(self.xmax[a]);
                a += 1;
            } else {
                nr.push(other.rows[b]);
                nx.push(other.xmax[b]);
                b += 1;
            }
        }
        self.rows = nr;
        self.xmax = nx;
        if fxid_is_valid(other.xid_max)
            && (!fxid_is_valid(self.xid_max) || other.xid_max > self.xid_max)
        {
            self.xid_max = other.xid_max;
        }
    }
}

/// Complete in-memory deletion vector (`SiftDv`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DelVec {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub stream_flags: u16,
    pub stream_xid_max: u64,
    pub gran: Vec<DvGran>,
}

impl DelVec {
    pub fn new(part_gen: u64, dv_gen: u64, ngranules: u32) -> Self {
        Self {
            part_gen,
            dv_gen,
            ngranules,
            stream_flags: SIFT_DV_FLAG_ALL_SETTLED,
            stream_xid_max: INVALID_FULL_XID,
            gran: Vec::new(),
        }
    }

    pub fn granule(&self, granule_id: u32) -> Option<&DvGran> {
        self.gran
            .binary_search_by_key(&granule_id, |g| g.granule_id)
            .ok()
            .map(|i| &self.gran[i])
    }

    /// Serializes as `DV20` v2 (with dirty-granule coverage bitmap, matching `sift_dvd_serialize`).
    pub fn encode_v2<O: XidOracle + ?Sized>(&self, oracle: &O) -> Result<Vec<u8>, SiftError> {
        encode_dv(self, oracle, true)
    }

    /// Decodes a `DV20` v1 or v2 stream (with optional delta tail), validating all CRCs and bounds.
    pub fn decode<O: XidOracle + ?Sized>(
        bytes: &[u8],
        part_gen: u64,
        dv_gen: u64,
        granule_rows: &[u16],
        oracle: &O,
    ) -> Result<Self, SiftError> {
        let (hdr, base_len, entries_off) = check_stream(bytes, part_gen, dv_gen)?;
        if usize::try_from(hdr.ngranules).unwrap_or(usize::MAX) != granule_rows.len() {
            return Err(corrupt("deletion vector granule count mismatch"));
        }
        let mut dv = Self {
            part_gen,
            dv_gen,
            ngranules: hdr.ngranules,
            stream_flags: hdr.flags,
            stream_xid_max: hdr.xid_max,
            gran: Vec::with_capacity(hdr.ndirty_granules as usize),
        };
        let mut prev_gid: Option<u32> = None;
        for i in 0..hdr.ndirty_granules as usize {
            let off = entries_off + i * SIFT_DV_ENTRY_SIZE;
            let entry = DvGranuleEntry::decode(&bytes[off..off + SIFT_DV_ENTRY_SIZE])?;
            let g = decode_granule(&entry, prev_gid, &hdr, bytes, base_len, granule_rows)?;
            prev_gid = Some(entry.granule_id);
            dv.gran.push(g);
        }
        if base_len < bytes.len() {
            apply_delta_tail(&mut dv, bytes, base_len, granule_rows, oracle)?;
        }
        Ok(dv)
    }
}

#[inline]
pub(crate) fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_data(format!("sift delvec: {msg}"))
}
