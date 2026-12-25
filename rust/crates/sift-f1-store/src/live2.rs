#![forbid(unsafe_code)]

//! Format 1 `live2` v2 liveness run, dead-posting table, and `BND2` dirty-block bounds.

use sift_abi::align::align8_u64;
use sift_host::{
    BlockNo, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SIFT_PAGE_PAYLOAD, SiftError,
    SiftPageValidator, XlogGuard, init_sift_page, set_page_used,
};

use crate::live::{
    LiveRun, SIFT_LIVE2_BOUND_ENTRY_SIZE, SIFT_LIVE2_BOUNDS_HDR_SIZE, SIFT_LIVE2_BOUNDS_MAGIC,
    SIFT_LIVE2_BOUNDS_MAX, SIFT_LIVE2_FIELDS_SIZE, SIFT_LIVE2_HDR_SIZE, find_page_byte_mut,
    live_edit_range, payload_bytes, payload_page, payload_pages,
};
use crate::wire::{
    SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SiftPageType, WireCursor, corrupt_index, fnv1a_32,
    page_data_mut,
};

// ============================================================================
// Live v2 (`SiftLive2HeaderData` + dead-posting table + `BND2` sidecar)
// ============================================================================

/// Format 2 liveness header (`SiftLive2HeaderData`, exact 48 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLive2Header {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

impl SiftLive2Header {
    #[inline]
    pub const fn dirty_start(&self) -> u64 {
        self.reg_off - align8_u64((self.nsb as u64).div_ceil(8))
    }

    #[inline]
    pub const fn base_bytes(&self) -> u64 {
        self.tbl_off + (self.nslots as u64) * 4
    }

    #[inline]
    pub const fn bounds_off(&self) -> u64 {
        align8_u64(self.base_bytes())
    }

    #[inline]
    pub const fn has_fields(&self) -> bool {
        self.dirty_start() == (SIFT_LIVE2_HDR_SIZE + SIFT_LIVE2_FIELDS_SIZE) as u64
    }

    pub fn encode(&self) -> [u8; SIFT_LIVE2_HDR_SIZE] {
        let mut out = [0u8; SIFT_LIVE2_HDR_SIZE];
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

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(bytes);
        Ok(Self {
            nsb: c.read_u32()?,
            ndead: c.read_u32()?,
            dead_dl: c.read_u64()?,
            nslots: c.read_u32()?,
            tbl_ndead: c.read_u32()?,
            reg_off: c.read_u64()?,
            rows_off: c.read_u64()?,
            tbl_off: c.read_u64()?,
        })
    }
}

/// Dead document length delta passed to [`live2_clear`] (`SiftLive2Dead`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLive2Dead {
    pub dl: u64,
    pub fdl: [u64; SIFT_MAX_FIELDS],
}

/// Persisted `BND2` sidecar header (`SiftLive2BoundsHdr`, exact 24 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLive2BoundsHdr {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

impl SiftLive2BoundsHdr {
    pub fn encode(&self) -> [u8; SIFT_LIVE2_BOUNDS_HDR_SIZE] {
        let mut b = [0u8; SIFT_LIVE2_BOUNDS_HDR_SIZE];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..8].copy_from_slice(&self.cap.to_le_bytes());
        b[8..12].copy_from_slice(&self.nentries.to_le_bytes());
        b[12..16].copy_from_slice(&self.ndead.to_le_bytes());
        b[16..20].copy_from_slice(&self.checksum.to_le_bytes());
        b[20..24].copy_from_slice(&self.pad.to_le_bytes());
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(bytes);
        Ok(Self {
            magic: c.read_u32()?,
            cap: c.read_u32()?,
            nentries: c.read_u32()?,
            ndead: c.read_u32()?,
            checksum: c.read_u32()?,
            pad: c.read_u32()?,
        })
    }
}

/// Persisted dirty-block bound override entry (`SiftLive2BoundEntry`, exact 32 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLive2BoundEntry {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; SIFT_BLKS_PER_SB],
}

impl SiftLive2BoundEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.post_off.to_le_bytes());
        out.extend_from_slice(&self.sb.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.blk);
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            post_off: c.read_u64()?,
            sb: c.read_u32()?,
            pad: c.read_u32()?,
            blk: c.read_array()?,
        })
    }
}

/// Computes `BND2` capacity bounded by [`SIFT_LIVE2_BOUNDS_MAX`] (`live2_bounds_cap`).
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
    if m < SIFT_LIVE2_BOUNDS_MAX as u64 {
        m as u32
    } else {
        SIFT_LIVE2_BOUNDS_MAX
    }
}

