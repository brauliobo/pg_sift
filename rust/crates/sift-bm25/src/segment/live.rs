//! Liveness runs (`FMT1` rankbits + `FMT2+` `live2` liverows) and persisted dirty-block
//! WAND upper-bound overrides (`BND2`) with FNV-1a 32-bit torn-write checksum.
//!
//! Matches `src/core/f1/page.h`, `src/core/f1/live/live.c`, `src/bm25/liveness.c`,
//! and `src/bm25/livebounds.c` byte-for-byte.

use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::align::align8_u64;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::{Host, RelHandle, SiftError};

use crate::bitmap::SiftGrp;
use crate::stream::{
    PageSink, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD, SiftPageType, page_check, page_init,
    page_set_used, payload_bytes, payload_off, payload_page, payload_pages,
};
use crate::varint::fnv1a_32;
use crate::{SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SIFT_PAGEMASK_WORDS};

pub const SIFT_LIVE2_BOUNDS_MAGIC: u32 = 0x424E_4432; // "BND2"
pub const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;

/// Format 1 liveness header (8 bytes, `SiftLiveHeaderData`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LiveHeader {
    pub nsb: u32,
    pub ndead: u32,
}

impl LiveHeader {
    pub const WIRE_SIZE: usize = 8;

    pub fn to_le_bytes(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&self.nsb.to_le_bytes());
        out[4..8].copy_from_slice(&self.ndead.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 8]) -> Self {
        Self {
            nsb: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            ndead: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
        }
    }
}

/// Format 2+ liveness header (48 bytes, `SiftLive2HeaderData`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Live2Header {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

impl Live2Header {
    pub const WIRE_SIZE: usize = 48;

    pub fn to_le_bytes(self) -> [u8; 48] {
        let mut out = [0u8; 48];
        out[0..4].copy_from_slice(&self.nsb.to_le_bytes());
        out[4..8].copy_from_slice(&self.ndead.to_le_bytes());
        out[8..16].copy_from_slice(&self.dead_dl.to_le_bytes());
        out[16..20].copy_from_slice(&self.nslots.to_le_bytes());
        out[20..24].copy_from_slice(&self.tbl_ndead.to_le_bytes());
        out[24..32].copy_from_slice(&self.reg_off.to_le_bytes());
        out[32..40].copy_from_slice(&self.rows_off.to_le_bytes());
        out[40..48].copy_from_slice(&self.tbl_off.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 48]) -> Self {
        Self {
            nsb: u32_at(&src, 0),
            ndead: u32_at(&src, 4),
            dead_dl: u64_at(&src, 8),
            nslots: u32_at(&src, 16),
            tbl_ndead: u32_at(&src, 20),
            reg_off: u64_at(&src, 24),
            rows_off: u64_at(&src, 32),
            tbl_off: u64_at(&src, 40),
        }
    }

    /// Logical offset where the dirty-SB bitmap starts (`sift_live2_dirty_start`).
    #[inline]
    pub const fn dirty_start(&self) -> u64 {
        let dirty_len = align8_u64((self.nsb as u64).div_ceil(8));
        self.reg_off - dirty_len
    }

    /// End of the dead-posting table (`LIVE2_BYTES(h)`).
    #[inline]
    pub const fn base_bytes(&self) -> u64 {
        self.tbl_off + (self.nslots as u64) * 4
    }

    /// 8-byte aligned offset of the `BND2` bounds sidecar (`LIVE2_BOUNDS_OFF(h)`).
    #[inline]
    pub const fn bounds_off(&self) -> u64 {
        align8_u64(self.base_bytes())
    }
}

/// Persisted dirty-block bound override header (24 bytes, `SiftLive2BoundsHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Live2BoundsHdr {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

impl Live2BoundsHdr {
    pub const WIRE_SIZE: usize = 24;

