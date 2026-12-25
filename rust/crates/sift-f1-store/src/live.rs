#![forbid(unsafe_code)]

//! Format 1 liveness runs (`live` v1 & `live2` v2 + `BND2` dirty-block bounds,
//! `dir_substrate`).
//!
//! Mirrors `src/core/f1/live/{live.h,live.c,repair.c}`:
//! - `Live1`: 8-byte `SiftLiveHeader` + dirty-SB bitmap + doc-rank liveness bits,
//!   atomic WAL clear, audit & repair, and P8 `dir_clear_order` (`SIFT_SEG_SCOPE` first).
//! - `Live2`: 48-byte `SiftLive2Header` + optional 14-field `dead_fdl` + dirty-SB bitmap,
//!   region offset table, `SiftLive2Region` rows, dead-posting table, and `BND2`
//!   dirty-block bound sidecar (`SIFT_LIVE2_BOUNDS_MAX = 2048`, FNV-1a checksum).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_abi::align::align8_u64;
use sift_host::{
    BlockNo, Host, MAX_GENERIC_XLOG_PAGES, RelHandle, SIFT_PAGE_PAYLOAD, SiftError,
    SiftPageValidator, XlogGuard, init_sift_page, set_page_used,
};

use crate::wire::{
    SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SIFT_PAGEMASK_WORDS, SiftPageType, SiftSegEntry,
    SiftSegKind, WireCursor, check_f1_page, corrupt_index, page_data_mut, page_payload,
    page_used_bytes,
};

/// Size of `SiftLiveHeaderData` (`nsb: u32, ndead: u32`).
pub const SIFT_LIVE_HDR_SIZE: usize = 8;
/// Size of `SiftLive2HeaderData`.
pub const SIFT_LIVE2_HDR_SIZE: usize = 48;
/// Size of `SiftLive2Dead.fdl` (`14 * u64 = 112` bytes).
pub const SIFT_LIVE2_FIELDS_SIZE: usize = SIFT_MAX_FIELDS * 8;
/// Size of `SiftLive2RegionData` (`w: u32, np: u32, pages[4]: [u64; 4] = 40` bytes).
pub const SIFT_LIVE2_REGION_HDR_SIZE: usize = 8 + SIFT_PAGEMASK_WORDS * 8;

/// `BND2` dirty-block bound sidecar magic (`"BND2"`).
pub const SIFT_LIVE2_BOUNDS_MAGIC: u32 = 0x424E_4432;
/// Hard ceiling on persisted dirty-block bound override entries.
pub const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;
/// Exact serialized size of `SiftLive2BoundsHdr`.
pub const SIFT_LIVE2_BOUNDS_HDR_SIZE: usize = 24;
/// Exact serialized size of `SiftLive2BoundEntry` (`8 + 4 + 4 + 16 = 32` bytes).
pub const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = 16 + SIFT_BLKS_PER_SB;

#[inline]
pub const fn live_start_offset(nsb: u32) -> u64 {
    align8_u64(SIFT_LIVE_HDR_SIZE as u64 + (nsb as u64).div_ceil(8))
}

#[inline]
pub const fn payload_page(byte_off: u64) -> u32 {
    (byte_off / SIFT_PAGE_PAYLOAD as u64) as u32
}

#[inline]
pub const fn payload_off(byte_off: u64) -> usize {
    (byte_off % SIFT_PAGE_PAYLOAD as u64) as usize
}

#[inline]
pub const fn payload_pages(total_bytes: u64) -> u32 {
    total_bytes.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32
}

#[inline]
pub const fn payload_bytes(npages: u32) -> u64 {
    (npages as u64) * (SIFT_PAGE_PAYLOAD as u64)
}

/// P8 clear ordering (`sift_dir_clear_order`): scope segments before entity
/// segments, excluding `SIFT_SEG_TOMB` entries.
pub fn dir_clear_order(segs: &[SiftSegEntry]) -> Vec<usize> {
    let mut order = Vec::with_capacity(segs.len());
    for want_scope in [true, false] {
        for (i, seg) in segs.iter().enumerate() {
            if seg.kind != SiftSegKind::Tomb as u8 && seg.is_scope() == want_scope {
                order.push(i);
            }
        }
    }
    order
}

/// Descriptor for a contiguous `SIFT_PT_LIVE` run (`SiftLive`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LiveRun {
    pub generation: u64,
    pub first: BlockNo,
    pub npages: u32,
    pub nsb: u32,
    pub nbits: u64,
}