/// Computes the exact FNV-1a 32-bit checksum over serialized `SiftLive2BoundEntry` slice.
pub fn live2_bounds_checksum(entries: &[SiftLive2BoundEntry]) -> u32 {
    let mut raw = Vec::with_capacity(entries.len() * SIFT_LIVE2_BOUND_ENTRY_SIZE);
    for e in entries {
        e.encode(&mut raw);
    }
    fnv1a_32(&raw)
}

/// Writes a full `live2` run (header, optional `dead_fdl`, dirty bitmap, `reg[nsb+1]`,
/// region payload bytes, zeroed dead-posting table, and `BND2` sidecar) into contiguous
/// pages starting at `first`.
#[allow(clippy::too_many_arguments)]
pub fn live2_write<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    nsb: u32,
    nbits: u64,
    nslots: u32,
    region_offsets: &[u64],
    region_bytes: &[u8],
    fields: bool,
    first: BlockNo,
) -> Result<(LiveRun, SiftLive2Header), SiftError> {
    if region_offsets.len() != (nsb as usize) + 1 {
        return Err(SiftError::InvalidParam {
            msg: format!(
                "live2 region_offsets length {} != nsb+1 ({})",
                region_offsets.len(),
                nsb + 1
            ),
        });
    }
    let dirty_len = align8_u64((nsb as u64).div_ceil(8));
    let reg_off = SIFT_LIVE2_HDR_SIZE as u64
        + dirty_len
        + if fields {
            SIFT_LIVE2_FIELDS_SIZE as u64
        } else {
            0
        };
    let rows_off = reg_off + (u64::from(nsb) + 1) * 8;
    let tbl_off = rows_off + region_bytes.len() as u64;
    let hdr = SiftLive2Header {
        nsb,
        ndead: 0,
        dead_dl: 0,
        nslots,
        tbl_ndead: 0,
        reg_off,
        rows_off,
        tbl_off,
    };
    let bcap = live2_bounds_cap(nsb, nslots);
    let base_bytes = hdr.base_bytes();
    let bnd_off = hdr.bounds_off();
    let total_bytes = if bcap > 0 {
        bnd_off
            + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64
            + u64::from(bcap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64
    } else {
        base_bytes
    };

    let mut stream = Vec::with_capacity(total_bytes as usize);
    stream.extend_from_slice(&hdr.encode());
    stream.resize(reg_off as usize, 0);
    for &off in region_offsets {
        stream.extend_from_slice(&off.to_le_bytes());
    }
    stream.extend_from_slice(region_bytes);
    stream.resize(base_bytes as usize, 0);
    if bcap > 0 {
        stream.resize(bnd_off as usize, 0);
        let bh = SiftLive2BoundsHdr {
            magic: SIFT_LIVE2_BOUNDS_MAGIC,
            cap: bcap,
            nentries: 0,
            ndead: 0,
            checksum: 0,
            pad: 0,
        };
        stream.extend_from_slice(&bh.encode());
        stream.resize(total_bytes as usize, 0);
    }

    let npages = payload_pages(total_bytes).max(1);
    let mut pg = 0u32;
    while pg < npages {
        let end = (pg + MAX_GENERIC_XLOG_PAGES as u32).min(npages);
        let mut tx = XlogGuard::start(host, rel)?;
        for i in pg..end {
            let blk = BlockNo::new(first.as_u32() + i);
            let lo = payload_bytes(i) as usize;
            let hi = (lo + SIFT_PAGE_PAYLOAD).min(stream.len());
            let slot = tx.register_full(blk)?;
            let page = tx.page_mut(slot);
            init_sift_page(page, SiftPageType::Live as u16, 0, 0, generation);
            page_data_mut(page)[..hi - lo].copy_from_slice(&stream[lo..hi]);
            set_page_used(page, (hi - lo) as u16)?;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
        pg = end;
    }
    let run = LiveRun {
        generation,
        first,
        npages,
        nsb,
        nbits,
    };
    Ok((run, hdr))
}

/// Reads and validates the `SiftLive2Header` of a `live2` run.
pub fn live2_header<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
) -> Result<SiftLive2Header, SiftError> {
    let mut buf = [0u8; SIFT_LIVE2_HDR_SIZE];
    run.copy_bytes(host, rel, 0, SIFT_LIVE2_HDR_SIZE as u64, &mut buf)?;
    let h = SiftLive2Header::decode(&buf)?;
    let ds = h.dirty_start();
    if h.nsb != run.nsb
        || (ds != SIFT_LIVE2_HDR_SIZE as u64
            && ds != (SIFT_LIVE2_HDR_SIZE + SIFT_LIVE2_FIELDS_SIZE) as u64)
        || h.rows_off != h.reg_off + (u64::from(run.nsb) + 1) * 8
        || h.tbl_off < h.rows_off
        || h.tbl_off % 4 != 0
        || h.base_bytes() > payload_bytes(run.npages)
        || u64::from(h.ndead) > run.nbits
        || h.tbl_ndead > h.ndead
    {
        return Err(corrupt_index(format!(
            "corrupt live2 header (nsb={}, ndead={}, nslots={}, offsets={}/{}/{})",
            h.nsb, h.ndead, h.nslots, h.reg_off, h.rows_off, h.tbl_off
        )));
    }
    Ok(h)
}

/// Reads the `live2` dirty-SB bitmap (`(nsb + 7) / 8` bytes).
pub fn live2_dirty<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
) -> Result<Vec<u8>, SiftError> {
    let mut out = vec![0u8; (hdr.nsb as usize).div_ceil(8)];
    let len = out.len() as u64;
    run.copy_bytes(host, rel, hdr.dirty_start(), len, &mut out)?;
    Ok(out)
}

