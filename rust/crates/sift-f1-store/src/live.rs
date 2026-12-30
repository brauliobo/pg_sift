#![forbid(unsafe_code)]

//! Row liveness of a segment: a contiguous run of pages that records which rows are dead.
//!
//! [`RankLive`] has one bit per document rank. [`RegionLive`] has one region per superblock, dead counts
//! per posting slot, and optional score bounds for dirty blocks.

use crate::live_audit::{live_start, live_total_bytes_of};
use core::ops::Range;
use sift_abi::align::align8_u64;
use sift_abi::bytes::{fnv1a_32, u32_at, u64_at};
use sift_abi::format::{SIFT_MAX_FIELDS, SIFT_PAGE_PAYLOAD};
use sift_host::SiftError;
pub use sift_host::engine_abi_types::{SiftLive2BoundsHdrC, SiftLive2HeaderDataC};

/// `BND2` dirty-block bound sidecar magic (`"BND2"`).
pub const SIFT_LIVE2_BOUNDS_MAGIC: u32 = 0x424E_4432;
/// Hard ceiling on persisted dirty-block bound override entries.
pub const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;

const RANK_DIRTY_OFF: u64 = 8;
const HEADER_BYTES: usize = size_of::<SiftLive2HeaderDataC>();
const FIELD_BYTES: usize = SIFT_MAX_FIELDS * 8;
const BOUNDS_BYTES: usize = size_of::<SiftLive2BoundsHdrC>();

/// The pages of one liveness run, addressed by payload byte.
pub trait LiveRun {
    fn npages(&self) -> u32;
    /// Copies bytes that may cross pages; fails past the written bytes of a page.
    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    /// Payload bytes up to the end of what the last page holds.
    fn written(&mut self) -> Result<u64, SiftError>;
    fn corrupt(&self, detail: String) -> SiftError;
}

const fn run_bytes(npages: u32) -> u64 {
    npages as u64 * SIFT_PAGE_PAYLOAD as u64
}

fn read_fixed<const N: usize>(run: &mut impl LiveRun, off: u64) -> Result<[u8; N], SiftError> {
    let mut raw = [0; N];
    run.read(off, &mut raw)?;
    Ok(raw)
}

/// Checks that a run of the first format holds its dirty bits and its row bits.
pub fn check_rank_run(npages: u32, nsb: u32, nbits: u64) -> Result<(), String> {
    if npages != 0 && live_total_bytes_of(nsb, nbits) <= run_bytes(npages) {
        return Ok(());
    }
    Err(format!("{npages} LIVE pages cannot hold {nsb} dirty bits and {nbits} liveness bits."))
}

/// Writes the payload of one page of a new run where every row is live; returns the bytes in use.
pub fn fill_rank_page(page: u32, nsb: u32, nbits: u64, dst: &mut [u8]) -> usize {
    let (start, lo) = (live_start(nsb) as u64, run_bytes(page));
    let used = (live_total_bytes_of(nsb, nbits) - lo).min(SIFT_PAGE_PAYLOAD as u64) as usize;
    let dst = &mut dst[..used];
    let rows = (start.saturating_sub(lo) as usize).min(used);
    let (head, bits) = dst.split_at_mut(rows);
    head.fill(0);
    if page == 0 {
        head[..4].copy_from_slice(&nsb.to_le_bytes());
    }
    bits.fill(0xFF);
    let end = lo + used as u64;
    if end == start + nbits.div_ceil(8) && !nbits.is_multiple_of(8) && !bits.is_empty() {
        bits[used - rows - 1] = (1 << (nbits % 8)) - 1;
    }
    used
}

/// Moves `n` bits that begin at bit `shift` of `raw` to bit 0 of `out` and clears the rest of `out`.
pub fn unpack_bits(raw: &[u8], shift: u32, n: u32, out: &mut [u64]) {
    out.fill(0);
    let mut words = [0; 2];
    for (w, slot) in out.iter_mut().enumerate().take((n as usize).div_ceil(64)) {
        words[0] = u64_at(raw, w * 8);
        words[1] = u64_at(raw, w * 8 + 8);
        *slot = ((u128::from(words[0]) | u128::from(words[1]) << 64) >> shift) as u64;
    }
    if !n.is_multiple_of(64) {
        out[(n / 64) as usize] &= (1 << (n % 64)) - 1;
    }
}

/// Liveness with one bit per document rank.
#[derive(Clone, Debug)]
pub struct RankLive<R> {
    pub run: R,
    pub nsb: u32,
    pub nbits: u64,
}

impl<R: LiveRun> RankLive<R> {
    pub fn open(run: R, nsb: u32, nbits: u64) -> Result<Self, SiftError> {
        check_rank_run(run.npages(), nsb, nbits).map_err(|e| run.corrupt(e))?;
        Ok(Self { run, nsb, nbits })
    }