impl LiveRun {
    pub fn check_hdr(&self) -> Result<(), SiftError> {
        let total = live_start_offset(self.nsb) + self.nbits.div_ceil(8);
        if self.npages == 0 || total > payload_bytes(self.npages) {
            return Err(corrupt_index(format!(
                "{} LIVE pages cannot hold {} dirty bits and {} liveness bits",
                self.npages, self.nsb, self.nbits
            )));
        }
        Ok(())
    }

    pub fn copy_bytes<H: Host>(
        &self,
        host: &H,
        rel: RelHandle,
        mut byte_off: u64,
        mut len: u64,
        out: &mut [u8],
    ) -> Result<(), SiftError> {
        if (len as usize) > out.len() {
            return Err(SiftError::InvalidParam {
                msg: "live copy output buffer too small".to_owned(),
            });
        }
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        let mut dst_pos = 0usize;
        while len > 0 {
            let pg = payload_page(byte_off);
            if pg >= self.npages {
                return Err(corrupt_index(format!(
                    "liveness byte {byte_off} lies past {} LIVE pages",
                    self.npages
                )));
            }
            let blk = BlockNo::new(self.first.as_u32() + pg);
            host.read_page(rel, blk.as_u32(), &mut raw)?;
            let used = check_f1_page(blk, &raw, SiftPageType::Live, self.generation)?;
            let off = payload_off(byte_off);
            let n = (len as usize).min(SIFT_PAGE_PAYLOAD - off);
            if off + n > used {
                return Err(corrupt_index(format!(
                    "liveness range {byte_off}..{} lies past written bytes ({used}) of block {}",
                    byte_off + n as u64,
                    blk.as_u32()
                )));
            }
            let payload = page_payload(&raw)?;
            out[dst_pos..dst_pos + n].copy_from_slice(&payload[off..off + n]);
            byte_off += n as u64;
            dst_pos += n;
            len -= n as u64;
        }
        Ok(())
    }

    pub fn written_bytes<H: Host>(&self, host: &H, rel: RelHandle) -> Result<u64, SiftError> {
        if self.npages == 0 {
            return Ok(0);
        }
        let last_blk = BlockNo::new(self.first.as_u32() + self.npages - 1);
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, last_blk.as_u32(), &mut raw)?;
        let used = check_f1_page(last_blk, &raw, SiftPageType::Live, self.generation)?;
        Ok(payload_bytes(self.npages - 1) + used as u64)
    }
}

/// Format 1 `SiftLiveHeaderData` (8 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftLiveHeader {
    pub nsb: u32,
    pub ndead: u32,
}

impl SiftLiveHeader {
    pub fn encode(&self) -> [u8; SIFT_LIVE_HDR_SIZE] {
        let mut b = [0u8; SIFT_LIVE_HDR_SIZE];
        b[0..4].copy_from_slice(&self.nsb.to_le_bytes());
        b[4..8].copy_from_slice(&self.ndead.to_le_bytes());
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c = WireCursor::new(bytes);
        Ok(Self {
            nsb: c.read_u32()?,
            ndead: c.read_u32()?,
        })
    }
}

/// Writes an initial all-live v1 LIVE run into contiguous blocks starting at `first`.
pub fn live1_write<H: Host>(
    host: &H,
    rel: RelHandle,
    generation: u64,
    nsb: u32,
    nbits: u64,
    first: BlockNo,
) -> Result<LiveRun, SiftError> {
    let start = live_start_offset(nsb);
    let total = start + nbits.div_ceil(8);
    let npages = payload_pages(total).max(1);
    let mut pg = 0u32;
    while pg < npages {
        let end = (pg + MAX_GENERIC_XLOG_PAGES as u32).min(npages);
        let mut tx = XlogGuard::start(host, rel)?;
        for i in pg..end {
            let blk = BlockNo::new(first.as_u32() + i);
            let lo = payload_bytes(i);
            let hi = (lo + SIFT_PAGE_PAYLOAD as u64).min(total);
            let slot = tx.register_full(blk)?;
            let page = tx.page_mut(slot);
            init_sift_page(page, SiftPageType::Live as u16, 0, 0, generation);
            let data = page_data_mut(page);
            if i == 0 {
                let hdr = SiftLiveHeader { nsb, ndead: 0 }.encode();
                data[..SIFT_LIVE_HDR_SIZE].copy_from_slice(&hdr);
            }
            for b in lo.max(start)..hi {
                let r = (b - start) * 8;
                let rem = nbits.saturating_sub(r);
                data[(b - lo) as usize] = if rem >= 8 {
                    0xFF
                } else {
                    ((1u16 << rem) - 1) as u8
                };
            }
            set_page_used(page, (hi - lo) as u16)?;
        }
        let _proof = tx.commit(&SiftPageValidator)?;
        pg = end;
    }
    Ok(LiveRun {
        generation,
        first,
        npages,
        nsb,
        nbits,
    })
}