    pub fn to_le_bytes(self) -> [u8; 24] {
        let mut out = [0u8; 24];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.cap.to_le_bytes());
        out[8..12].copy_from_slice(&self.nentries.to_le_bytes());
        out[12..16].copy_from_slice(&self.ndead.to_le_bytes());
        out[16..20].copy_from_slice(&self.checksum.to_le_bytes());
        out[20..24].copy_from_slice(&self.pad.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 24]) -> Self {
        let u32_at = |o: usize| u32::from_le_bytes([src[o], src[o + 1], src[o + 2], src[o + 3]]);
        Self {
            magic: u32_at(0),
            cap: u32_at(4),
            nentries: u32_at(8),
            ndead: u32_at(12),
            checksum: u32_at(16),
            pad: u32_at(20),
        }
    }
}

/// Persisted dirty-block bound override entry (32 bytes, `SiftLive2BoundEntry`),
/// sorted strictly by `(post_off, sb)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Live2BoundEntry {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; SIFT_BLKS_PER_SB],
}

impl Live2BoundEntry {
    pub const WIRE_SIZE: usize = 32;

    pub fn to_le_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&self.post_off.to_le_bytes());
        out[8..12].copy_from_slice(&self.sb.to_le_bytes());
        out[12..16].copy_from_slice(&self.pad.to_le_bytes());
        out[16..32].copy_from_slice(&self.blk);
        out
    }

    pub fn from_le_bytes(src: [u8; 32]) -> Self {
        let mut blk = [0u8; SIFT_BLKS_PER_SB];
        blk.copy_from_slice(&src[16..32]);
        Self {
            post_off: u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            sb: u32::from_le_bytes([src[8], src[9], src[10], src[11]]),
            pad: u32::from_le_bytes([src[12], src[13], src[14], src[15]]),
            blk,
        }
    }
}

/// Computes the exact FNV-1a 32-bit checksum over serialized `Live2BoundEntry` bytes
/// (`sift_live2_bounds_checksum`).
pub fn live2_bounds_checksum(entries: &[Live2BoundEntry]) -> u32 {
    let mut raw = Vec::with_capacity(entries.len() * Live2BoundEntry::WIRE_SIZE);
    for e in entries {
        raw.extend_from_slice(&e.to_le_bytes());
    }
    fnv1a_32(&raw)
}

/// Capacity reserved for `BND2` overrides in a new `live2` run (`live2_bounds_cap`).
#[inline]
pub fn live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    if nsb == 0 || nslots == 0 {
        return 0;
    }
    let max_pairs = u64::from(nsb) * u64::from(nslots);
    let want = (u64::from(nsb) * 16).max(256);
    max_pairs.min(want).min(u64::from(SIFT_LIVE2_BOUNDS_MAX)) as u32
}

/// Descriptor for a contiguous `SIFT_PT_LIVE` page run (`SiftLive`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LiveRunDesc {
    pub seg_gen: u64,
    pub first_blk: u32,
    pub npages: u32,
    pub nsb: u32,
    pub nbits: u64,
}