    /// Dead rows now, read again on each call because deletes change it.
    pub fn ndead(&mut self) -> Result<u32, SiftError> {
        let ndead = u32_at(&read_fixed::<8>(&mut self.run, 0)?, 4);
        if u64::from(ndead) > self.nbits {
            let detail = format!("Liveness header counts {ndead} dead of {} rows.", self.nbits);
            return Err(self.run.corrupt(detail));
        }
        Ok(ndead)
    }

    /// One bit per superblock that has dead rows; `dst` holds a byte per eight superblocks.
    pub fn dirty(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.run.read(RANK_DIRTY_OFF, dst)
    }

    /// Live bits of `n` ranks from `rank`; clears the rest of `out`.
    pub fn bits(&mut self, rank: u64, n: u32, out: &mut [u64]) -> Result<(), SiftError> {
        if n == 0 {
            out.fill(0);
            return Ok(());
        }
        let shift = (rank % 8) as u32;
        let mut raw = vec![0; (n as usize).div_ceil(64) * 8 + 8];
        let len = (shift + n).div_ceil(8) as usize;
        self.run.read(live_start(self.nsb) as u64 + rank / 8, &mut raw[..len])?;
        unpack_bits(&raw, shift, n, out);
        Ok(())
    }
}

/// Byte where the dirty bits begin.
#[inline]
pub const fn region_dirty_start(h: &SiftLive2HeaderDataC) -> u64 {
    h.reg_off.wrapping_sub(align8_u64((h.nsb as u64).div_ceil(8)))
}

/// Bytes of the header, the regions and the dead counts.
#[inline]
pub const fn region_run_bytes(h: &SiftLive2HeaderDataC) -> u64 {
    h.tbl_off + h.nslots as u64 * 4
}

/// Byte where the score bounds of dirty blocks begin.
#[inline]
pub const fn region_bounds_off(h: &SiftLive2HeaderDataC) -> u64 {
    align8_u64(region_run_bytes(h))
}

/// Entries reserved for the score bounds of dirty blocks.
#[inline]
pub const fn live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    if nsb == 0 || nslots == 0 {
        return 0;
    }
    let max_pairs = (nsb as u64) * (nslots as u64);
    let want = {
        let a = (nsb as u64) * 16;
        if a > 256 { a } else { 256 }
    };
    let m = if max_pairs < want { max_pairs } else { want };
    if m < SIFT_LIVE2_BOUNDS_MAX as u64 { m as u32 } else { SIFT_LIVE2_BOUNDS_MAX }
}

fn region_header(raw: &[u8; HEADER_BYTES]) -> SiftLive2HeaderDataC {
    SiftLive2HeaderDataC {
        nsb: u32_at(raw, 0),
        ndead: u32_at(raw, 4),
        dead_dl: u64_at(raw, 8),
        nslots: u32_at(raw, 16),
        tbl_ndead: u32_at(raw, 20),
        reg_off: u64_at(raw, 24),
        rows_off: u64_at(raw, 32),
        tbl_off: u64_at(raw, 40),
    }
}

fn bounds_header(raw: &[u8; BOUNDS_BYTES]) -> SiftLive2BoundsHdrC {
    SiftLive2BoundsHdrC {
        magic: u32_at(raw, 0),
        cap: u32_at(raw, 4),
        nentries: u32_at(raw, 8),
        ndead: u32_at(raw, 12),
        checksum: u32_at(raw, 16),
        pad: u32_at(raw, 20),
    }
}

/// Checks the offsets and counts of a header against the segment that points to the run.
pub fn check_region_header(h: &SiftLive2HeaderDataC, npages: u32, nsb: u32, nbits: u64) -> Result<(), String> {
    let dirty = region_dirty_start(h);
    let sound = h.nsb == nsb
        && (dirty == HEADER_BYTES as u64 || dirty == (HEADER_BYTES + FIELD_BYTES) as u64)
        && h.rows_off == h.reg_off + (u64::from(nsb) + 1) * 8
        && (h.rows_off..=run_bytes(npages)).contains(&h.tbl_off)
        && h.tbl_off.is_multiple_of(4)
        && region_run_bytes(h) <= run_bytes(npages)
        && u64::from(h.ndead) <= nbits
        && h.tbl_ndead <= h.ndead;
    if sound {
        return Ok(());
    }
    Err(format!(
        "Liveness header of {} SBs, {} dead, {} slots, offsets {}/{}/{} does not fit {npages} LIVE pages and {nbits} docs.",
        h.nsb, h.ndead, h.nslots, h.reg_off, h.rows_off, h.tbl_off
    ))
}

/// Bytes of the run that hold the region of superblock `sb`, from the two offsets stored for it.
pub fn region_range(h: &SiftLive2HeaderDataC, sb: u32, lo: u64, hi: u64) -> Result<Range<u64>, String> {
    let rows = h.tbl_off - h.rows_off;
    if lo <= hi && hi <= rows {
        return Ok(h.rows_off + lo..h.rows_off + hi);
    }
    Err(format!("Region of SB {sb} spans {lo} to {hi} of {rows} bytes."))
}

