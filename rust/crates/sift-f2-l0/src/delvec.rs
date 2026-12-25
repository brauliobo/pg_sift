//! CoW Deletion Vectors (`DV20` ver 1/2 + Delta Tails) with 100% Format 2.0–2.5 wire parity
//! matching `src/col/f2/del/delvec*.{h,c}`.

use std::collections::BTreeMap;

use sift_granule::GRANULE_ROWS;
use sift_host::SiftError;

use crate::delvec_codec::{apply_delta_tail, check_stream, decode_granule, encode_dv};
use crate::wire::{
    INVALID_FULL_XID, INVALID_XID, MvccSnapshot, XidOracle, fxid_is_valid, put_u16, put_u32,
    put_u64, read_u16, read_u32, read_u64, xid_is_valid,
};

pub use crate::delvec_codec::{
    append_delta_tail, check_stream as dv_check_stream, check_v2_coverage, dv_base_crc,
    fold_delta_tail, v2_coverage_granule_dirty,
};

pub const SIFT_DV_MAGIC: u32 = 0x4456_3230; // "DV20"
pub const SIFT_DV_VERSION_BASE: u16 = 1;
pub const SIFT_DV_VERSION_V2: u16 = 2;
pub const SIFT_DV_ARRAY_MAX: usize = 512;
pub const SIFT_DV_BITMAP_BYTES: usize = GRANULE_ROWS / 8; // 1024
pub use sift_abi::format::SIFT_DV_MASK_WORDS;

pub const SIFT_DV_HDR_SIZE: usize = 72;
pub const SIFT_DV_COV_SIZE: usize = 16;
pub const SIFT_DV_ENTRY_SIZE: usize = 24;
pub const SIFT_DV_XMAX_SIZE: usize = 8;

pub const SIFT_DV_FLAG_HAS_XMAX: u16 = 1 << 0;
pub const SIFT_DV_FLAG_ALL_SETTLED: u16 = 1 << 1;
pub const SIFT_DV_FLAG_SINGLE_XMAX: u16 = 1 << 2;
pub const SIFT_DV_FLAG_DELTA_TAIL: u16 = 1 << 3;
pub const SIFT_DV_FLAG_RLE_XMAX: u16 = 1 << 4;
pub const SIFT_DV_FLAG_HAS_COV: u16 = 1 << 5;

pub const SIFT_DVG_KIND_MASK: u16 = 0x00FF;
pub const SIFT_DVG_SINGLE_XMAX: u16 = 0x0100;
pub const SIFT_DVG_RLE_XMAX: u16 = 0x0200;
pub const SIFT_DVG_RLE_MAX_UNIQ: usize = 32;

pub const SIFT_DV_DELTA_MAGIC: u16 = 0x4443; // "DC"
pub const SIFT_DV_DELTA_MAGIC32: u16 = 0x4434; // "D4"
pub const SIFT_DV_DELTA_HDR_SIZE: usize = 16;
pub const SIFT_DV_DELTA_HDR32_SIZE: usize = 20;
pub const SIFT_DV_DELTA_MAX_MARKS: usize = 2048;
pub const SIFT_DV_DELTA_SETTLED: u16 = 1;

/// Container encoding for dead rows of a granule (`SiftDvKind`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DvKind {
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
pub struct DvGranuleEntry {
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

    #[inline]
    pub const fn is_settled(self) -> bool {
        !xid_is_valid(self.xmax)
    }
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

    /// Returns true if `snap` sees `row` as deleted (`snap == None` sees any entry).
    pub fn is_row_deleted<O: XidOracle + ?Sized>(
        &self,
        row: u16,
        snap: Option<&MvccSnapshot>,
        oracle: &O,
    ) -> bool {
        let Some(xm) = self.find(row) else {
            return false;
        };
        match snap {
            None => !oracle.is_aborted(xm.xmax),
            Some(s) => s.sees_xid(xm.xmax, xm.cmax, oracle),
        }
    }