impl LiveRunDesc {
    /// Reads `len` logical bytes from this LIVE run starting at logical offset `off`.
    pub fn read_bytes<H: Host>(
        &self,
        host: &H,
        rel: RelHandle,
        mut off: u64,
        len: usize,
    ) -> Result<Vec<u8>, SiftError> {
        let mut out = vec![0u8; len];
        let mut dst_pos = 0usize;
        let mut rem = len;
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        while rem > 0 {
            let p = payload_page(off);
            let poff = payload_off(off);
            if p >= self.npages {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "liveness read at byte {off} exceeds {} LIVE pages",
                        self.npages
                    ),
                    detail: String::new(),
                });
            }
            host.read_page(rel, self.first_blk + p, &mut page)?;
            let used = page_check(&page, SiftPageType::Live, self.seg_gen)?;
            if poff >= used {
                return Err(SiftError::CorruptIndex {
                    msg: format!("liveness byte {off} past written page bytes"),
                    detail: String::new(),
                });
            }
            let take = rem.min(used - poff);
            let src_start = SIFT_PAGE_DATA_OFFSET + poff;
            out[dst_pos..dst_pos + take].copy_from_slice(&page[src_start..src_start + take]);
            off += take as u64;
            dst_pos += take;
            rem -= take;
        }
        Ok(out)
    }

    /// Total written payload bytes across this LIVE run (`live_written_bytes`).
    pub fn written_bytes<H: Host>(&self, host: &H, rel: RelHandle) -> Result<u64, SiftError> {
        if self.npages == 0 {
            return Ok(0);
        }
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, self.first_blk + self.npages - 1, &mut page)?;
        let used = page_check(&page, SiftPageType::Live, self.seg_gen)?;
        Ok(payload_bytes(self.npages - 1) + (used as u64))
    }

    /// Overwrites logical bytes starting at `off` in-place via `host` + `sink`.
    pub fn write_bytes<H: Host, S: PageSink>(
        &self,
        host: &H,
        rel: RelHandle,
        sink: &mut S,
        mut off: u64,
        mut data: &[u8],
    ) -> Result<(), SiftError> {
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        while !data.is_empty() {
            let p = payload_page(off);
            let poff = payload_off(off);
            if p >= self.npages {
                return Err(SiftError::CorruptIndex {
                    msg: format!(
                        "liveness write at byte {off} exceeds {} LIVE pages",
                        self.npages
                    ),
                    detail: String::new(),
                });
            }
            let blk = self.first_blk + p;
            host.read_page(rel, blk, &mut page)?;
            let used = page_check(&page, SiftPageType::Live, self.seg_gen)?;
            let take = data.len().min(SIFT_PAGE_PAYLOAD - poff);
            let dst_start = SIFT_PAGE_DATA_OFFSET + poff;
            page[dst_start..dst_start + take].copy_from_slice(&data[..take]);
            if poff + take > used {
                page_set_used(&mut page, poff + take);
            }
            sink.put_page(blk, page)?;
            off += take as u64;
            data = &data[take..];
        }
        Ok(())
    }
}

/// Emits a raw logical byte slice into a contiguous run of `SIFT_PT_LIVE` pages.
pub fn emit_live_pages<S: PageSink>(
    sink: &mut S,
    seg_gen: u64,
    bytes: &[u8],
) -> Result<(u32, u32), SiftError> {
    let npages = payload_pages(bytes.len() as u64).max(1);
    let first = sink.reserve(npages)?;
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    for i in 0..npages {
        page_init(&mut page, SiftPageType::Live, seg_gen);
        let lo = (i as usize) * SIFT_PAGE_PAYLOAD;
        let hi = (lo + SIFT_PAGE_PAYLOAD).min(bytes.len());
        let len = hi.saturating_sub(lo);
        if len > 0 {
            page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + len]
                .copy_from_slice(&bytes[lo..hi]);
        }
        page_set_used(&mut page, len);
        sink.put_page(first + i, page)?;
    }
    Ok((first, npages))
}

/// Writes an initial all-live Format 1 LIVE run (`sift_live_write`).
pub fn write_live1<S: PageSink>(
    sink: &mut S,
    seg_gen: u64,
    nsb: u32,
    nbits: u64,
) -> Result<(u32, u32), SiftError> {
    let start = align8_u64((LiveHeader::WIRE_SIZE as u64) + u64::from(nsb).div_ceil(8)) as usize;
    let total = start + (nbits.div_ceil(8) as usize);
    let mut buf = vec![0u8; total];
    buf[..8].copy_from_slice(&LiveHeader { nsb, ndead: 0 }.to_le_bytes());
    for (bi, slot) in buf[start..].iter_mut().enumerate() {
        let r = (bi as u64) * 8;
        let rem = nbits.saturating_sub(r);
        *slot = if rem >= 8 { 0xFF } else { (1u8 << rem) - 1 };
    }
    emit_live_pages(sink, seg_gen, &buf)
}