/// Whether score bounds exist at `off`; `entry` is the size of one of them in bytes.
pub fn check_bounds_header(
    bh: &SiftLive2BoundsHdrC,
    entry: usize,
    off: u64,
    written: u64,
    npages: u32,
) -> Result<bool, String> {
    if bh.magic != SIFT_LIVE2_BOUNDS_MAGIC {
        return Ok(false);
    }
    let end = off + BOUNDS_BYTES as u64 + u64::from(bh.cap) * entry as u64;
    if (1..=SIFT_LIVE2_BOUNDS_MAX).contains(&bh.cap) && bh.nentries <= bh.cap && end <= written {
        return Ok(true);
    }
    Err(format!("Bound override header ({}/{} entries) does not fit {npages} LIVE pages.", bh.nentries, bh.cap))
}

/// Liveness with one region per superblock and dead counts per posting slot.
#[derive(Clone, Debug)]
pub struct RegionLive<R> {
    pub run: R,
    pub header: SiftLive2HeaderDataC,
}

impl<R: LiveRun> RegionLive<R> {
    pub fn open(mut run: R, nsb: u32, nbits: u64) -> Result<Self, SiftError> {
        let header = region_header(&read_fixed(&mut run, 0)?);
        check_region_header(&header, run.npages(), nsb, nbits).map_err(|e| run.corrupt(e))?;
        Ok(Self { run, header })
    }

    /// One bit per superblock that has dead rows; `dst` holds a byte per eight superblocks.
    pub fn dirty(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.run.read(region_dirty_start(&self.header), dst)
    }

    /// Bytes of the run that hold the region of superblock `sb`.
    pub fn region(&mut self, sb: u32) -> Result<Range<u64>, SiftError> {
        let raw = read_fixed::<16>(&mut self.run, self.header.reg_off + u64::from(sb) * 8)?;
        region_range(&self.header, sb, u64_at(&raw, 0), u64_at(&raw, 8)).map_err(|e| self.run.corrupt(e))
    }

    /// Dead document length per field, for an index with fields.
    pub fn dead_fields(&mut self) -> Result<Option<[u64; SIFT_MAX_FIELDS]>, SiftError> {
        if region_dirty_start(&self.header) == HEADER_BYTES as u64 {
            return Ok(None);
        }
        let raw = read_fixed::<FIELD_BYTES>(&mut self.run, HEADER_BYTES as u64)?;
        Ok(Some(core::array::from_fn(|field| u64_at(&raw, field * 8))))
    }

    /// Dead postings of one slot.
    pub fn slot_dead(&mut self, slot: u32) -> Result<u32, SiftError> {
        let (nslots, at) = (self.header.nslots, self.header.tbl_off + u64::from(slot) * 4);
        if slot >= nslots {
            return Err(self.run.corrupt(format!("Slot {slot} of a table of {nslots}.")));
        }
        Ok(u32::from_le_bytes(read_fixed(&mut self.run, at)?))
    }

    /// Dead postings of the first slots, one per item of `dst`.
    pub fn slots_dead(&mut self, dst: &mut [u32]) -> Result<(), SiftError> {
        let mut raw = vec![0; dst.len() * 4];
        self.run.read(self.header.tbl_off, &mut raw)?;
        dst.iter_mut().enumerate().for_each(|(i, dead)| *dead = u32_at(&raw, i * 4));
        Ok(())
    }

    /// Header of the score bounds of dirty blocks; `ENTRY` is the size of one bound in bytes.
    pub fn bounds_header<const ENTRY: usize>(&mut self) -> Result<Option<SiftLive2BoundsHdrC>, SiftError> {
        if self.header.nsb == 0 || self.header.nslots == 0 {
            return Ok(None);
        }
        let (off, written) = (region_bounds_off(&self.header), self.run.written()?);
        if off + BOUNDS_BYTES as u64 > written {
            return Ok(None);
        }
        let bh = bounds_header(&read_fixed(&mut self.run, off)?);
        match check_bounds_header(&bh, ENTRY, off, written, self.run.npages()) {
            Ok(has) => Ok(has.then_some(bh)),
            Err(e) => Err(self.run.corrupt(e)),
        }
    }

    /// Score bounds of dirty blocks. A writer that replaces them is seen by the header or the checksum;
    /// after two such reads the bounds count as absent, which only costs speed.
    pub fn bounds<const ENTRY: usize>(&mut self) -> Result<Option<Vec<[u8; ENTRY]>>, SiftError> {
        let off = region_bounds_off(&self.header) + BOUNDS_BYTES as u64;
        for _ in 0..2 {
            let Some(before) = self.bounds_header::<ENTRY>()?.filter(|bh| bh.nentries > 0) else {
                return Ok(None);
            };
            let mut entries = vec![[0; ENTRY]; before.nentries as usize];
            self.run.read(off, entries.as_flattened_mut())?;
            let stable = self.bounds_header::<ENTRY>()? == Some(before);
            if stable && fnv1a_32(entries.as_flattened()) == before.checksum {
                return Ok(Some(entries));
            }
        }
        Ok(None)
    }
}