    /// Fills a 128-word (8192-bit) visibility bitmap of dead rows seen by `snap`
    /// (`sift_dv_mask64`), returning the dead count.
    pub fn mask64<O: XidOracle + ?Sized>(
        &self,
        snap: Option<&MvccSnapshot>,
        oracle: &O,
    ) -> ([u64; SIFT_DV_MASK_WORDS], u16) {
        let mut words = [0u64; SIFT_DV_MASK_WORDS];
        let mut count = 0u16;
        for (&r, &xm) in self.rows.iter().zip(&self.xmax) {
            let visible = match snap {
                None => !oracle.is_aborted(xm.xmax),
                Some(s) => s.sees_xid(xm.xmax, xm.cmax, oracle),
            };
            if visible && usize::from(r) < GRANULE_ROWS {
                words[usize::from(r) >> 6] |= 1u64 << (r & 63);
                count += 1;
            }
        }
        (words, count)
    }

    /// Returns dead row numbers visible to `snap`, ascending (`sift_dv_visible_rows`).
    pub fn visible_rows<O: XidOracle + ?Sized>(
        &self,
        snap: Option<&MvccSnapshot>,
        oracle: &O,
    ) -> Vec<u16> {
        let mut out = Vec::new();
        for (&r, &xm) in self.rows.iter().zip(&self.xmax) {
            let visible = match snap {
                None => !oracle.is_aborted(xm.xmax),
                Some(s) => s.sees_xid(xm.xmax, xm.cmax, oracle),
            };
            if visible {
                out.push(r);
            }
        }
        out
    }

    /// Merges `other` into `self` (both ascending); existing rows retain their first deleter
    /// (`sift_dvd_gran_union`).
    pub fn union_with(&mut self, other: &Self) {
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

/// Linear ascending cursor over one `DvGran` (`SiftDvCursor`).
#[derive(Copy, Clone, Debug)]
pub struct DvCursor<'a> {
    gran: Option<&'a DvGran>,
    pos: usize,
}

impl<'a> DvCursor<'a> {
    pub const fn new(gran: Option<&'a DvGran>) -> Self {
        Self { gran, pos: 0 }
    }