/// Writes an initial all-live Format 2+ `live2` run including reserved `BND2` override
/// capacity (`sift_live2_write`).
pub fn write_live2<S: PageSink>(
    sink: &mut S,
    seg_gen: u64,
    nsb: u32,
    nslots: u32,
    region_ends: &[u64], // length == nsb + 1
    region_rows: &[u8],
    has_fields: bool,
) -> Result<(u32, u32), SiftError> {
    let dirty_len = align8_u64(u64::from(nsb).div_ceil(8));
    let field_dead_len = if has_fields {
        (SIFT_MAX_FIELDS * 8) as u64
    } else {
        0
    };
    let mut h = Live2Header {
        nsb,
        ndead: 0,
        dead_dl: 0,
        nslots,
        tbl_ndead: 0,
        reg_off: (Live2Header::WIRE_SIZE as u64) + dirty_len + field_dead_len,
        rows_off: 0,
        tbl_off: 0,
    };
    h.rows_off = h.reg_off + u64::from(nsb + 1) * 8;
    h.tbl_off = h.rows_off + (region_rows.len() as u64);
    let bcap = live2_bounds_cap(nsb, nslots);
    let bnd_off = h.bounds_off();
    let total_bytes = if bcap > 0 {
        bnd_off
            + (Live2BoundsHdr::WIRE_SIZE as u64)
            + u64::from(bcap) * (Live2BoundEntry::WIRE_SIZE as u64)
    } else {
        h.base_bytes()
    };

    let mut buf = vec![0u8; total_bytes as usize];
    buf[0..Live2Header::WIRE_SIZE].copy_from_slice(&h.to_le_bytes());
    let reg_off = h.reg_off as usize;
    for (i, &end) in region_ends.iter().enumerate() {
        buf[reg_off + i * 8..reg_off + (i + 1) * 8].copy_from_slice(&end.to_le_bytes());
    }
    let rows_off = h.rows_off as usize;
    buf[rows_off..rows_off + region_rows.len()].copy_from_slice(region_rows);
    if bcap > 0 {
        let bh = Live2BoundsHdr {
            magic: SIFT_LIVE2_BOUNDS_MAGIC,
            cap: bcap,
            nentries: 0,
            ndead: 0,
            checksum: 0,
            pad: 0,
        };
        let bo = bnd_off as usize;
        buf[bo..bo + Live2BoundsHdr::WIRE_SIZE].copy_from_slice(&bh.to_le_bytes());
    }
    emit_live_pages(sink, seg_gen, &buf)
}

/// Reads and validates a `Live2Header` (`sift_live2_header`).
pub fn read_live2_header<H: Host>(
    run: &LiveRunDesc,
    host: &H,
    rel: RelHandle,
) -> Result<Live2Header, SiftError> {
    let raw = run.read_bytes(host, rel, 0, Live2Header::WIRE_SIZE)?;
    let mut arr = [0u8; 48];
    arr.copy_from_slice(&raw);
    let h = Live2Header::from_le_bytes(arr);
    let dstart = h.dirty_start();
    let fdead_sz = (SIFT_MAX_FIELDS * 8) as u64;
    if h.nsb != run.nsb
        || (dstart != Live2Header::WIRE_SIZE as u64
            && dstart != (Live2Header::WIRE_SIZE as u64) + fdead_sz)
        || h.rows_off != h.reg_off + u64::from(run.nsb + 1) * 8
        || h.tbl_off < h.rows_off
        || !h.tbl_off.is_multiple_of(4)
        || h.base_bytes() > payload_bytes(run.npages)
        || u64::from(h.ndead) > run.nbits
        || h.tbl_ndead > h.ndead
    {
        return Err(SiftError::CorruptIndex {
            msg: "live2 header fails integrity checks".to_owned(),
            detail: String::new(),
        });
    }
    Ok(h)
}