/// Reads the region span `(start_byte_off, len)` for superblock `sbidx`.
pub fn live2_region<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
    sbidx: u32,
) -> Result<(u64, u64), SiftError> {
    if sbidx >= hdr.nsb {
        return Err(corrupt_index(format!(
            "live2 region sbidx {sbidx} >= nsb {}",
            hdr.nsb
        )));
    }
    let mut buf = [0u8; 16];
    run.copy_bytes(host, rel, hdr.reg_off + u64::from(sbidx) * 8, 16, &mut buf)?;
    let r0 = u64::from_le_bytes(buf[0..8].try_into().unwrap_or([0u8; 8]));
    let r1 = u64::from_le_bytes(buf[8..16].try_into().unwrap_or([0u8; 8]));
    if r1 < r0 || hdr.rows_off + r1 > hdr.tbl_off {
        return Err(corrupt_index(format!(
            "live2 region {sbidx} spans {r0}..{r1} past tbl_off {}",
            hdr.tbl_off
        )));
    }
    Ok((hdr.rows_off + r0, r1 - r0))
}

/// Reads the 14-field dead document lengths if the `live2` run carries fields.
pub fn live2_dead_fields<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
) -> Result<Option<[u64; SIFT_MAX_FIELDS]>, SiftError> {
    if !hdr.has_fields() {
        return Ok(None);
    }
    let mut buf = [0u8; SIFT_LIVE2_FIELDS_SIZE];
    run.copy_bytes(
        host,
        rel,
        SIFT_LIVE2_HDR_SIZE as u64,
        SIFT_LIVE2_FIELDS_SIZE as u64,
        &mut buf,
    )?;
    let mut out = [0u64; SIFT_MAX_FIELDS];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap_or([0u8; 8]));
    }
    Ok(Some(out))
}

/// Clears `bits` (bit numbers within the `live2` run) for `sbidx`, updates
/// `ndead`, `dead_dl`, optional `dead_fdl`, and sets the SB dirty bit atomically.
pub fn live2_clear<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
    sbidx: u32,
    bits: &[u64],
    dead: &SiftLive2Dead,
) -> Result<(), SiftError> {
    if bits.is_empty() {
        return Ok(());
    }
    let dirty_byte = hdr.dirty_start() + u64::from(sbidx / 8);
    let dirty_mask = 1u8 << (sbidx % 8);
    let fused = payload_page(dirty_byte) == 0;
    if !fused {
        live_edit_range(host, rel, run, dirty_byte, dirty_byte, false, |pages| {
            *find_page_byte_mut(pages, dirty_byte)? |= dirty_mask;
            Ok(())
        })?;
    }
    let lo = bits[0] / 8;
    let hi = bits[bits.len() - 1] / 8;
    live_edit_range(host, rel, run, lo, hi, true, |pages| {
        if fused {
            *find_page_byte_mut(pages, dirty_byte)? |= dirty_mask;
        }
        for &bpos in bits {
            *find_page_byte_mut(pages, bpos / 8)? &= !(1u8 << (bpos % 8));
        }
        let data = page_data_mut(&mut pages[0].1);
        let mut h = SiftLive2Header::decode(&data[..SIFT_LIVE2_HDR_SIZE])?;
        h.ndead = h.ndead.saturating_add(bits.len() as u32);
        h.dead_dl = h.dead_dl.saturating_add(dead.dl);
        data[..SIFT_LIVE2_HDR_SIZE].copy_from_slice(&h.encode());
        if h.has_fields() {
            for (f, &add) in dead.fdl.iter().enumerate() {
                let off = SIFT_LIVE2_HDR_SIZE + f * 8;
                let cur = u64::from_le_bytes(data[off..off + 8].try_into().unwrap_or([0u8; 8]));
                data[off..off + 8].copy_from_slice(&cur.saturating_add(add).to_le_bytes());
            }
        }
        Ok(())
    })
}