/// Reads the v1 dirty-SB bitmap (`(nsb + 7) / 8` bytes).
pub fn live1_dirty<H: Host>(host: &H, rel: RelHandle, run: &LiveRun) -> Result<Vec<u8>, SiftError> {
    let mut out = vec![0u8; (run.nsb as usize).div_ceil(8)];
    let len = out.len() as u64;
    run.copy_bytes(host, rel, SIFT_LIVE_HDR_SIZE as u64, len, &mut out)?;
    Ok(out)
}

/// Reads `ndead` from the v1 LIVE header, validating against `run.nbits`.
pub fn live1_ndead<H: Host>(host: &H, rel: RelHandle, run: &LiveRun) -> Result<u32, SiftError> {
    let mut buf = [0u8; SIFT_LIVE_HDR_SIZE];
    run.copy_bytes(host, rel, 0, SIFT_LIVE_HDR_SIZE as u64, &mut buf)?;
    let hdr = SiftLiveHeader::decode(&buf)?;
    if u64::from(hdr.ndead) > run.nbits {
        return Err(corrupt_index(format!(
            "liveness header counts {} dead of {} rows",
            hdr.ndead, run.nbits
        )));
    }
    Ok(hdr.ndead)
}

/// Reads `n` liveness bits starting at `rank` into `u64` words (bit 0 = `rank`).
pub fn live1_bits<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    rank: u64,
    n: u32,
) -> Result<Vec<u64>, SiftError> {
    let nw = (n as usize).div_ceil(64);
    let mut out = vec![0u64; nw];
    if n == 0 {
        return Ok(out);
    }
    let sh = (rank % 8) as u32;
    let nin = (sh as u64 + u64::from(n)).div_ceil(8);
    let mut raw = vec![0u8; nw * 8 + 8];
    run.copy_bytes(
        host,
        rel,
        live_start_offset(run.nsb) + rank / 8,
        nin,
        &mut raw,
    )?;
    for (w, dst) in out.iter_mut().enumerate() {
        let lo = u64::from_le_bytes(raw[w * 8..w * 8 + 8].try_into().unwrap_or([0u8; 8]));
        let hi = u64::from_le_bytes(raw[w * 8 + 8..w * 8 + 16].try_into().unwrap_or([0u8; 8]));
        *dst = if sh != 0 {
            (lo >> sh) | (hi << (64 - sh))
        } else {
            lo
        };
    }
    if !n.is_multiple_of(64) {
        out[nw - 1] &= (1u64 << (n % 64)) - 1;
    }
    Ok(out)
}

/// Helper to edit logical byte range `[lo, hi]` (+ optional page 0) in one `XlogGuard`.
pub(crate) fn live_edit_range<H: Host, F>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    lo: u64,
    hi: u64,
    include_header: bool,
    mut edit: F,
) -> Result<(), SiftError>
where
    F: FnMut(&mut [(u32, [u8; SIFT_RS_BLCKSZ])]) -> Result<(), SiftError>,
{
    let first_pg = payload_page(lo);
    let last_pg = payload_page(hi);
    if last_pg >= run.npages {
        return Err(corrupt_index(format!(
            "liveness byte {hi} lies past {} LIVE pages",
            run.npages
        )));
    }
    let mut pages_idx = Vec::with_capacity(MAX_GENERIC_XLOG_PAGES);
    if include_header && first_pg > 0 {
        pages_idx.push(0);
    }
    for p in first_pg..=last_pg {
        pages_idx.push(p);
    }
    if pages_idx.len() > MAX_GENERIC_XLOG_PAGES {
        return Err(SiftError::limit(
            format!(
                "liveness edit spans {} pages (max {MAX_GENERIC_XLOG_PAGES})",
                pages_idx.len()
            ),
            "Split the liveness update into smaller page spans.",
        ));
    }
    let mut tx = XlogGuard::start(host, rel)?;
    let mut slots = Vec::with_capacity(pages_idx.len());
    let mut work: Vec<(u32, [u8; SIFT_RS_BLCKSZ])> = Vec::with_capacity(pages_idx.len());
    for &p in &pages_idx {
        let blk = BlockNo::new(run.first.as_u32() + p);
        let slot = tx.register_delta(blk)?;
        let _ = check_f1_page(blk, tx.page(slot), SiftPageType::Live, run.generation)?;
        work.push((p, *tx.page(slot)));
        slots.push(slot);
    }
    edit(&mut work)?;
    for (slot, (_, page)) in slots.into_iter().zip(work) {
        tx.page_mut(slot).copy_from_slice(&page);
    }
    let _proof = tx.commit(&SiftPageValidator)?;
    Ok(())
}