    pub fn find(&mut self, row: u16) -> Option<DvXmaxEntry> {
        let g = self.gran?;
        while self.pos < g.rows.len() && g.rows[self.pos] < row {
            self.pos += 1;
        }
        if self.pos < g.rows.len() && g.rows[self.pos] == row {
            Some(g.xmax[self.pos])
        } else {
            None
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

    pub fn ndead_total(&self) -> u64 {
        self.gran.iter().map(|g| g.rows.len() as u64).sum()
    }

    /// Merges new `DvMark`s into `self`, returning a new `DelVec` with updated `dv_gen`.
    pub fn merge_marks<O: XidOracle + ?Sized>(
        &self,
        marks: &[DvMark],
        new_dv_gen: u64,
        granule_rows: &[u16],
        oracle: &O,
    ) -> Result<Self, SiftError> {
        let mut by_gran: BTreeMap<u32, Vec<(u16, DvXmaxEntry)>> = BTreeMap::new();
        for g in &self.gran {
            let entry = by_gran.entry(g.granule_id).or_default();
            for (&r, &xm) in g.rows.iter().zip(&g.xmax) {
                if !oracle.is_aborted(xm.xmax) {
                    entry.push((r, xm));
                }
            }
        }
        for &m in marks {
            let nr = *granule_rows
                .get(m.granule as usize)
                .ok_or_else(|| corrupt("DvMark granule out of range"))?;
            if m.row >= nr {
                return Err(corrupt("DvMark row out of range"));
            }
            by_gran.entry(m.granule).or_default().push((
                m.row,
                DvXmaxEntry {
                    xmax: m.xmax,
                    cmax: m.cmax,
                },
            ));
        }

        let mut out = Self::new(self.part_gen, new_dv_gen, self.ngranules);
        for (gid, mut items) in by_gran {
            items.sort_by_key(|&(row, _)| row);
            items.dedup_by_key(|item| item.0);
            if items.is_empty() {
                continue;
            }
            let mut rows = Vec::with_capacity(items.len());
            let mut xmax = Vec::with_capacity(items.len());
            let mut xid_max = INVALID_FULL_XID;
            for (r, xm) in items {
                rows.push(r);
                xmax.push(xm);
                if xid_is_valid(xm.xmax) {
                    let fx = oracle.full_xid(xm.xmax);
                    if !fxid_is_valid(xid_max) || fx > xid_max {
                        xid_max = fx;
                    }
                }
            }
            if fxid_is_valid(xid_max)
                && (!fxid_is_valid(out.stream_xid_max) || xid_max > out.stream_xid_max)
            {
                out.stream_xid_max = xid_max;
            }
            out.gran.push(DvGran {
                granule_id: gid,
                granule_rows: granule_rows[gid as usize],
                rows,
                xmax,
                xid_max,
            });
        }
        Ok(out)
    }

    /// Settles deletions against MVCC `horizon` (`sift_dv_settle`).
    ///
    /// Committed deletes before `horizon` become plain settled rows (`xmax = 0`);
    /// aborted deletes before `horizon` are dropped (row becomes live again).
    /// Returns `(settled_dv, stripped_max_fxid)`.
    pub fn settle<O: XidOracle + ?Sized>(
        &self,
        horizon: u64,
        new_dv_gen: u64,
        oracle: &O,
    ) -> (Self, u64) {
        let mut out = Self::new(self.part_gen, new_dv_gen, self.ngranules);
        let mut stripped = INVALID_FULL_XID;
        let mut all_settled = true;

        for g in &self.gran {
            let mut rows = Vec::with_capacity(g.rows.len());
            let mut xmax = Vec::with_capacity(g.xmax.len());
            let mut gx_max = INVALID_FULL_XID;
            for (&r, &xm) in g.rows.iter().zip(&g.xmax) {
                if !xid_is_valid(xm.xmax) {
                    rows.push(r);
                    xmax.push(DvXmaxEntry::SETTLED);
                    continue;
                }
                let fx = oracle.full_xid(xm.xmax);
                if fx < horizon {
                    if oracle.is_committed(xm.xmax) {
                        rows.push(r);
                        xmax.push(DvXmaxEntry::SETTLED);
                        if !fxid_is_valid(stripped) || fx > stripped {
                            stripped = fx;
                        }
                    }
                    // Aborted before horizon: drop!
                } else {
                    rows.push(r);
                    xmax.push(xm);
                    if !fxid_is_valid(gx_max) || fx > gx_max {
                        gx_max = fx;
                    }
                    if !oracle.is_committed(xm.xmax) {
                        all_settled = false;
                    }
                }
            }
            if !rows.is_empty() {
                if fxid_is_valid(gx_max)
                    && (!fxid_is_valid(out.stream_xid_max) || gx_max > out.stream_xid_max)
                {
                    out.stream_xid_max = gx_max;
                }
                out.gran.push(DvGran {
                    granule_id: g.granule_id,
                    granule_rows: g.granule_rows,
                    rows,
                    xmax,
                    xid_max: gx_max,
                });
            }
        }
        out.stream_flags = if all_settled {
            SIFT_DV_FLAG_ALL_SETTLED
        } else {
            0
        };
        (out, stripped)
    }

    /// Serializes as `DV20` v2 (with dirty-granule coverage bitmap, matching `sift_dvd_serialize`).
    pub fn encode_v2<O: XidOracle + ?Sized>(&self, oracle: &O) -> Result<Vec<u8>, SiftError> {
        encode_dv(self, oracle, true)
    }

    /// Serializes as legacy `DV20` v1 (without coverage bitmap).
    pub fn encode_base<O: XidOracle + ?Sized>(&self, oracle: &O) -> Result<Vec<u8>, SiftError> {
        encode_dv(self, oracle, false)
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