/// Reads the entire dead-posting table (`nslots` u32 counters).
pub fn live2_dead_all<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
) -> Result<Vec<u32>, SiftError> {
    let mut raw = vec![0u8; (hdr.nslots as usize) * 4];
    let len = raw.len() as u64;
    run.copy_bytes(host, rel, hdr.tbl_off, len, &mut raw)?;
    let mut out = Vec::with_capacity(hdr.nslots as usize);
    for c in raw.chunks_exact(4) {
        out.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
    }
    Ok(out)
}

/// Persists updated dead-posting counters `[slot..slot+dead.len())` and updates
/// `tbl_ndead = ndead` when the final range is written (`sift_live2_set_dead`).
pub fn live2_set_dead<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
    slot: u32,
    dead: &[u32],
) -> Result<(), SiftError> {
    if slot as usize + dead.len() > hdr.nslots as usize {
        return Err(corrupt_index("live2_set_dead range exceeds nslots"));
    }
    let lo = hdr.tbl_off + u64::from(slot) * 4;
    let mut bytes = Vec::with_capacity(dead.len() * 4);
    for &v in dead {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    let hi = lo + bytes.len() as u64;
    let is_final = slot as usize + dead.len() == hdr.nslots as usize;
    if lo < hi {
        let p0 = payload_page(lo);
        let p1 = payload_page(hi - 1);
        let mut p = p0;
        while p <= p1 {
            let max_span = if is_final && p > 0 {
                (MAX_GENERIC_XLOG_PAGES - 1) as u32
            } else {
                MAX_GENERIC_XLOG_PAGES as u32
            };
            let q = (p + max_span - 1).min(p1);
            let b0 = lo.max(payload_bytes(p));
            let end = hi.min(payload_bytes(q + 1));
            let attach_hdr = is_final && q == p1;
            live_edit_range(host, rel, run, b0, end - 1, attach_hdr, |pages| {
                for at in b0..end {
                    *find_page_byte_mut(pages, at)? = bytes[(at - lo) as usize];
                }
                if attach_hdr {
                    let data = page_data_mut(&mut pages[0].1);
                    let ndead = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                    data[20..24].copy_from_slice(&ndead.to_le_bytes());
                }
                Ok(())
            })?;
            p = q + 1;
        }
    } else if is_final {
        live_edit_range(host, rel, run, 0, 0, false, |pages| {
            let data = page_data_mut(&mut pages[0].1);
            let ndead = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
            data[20..24].copy_from_slice(&ndead.to_le_bytes());
            Ok(())
        })?;
    }
    Ok(())
}

/// Reads and validates the `BND2` sidecar header (returns `Ok(None)` when absent on legacy runs).
pub fn live2_bounds_header<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
) -> Result<Option<SiftLive2BoundsHdr>, SiftError> {
    if hdr.nsb == 0 || hdr.nslots == 0 {
        return Ok(None);
    }
    let off = hdr.bounds_off();
    let written = run.written_bytes(host, rel)?;
    if off + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64 > written {
        return Ok(None);
    }
    let mut raw = [0u8; SIFT_LIVE2_BOUNDS_HDR_SIZE];
    run.copy_bytes(host, rel, off, SIFT_LIVE2_BOUNDS_HDR_SIZE as u64, &mut raw)?;
    let bh = SiftLive2BoundsHdr::decode(&raw)?;
    if bh.magic != SIFT_LIVE2_BOUNDS_MAGIC {
        return Ok(None);
    }
    if bh.cap == 0
        || bh.cap > SIFT_LIVE2_BOUNDS_MAX
        || bh.nentries > bh.cap
        || off
            + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64
            + u64::from(bh.cap) * SIFT_LIVE2_BOUND_ENTRY_SIZE as u64
            > written
    {
        return Err(corrupt_index(format!(
            "BND2 sidecar header ({}/{} entries) invalid or exceeds {} LIVE pages",
            bh.nentries, bh.cap, run.npages
        )));
    }
    Ok(Some(bh))
}