pub(crate) fn find_page_byte_mut(
    pages: &mut [(u32, [u8; SIFT_RS_BLCKSZ])],
    byte_off: u64,
) -> Result<&mut u8, SiftError> {
    let pg = payload_page(byte_off);
    let off = payload_off(byte_off);
    for (p, page) in pages.iter_mut() {
        if *p == pg {
            return Ok(&mut page_data_mut(page)[off]);
        }
    }
    Err(SiftError::Invariant {
        msg: format!("liveness byte {byte_off} not in registered page set"),
    })
}

/// Clears `dead_ranks` (ascending, within one unit) and sets SB dirty bit `sbidx`
/// atomically via `XlogGuard`.
pub fn live1_clear<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    sbidx: u32,
    dead_ranks: &[u64],
) -> Result<(), SiftError> {
    if dead_ranks.is_empty() {
        return Ok(());
    }
    let dirty_byte = SIFT_LIVE_HDR_SIZE as u64 + u64::from(sbidx / 8);
    let dirty_mask = 1u8 << (sbidx % 8);
    let bit0 = live_start_offset(run.nsb) * 8;
    let fused = payload_page(dirty_byte) == 0;
    if !fused {
        live_edit_range(host, rel, run, dirty_byte, dirty_byte, false, |pages| {
            *find_page_byte_mut(pages, dirty_byte)? |= dirty_mask;
            Ok(())
        })?;
    }
    let lo = (bit0 + dead_ranks[0]) / 8;
    let hi = (bit0 + dead_ranks[dead_ranks.len() - 1]) / 8;
    live_edit_range(host, rel, run, lo, hi, true, |pages| {
        if fused {
            *find_page_byte_mut(pages, dirty_byte)? |= dirty_mask;
        }
        let mut newly_cleared = 0u32;
        for &rank in dead_ranks {
            let bpos = bit0 + rank;
            let byte = find_page_byte_mut(pages, bpos / 8)?;
            let mask = 1u8 << (bpos % 8);
            if (*byte & mask) != 0 {
                *byte &= !mask;
                newly_cleared += 1;
            }
        }
        let hdr_page = &mut pages[0].1;
        let data = page_data_mut(hdr_page);
        let cur = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        data[4..8].copy_from_slice(&(cur + newly_cleared).to_le_bytes());
        Ok(())
    })
}

/// Unit descriptor for [`live1_audit`] / [`live1_repair`] (`SiftLiveUnit`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LiveUnit {
    pub sbidx: u32,
    pub nrows: u32,
    pub rank_base: u64,
}

/// Audit summary of a v1 LIVE run (`SiftLiveAudit`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LiveAudit {
    pub pages_damaged: u32,
    pub first_damaged: u32,
    pub units_lost: u32,
    pub cleared: u64,
    pub ndead_header: u64,
    pub pages_written: u32,
}

/// Audits a v1 LIVE run without trusting special spaces (`sift_live_audit`).
pub fn live1_audit<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    units: &[LiveUnit],
) -> Result<LiveAudit, SiftError> {
    run.check_hdr()?;
    let total = live_start_offset(run.nsb) + run.nbits.div_ceil(8);
    let mut full = Vec::with_capacity(total as usize);
    let mut audit = LiveAudit {
        first_damaged: BlockNo::INVALID.as_u32(),
        ..LiveAudit::default()
    };
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    for p in 0..run.npages {
        let blk = BlockNo::new(run.first.as_u32() + p);
        host.read_page(rel, blk.as_u32(), &mut raw)?;
        let used = page_used_bytes(&raw)?;
        let lo = payload_bytes(p);
        let want = ((lo + SIFT_PAGE_PAYLOAD as u64).min(total) - lo) as usize;
        if used < want {
            return Err(corrupt_index(format!(
                "LIVE block {} holds {used} bytes (need {want})",
                blk.as_u32()
            )));
        }
        if check_f1_page(blk, &raw, SiftPageType::Live, run.generation).is_err() {
            audit.pages_damaged += 1;
            if audit.first_damaged == BlockNo::INVALID.as_u32() {
                audit.first_damaged = blk.as_u32();
            }
        }
        let payload = page_payload(&raw)?;
        full.extend_from_slice(&payload[..want]);
    }
    let hdr = SiftLiveHeader::decode(&full[..SIFT_LIVE_HDR_SIZE])?;
    audit.ndead_header = u64::from(hdr.ndead);
    let start = live_start_offset(run.nsb) as usize;
    let dirty = &full[SIFT_LIVE_HDR_SIZE..SIFT_LIVE_HDR_SIZE + (run.nsb as usize).div_ceil(8)];
    let bits = &full[start..];

    let mut cleared = 0u64;
    for r in 0..run.nbits {
        let b = bits[(r / 8) as usize];
        if ((b >> (r % 8)) & 1) == 0 {
            cleared += 1;
        }
    }
    audit.cleared = cleared;

    for u in units {
        let mut any_dead = false;
        for r in u.rank_base..u.rank_base + u64::from(u.nrows) {
            if ((bits[(r / 8) as usize] >> (r % 8)) & 1) == 0 {
                any_dead = true;
                break;
            }
        }
        if any_dead && ((dirty[(u.sbidx / 8) as usize] >> (u.sbidx % 8)) & 1) == 0 {
            audit.units_lost += 1;
        }
    }
    Ok(audit)
}