/// Reads one SB's live region as a [`SiftGrp`] plus its byte start offset in the LIVE run.
pub fn read_live2_region<H: Host>(
    run: &LiveRunDesc,
    h: &Live2Header,
    host: &H,
    rel: RelHandle,
    sb_lo: u32,
    sb: u32,
) -> Result<Option<(u64, SiftGrp)>, SiftError> {
    if sb < sb_lo || sb - sb_lo >= h.nsb {
        return Ok(None);
    }
    let sbidx = sb - sb_lo;
    let reg_raw = run.read_bytes(host, rel, h.reg_off + u64::from(sbidx) * 8, 16)?;
    let r0 = u64::from_le_bytes([
        reg_raw[0], reg_raw[1], reg_raw[2], reg_raw[3], reg_raw[4], reg_raw[5], reg_raw[6],
        reg_raw[7],
    ]);
    let r1 = u64::from_le_bytes([
        reg_raw[8],
        reg_raw[9],
        reg_raw[10],
        reg_raw[11],
        reg_raw[12],
        reg_raw[13],
        reg_raw[14],
        reg_raw[15],
    ]);
    if r1 < r0 || h.rows_off + r1 > h.tbl_off {
        return Err(SiftError::CorruptIndex {
            msg: format!("live2 region for SB {sb} is out of bounds"),
            detail: String::new(),
        });
    }
    if r1 == r0 {
        return Ok(None);
    }
    let start = h.rows_off + r0;
    let len = (r1 - r0) as usize;
    let data = run.read_bytes(host, rel, start, len)?;
    if data.len() < 8 + 8 * SIFT_PAGEMASK_WORDS {
        return Err(SiftError::CorruptIndex {
            msg: format!("live2 region for SB {sb} truncated"),
            detail: String::new(),
        });
    }
    let w = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let np = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let mut pages = [0u64; SIFT_PAGEMASK_WORDS];
    for (i, pw) in pages.iter_mut().enumerate() {
        let o = 8 + i * 8;
        *pw = u64::from_le_bytes([
            data[o],
            data[o + 1],
            data[o + 2],
            data[o + 3],
            data[o + 4],
            data[o + 5],
            data[o + 6],
            data[o + 7],
        ]);
    }
    let row_start = 8 + 8 * SIFT_PAGEMASK_WORDS;
    if data.len() != row_start + np * w {
        return Err(SiftError::CorruptIndex {
            msg: format!("live2 region rows length mismatch for SB {sb}"),
            detail: String::new(),
        });
    }
    Ok(Some((
        start,
        SiftGrp {
            gid: sb,
            w,
            base: 0,
            n: 0,
            pages,
            off: data[row_start..].to_vec(),
        },
    )))
}