/// Reads and checksum-verifies the `BND2` dirty-block bound override entries.
pub fn live2_bounds_read<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
) -> Result<Vec<SiftLive2BoundEntry>, SiftError> {
    let Some(bh) = live2_bounds_header(host, rel, run, hdr)? else {
        return Ok(Vec::new());
    };
    if bh.nentries == 0 {
        return Ok(Vec::new());
    }
    let off = hdr.bounds_off() + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64;
    let byte_len = (bh.nentries as usize) * SIFT_LIVE2_BOUND_ENTRY_SIZE;
    let mut raw = vec![0u8; byte_len];
    run.copy_bytes(host, rel, off, byte_len as u64, &mut raw)?;
    if fnv1a_32(&raw) != bh.checksum {
        return Err(corrupt_index(format!(
            "BND2 sidecar checksum mismatch (stored=0x{:08x}, computed=0x{:08x})",
            bh.checksum,
            fnv1a_32(&raw)
        )));
    }
    let mut c = WireCursor::new(&raw);
    let mut entries = Vec::with_capacity(bh.nentries as usize);
    for _ in 0..bh.nentries {
        entries.push(SiftLive2BoundEntry::decode(&mut c)?);
    }
    Ok(entries)
}

/// Persists `entries` into the `BND2` sidecar, strictly enforcing `cap <= SIFT_LIVE2_BOUNDS_MAX`.
pub fn live2_set_bounds<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    hdr: &SiftLive2Header,
    entries: &[SiftLive2BoundEntry],
    ndead: u32,
) -> Result<(), SiftError> {
    let Some(cur) = live2_bounds_header(host, rel, run, hdr)? else {
        return Ok(());
    };
    if entries.len() > cur.cap as usize || entries.len() > SIFT_LIVE2_BOUNDS_MAX as usize {
        return Err(SiftError::limit(
            format!(
                "{} BND2 entries exceed capacity {} (max {SIFT_LIVE2_BOUNDS_MAX})",
                entries.len(),
                cur.cap
            ),
            "Keep at most SIFT_LIVE2_BOUNDS_MAX dirty-block overrides.",
        ));
    }
    let mut ent_raw = Vec::with_capacity(entries.len() * SIFT_LIVE2_BOUND_ENTRY_SIZE);
    for e in entries {
        e.encode(&mut ent_raw);
    }
    let next = SiftLive2BoundsHdr {
        magic: SIFT_LIVE2_BOUNDS_MAGIC,
        cap: cur.cap,
        nentries: entries.len() as u32,
        ndead,
        checksum: fnv1a_32(&ent_raw),
        pad: 0,
    };
    let next_raw = next.encode();
    let off = hdr.bounds_off();
    let ent_lo = off + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64;
    let span_end = ent_lo + ent_raw.len() as u64;
    let p_hdr0 = payload_page(off);
    let p_end = payload_page(span_end - 1);

    if p_end - p_hdr0 < MAX_GENERIC_XLOG_PAGES as u32 {
        live_edit_range(host, rel, run, off, span_end - 1, false, |pages| {
            for (i, &b) in next_raw.iter().enumerate() {
                *find_page_byte_mut(pages, off + i as u64)? = b;
            }
            for (i, &b) in ent_raw.iter().enumerate() {
                *find_page_byte_mut(pages, ent_lo + i as u64)? = b;
            }
            Ok(())
        })?;
        return Ok(());
    }

    let write_hdr = |raw: &[u8]| {
        live_edit_range(
            host,
            rel,
            run,
            off,
            off + SIFT_LIVE2_BOUNDS_HDR_SIZE as u64 - 1,
            false,
            |pages| {
                for (i, &b) in raw.iter().enumerate() {
                    *find_page_byte_mut(pages, off + i as u64)? = b;
                }
                Ok(())
            },
        )
    };

    // Multi-transaction safe protocol: zero nentries -> write entries -> publish header.
    if cur.nentries > 0 {
        let mut empty = cur;
        empty.nentries = 0;
        empty.checksum = 0;
        write_hdr(&empty.encode())?;
    }
    if !ent_raw.is_empty() {
        let p0 = payload_page(ent_lo);
        let p1 = payload_page(span_end - 1);
        let mut p = p0;
        while p <= p1 {
            let q = (p + MAX_GENERIC_XLOG_PAGES as u32 - 1).min(p1);
            let b0 = ent_lo.max(payload_bytes(p));
            let end = span_end.min(payload_bytes(q + 1));
            live_edit_range(host, rel, run, b0, end - 1, false, |pages| {
                for at in b0..end {
                    *find_page_byte_mut(pages, at)? = ent_raw[(at - ent_lo) as usize];
                }
                Ok(())
            })?;
            p = q + 1;
        }
    }
    write_hdr(&next_raw)
}