/// Repairs damaged special spaces, missing dirty-SB bits, and header `ndead` (`sift_live_repair`).
pub fn live1_repair<H: Host>(
    host: &H,
    rel: RelHandle,
    run: &LiveRun,
    units: &[LiveUnit],
) -> Result<LiveAudit, SiftError> {
    let mut audit = live1_audit(host, rel, run, units)?;
    let total = live_start_offset(run.nsb) + run.nbits.div_ceil(8);
    let mut full = Vec::with_capacity(total as usize);
    let mut orig_pages: Vec<[u8; SIFT_RS_BLCKSZ]> = Vec::with_capacity(run.npages as usize);
    for p in 0..run.npages {
        let mut raw = [0u8; SIFT_RS_BLCKSZ];
        host.read_page(rel, run.first.as_u32() + p, &mut raw)?;
        let lo = payload_bytes(p);
        let want = ((lo + SIFT_PAGE_PAYLOAD as u64).min(total) - lo) as usize;
        full.extend_from_slice(&page_payload(&raw)?[..want]);
        orig_pages.push(raw);
    }
    let start = live_start_offset(run.nsb) as usize;
    let mut desired = full.clone();
    let hdr_bytes = SiftLiveHeader {
        nsb: run.nsb,
        ndead: audit.cleared as u32,
    }
    .encode();
    desired[..SIFT_LIVE_HDR_SIZE].copy_from_slice(&hdr_bytes);
    for u in units {
        let mut any_dead = false;
        for r in u.rank_base..u.rank_base + u64::from(u.nrows) {
            if ((desired[start + (r / 8) as usize] >> (r % 8)) & 1) == 0 {
                any_dead = true;
                break;
            }
        }
        if any_dead {
            desired[SIFT_LIVE_HDR_SIZE + (u.sbidx / 8) as usize] |= 1u8 << (u.sbidx % 8);
        }
    }

    for (p, orig) in orig_pages.iter().enumerate() {
        let blk = BlockNo::new(run.first.as_u32() + p as u32);
        let lo = payload_bytes(p as u32);
        let want = ((lo + SIFT_PAGE_PAYLOAD as u64).min(total) - lo) as usize;
        let mut rebuilt = [0u8; SIFT_RS_BLCKSZ];
        init_sift_page(
            &mut rebuilt,
            SiftPageType::Live as u16,
            0,
            0,
            run.generation,
        );
        page_data_mut(&mut rebuilt)[..want]
            .copy_from_slice(&desired[lo as usize..lo as usize + want]);
        set_page_used(&mut rebuilt, want as u16)?;
        if rebuilt != *orig {
            let mut tx = XlogGuard::start(host, rel)?;
            let slot = tx.register_full_page(blk, &rebuilt)?;
            let _ = slot;
            let _proof = tx.commit(&SiftPageValidator)?;
            audit.pages_written += 1;
        }
    }
    Ok(audit)
}

pub use crate::live2::{
    SiftLive2BoundEntry, SiftLive2BoundsHdr, SiftLive2Dead, SiftLive2Header, live2_bounds_cap,
    live2_bounds_checksum, live2_bounds_header, live2_bounds_read, live2_clear, live2_dead_all,
    live2_dead_fields, live2_dirty, live2_header, live2_region, live2_set_bounds, live2_set_dead,
    live2_write,
};