/// Reads and verifies the persisted `BND2` override sidecar (`sift_live2_bounds_read`).
///
/// Returns an empty `Vec` safely (falling back to on-disk posting bounds) if the sidecar
/// is absent, magic != `"BND2"`, or the FNV-1a 32-bit checksum fails (torn write).
pub fn read_live2_bounds<H: Host>(
    run: &LiveRunDesc,
    h: &Live2Header,
    host: &H,
    rel: RelHandle,
) -> Result<(Option<Live2BoundsHdr>, Vec<Live2BoundEntry>), SiftError> {
    if h.nsb == 0 || h.nslots == 0 {
        return Ok((None, Vec::new()));
    }
    let off = h.bounds_off();
    let written = run.written_bytes(host, rel)?;
    if off + (Live2BoundsHdr::WIRE_SIZE as u64) > written {
        return Ok((None, Vec::new()));
    }
    let hdr_raw = run.read_bytes(host, rel, off, Live2BoundsHdr::WIRE_SIZE)?;
    let mut harr = [0u8; 24];
    harr.copy_from_slice(&hdr_raw);
    let bh = Live2BoundsHdr::from_le_bytes(harr);
    if bh.magic != SIFT_LIVE2_BOUNDS_MAGIC {
        return Ok((None, Vec::new()));
    }
    if bh.cap == 0
        || bh.cap > SIFT_LIVE2_BOUNDS_MAX
        || bh.nentries > bh.cap
        || off
            + (Live2BoundsHdr::WIRE_SIZE as u64)
            + u64::from(bh.cap) * (Live2BoundEntry::WIRE_SIZE as u64)
            > written
    {
        return Err(SiftError::CorruptIndex {
            msg: format!(
                "BND2 bound override header ({}/{}) does not fit LIVE run",
                bh.nentries, bh.cap
            ),
            detail: String::new(),
        });
    }
    if bh.nentries == 0 {
        return Ok((Some(bh), Vec::new()));
    }
    let n = bh.nentries as usize;
    let ent_raw = run.read_bytes(
        host,
        rel,
        off + (Live2BoundsHdr::WIRE_SIZE as u64),
        n * Live2BoundEntry::WIRE_SIZE,
    )?;
    let mut entries = Vec::with_capacity(n);
    for ch in ent_raw.chunks_exact(Live2BoundEntry::WIRE_SIZE) {
        let mut earr = [0u8; 32];
        earr.copy_from_slice(ch);
        entries.push(Live2BoundEntry::from_le_bytes(earr));
    }
    // Torn-write guard: fall back cleanly to on-disk bounds if checksum fails.
    if live2_bounds_checksum(&entries) != bh.checksum {
        return Ok((Some(bh), Vec::new()));
    }
    Ok((Some(bh), entries))
}

/// Persists sorted `BND2` dirty-block bound override entries with FNV-1a 32-bit checksum
/// (`sift_live2_set_bounds`).
pub fn write_live2_bounds<H: Host, S: PageSink>(
    run: &LiveRunDesc,
    h: &Live2Header,
    host: &H,
    rel: RelHandle,
    sink: &mut S,
    entries: &[Live2BoundEntry],
    ndead: u32,
) -> Result<(), SiftError> {
    let (Some(cur), _) = read_live2_bounds(run, h, host, rel)? else {
        return Ok(());
    };
    if entries.len() > cur.cap as usize {
        return Err(SiftError::Invariant {
            msg: format!(
                "{} bound overrides exceed capacity {}",
                entries.len(),
                cur.cap
            ),
        });
    }
    let next = Live2BoundsHdr {
        magic: SIFT_LIVE2_BOUNDS_MAGIC,
        cap: cur.cap,
        nentries: entries.len() as u32,
        ndead,
        checksum: live2_bounds_checksum(entries),
        pad: 0,
    };
    let off = h.bounds_off();
    let mut buf =
        Vec::with_capacity(Live2BoundsHdr::WIRE_SIZE + entries.len() * Live2BoundEntry::WIRE_SIZE);
    buf.extend_from_slice(&next.to_le_bytes());
    for e in entries {
        buf.extend_from_slice(&e.to_le_bytes());
    }
    run.write_bytes(host, rel, sink, off, &buf)
}

/// Applies persisted `BND2` tightened bounds via `min(disk[b], entry.blk[b])`
/// (`sift_seg_apply_live_bounds`).
pub fn apply_live_bounds(
    entries: &[Live2BoundEntry],
    post_off: u64,
    sb: u32,
    disk: &[u8; SIFT_BLKS_PER_SB],
) -> Option<[u8; SIFT_BLKS_PER_SB]> {
    let idx = entries
        .binary_search_by(|e| e.post_off.cmp(&post_off).then_with(|| e.sb.cmp(&sb)))
        .ok()?;
    let ent = &entries[idx];
    let mut out = [0u8; SIFT_BLKS_PER_SB];
    for b in 0..SIFT_BLKS_PER_SB {
        out[b] = disk[b].min(ent.blk[b]);
    }
    Some(out)
}
