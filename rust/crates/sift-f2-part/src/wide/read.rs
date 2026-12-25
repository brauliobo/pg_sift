//! Format 2.1 wide column-stream part reader (`src/col/f2/part/wide.c`).

use std::cell::RefCell;

use sift_f2_wire::page::{Crc32cHasher, crc32c, payload_bytes, payload_page};
use sift_f2_wire::tags::{SIFT_SEC_FLAG_INLINE, SiftSectionTag};
use sift_host::{RelHandle, SiftError};

use super::{
    SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_IDX_MAGIC,
    SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC, SiftWideAdaptiveMark,
    SiftWideBlockDesc, SiftWideChunkLoc, SiftWideGranIdx, SiftWideMeta, SiftWideNonGranSeg,
    SiftWideStreamHdr, SiftWideStreamLoc, WideIdxHdr,
};
use crate::container::{ByteRange, Part};
use crate::sec_comp::{SecCompAlg, host_decompress};
use crate::{PartHost, corrupt, range_within};

#[derive(Clone, Debug, Default)]
struct WideStreamDir {
    loaded: bool,
    hdr: SiftWideStreamHdr,
    blocks: Vec<SiftWideBlockDesc>,
}

/// Runtime opened Format 2.1 wide column-stream part (`SiftWidePart`).
///
/// Loads per-column stream directories strictly on demand so reading a subset
/// of columns touches ZERO blocks of unprojected columns.
#[derive(Clone, Debug)]
pub struct WidePart {
    pub meta: SiftWideMeta,
    pub streams: Vec<SiftWideStreamLoc>,
    dirs: RefCell<Vec<WideStreamDir>>,
    pub nongran: Vec<SiftWideNonGranSeg>,
    pub granules: Vec<SiftWideGranIdx>,
    pub chunks: Vec<SiftWideChunkLoc>,
    pub marks: Vec<SiftWideAdaptiveMark>,
}

#[inline]
fn stream_slot_of(stream_id: u32) -> usize {
    if stream_id == SIFT_WIDE_STREAM_HDR {
        0
    } else {
        (stream_id as usize) + 1
    }
}

impl WidePart {
    /// Opens a Format 2.1 wide part from its inline `SEC_WIDE_STREAMS` metadata
    /// and its `SFWI` footer index stored in the part's extents.
    pub fn open<H: PartHost>(host: &H, rel: RelHandle, part: &Part) -> Result<Self, SiftError> {
        let sec = part
            .section_tag(SiftSectionTag::SecWideStreams)
            .ok_or_else(|| corrupt("wide part is missing SEC_WIDE_STREAMS"))?;
        if sec.len as usize != SiftWideMeta::WIRE_SIZE || (sec.flags & SIFT_SEC_FLAG_INLINE) == 0 {
            return Err(corrupt(
                "wide part SEC_WIDE_STREAMS must be inline 80 bytes",
            ));
        }
        let m_off = sec.off as usize;
        let m = SiftWideMeta::decode(&part.inline_payload[m_off..m_off + SiftWideMeta::WIRE_SIZE])?;
        let mut check = m;
        check.crc32c = 0;
        let mut cbuf = [0u8; SiftWideMeta::WIRE_SIZE];
        check.encode(&mut cbuf)?;
        if m.magic != SIFT_WIDE_META_MAGIC
            || m.version < SIFT_WIDE_FORMAT_VER_1
            || m.version > SIFT_WIDE_FORMAT_VER
            || crc32c(&cbuf) != m.crc32c
        {
            return Err(corrupt("wide part SEC_WIDE_STREAMS metadata is corrupted"));
        }

        let total_pages: u64 = part.extents.iter().map(|e| u64::from(e.nblocks)).sum();
        if payload_bytes(total_pages) < m.phys_bytes
            || (m.idx_phys_len as usize) < WideIdxHdr::WIRE_SIZE
            || !range_within(m.idx_phys_off, m.idx_phys_len, m.phys_bytes)
        {
            return Err(corrupt("wide part extents do not cover physical bytes"));
        }

        let mut blob = vec![0u8; m.idx_phys_len as usize];
        part.read_phys_bytes(host, rel, m.idx_phys_off, &mut blob)?;
        let ih = WideIdxHdr::decode(&blob)?;
        if ih.magic != SIFT_WIDE_IDX_MAGIC
            || ih.version != m.version
            || ih.ngranules != m.ngranules
            || ih.nstreams != m.nstreams
        {
            return Err(corrupt("wide part footer index header is corrupted"));
        }

        let sz_sl = (ih.nstreams as usize + 1) * SiftWideStreamLoc::WIRE_SIZE;
        let sz_ng = (ih.n_nongran as usize) * SiftWideNonGranSeg::WIRE_SIZE;
        let sz_gr = (ih.ngranules as usize) * SiftWideGranIdx::WIRE_SIZE;
        let sz_ch = (ih.n_chunks as usize) * SiftWideChunkLoc::WIRE_SIZE;
        let sz_mk = (ih.n_marks as usize) * SiftWideAdaptiveMark::WIRE_SIZE;
        let expect_len = WideIdxHdr::WIRE_SIZE + sz_sl + sz_ng + sz_gr + sz_ch + sz_mk;
        if expect_len as u64 != m.idx_phys_len {
            return Err(corrupt("wide part footer index length mismatch"));
        }

        let mut hasher = Crc32cHasher::new();
        if ih.version >= SIFT_WIDE_FORMAT_VER {
            let mut ih_check = ih;
            ih_check.crc32c = 0;
            let mut hbuf = [0u8; WideIdxHdr::WIRE_SIZE];
            ih_check.encode(&mut hbuf);
            hasher.update(&hbuf);
        }
        hasher.update(&blob[WideIdxHdr::WIRE_SIZE..]);
        if hasher.finalize() != ih.crc32c {
            return Err(corrupt("wide part footer index checksum mismatch"));
        }

        let mut pos = WideIdxHdr::WIRE_SIZE;
        let streams = super::decode_wide_items(&blob, &mut pos, ih.nstreams as usize + 1)?;
        let nongran = super::decode_wide_items(&blob, &mut pos, ih.n_nongran as usize)?;
        let granules = super::decode_wide_items(&blob, &mut pos, ih.ngranules as usize)?;
        let chunks = super::decode_wide_items(&blob, &mut pos, ih.n_chunks as usize)?;
        let marks = super::decode_wide_items(&blob, &mut pos, ih.n_marks as usize)?;

        let dirs = vec![WideStreamDir::default(); ih.nstreams as usize + 1];
        Ok(Self {
            meta: m,
            streams,
            dirs: RefCell::new(dirs),
            nongran,
            granules,
            chunks,
            marks,
        })
    }

    #[inline]
    pub const fn disk_bytes(&self) -> u64 {
        self.meta.phys_bytes
    }

    fn ensure_stream_dir<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        stream_id: u32,
    ) -> Result<(SiftWideStreamHdr, Vec<SiftWideBlockDesc>), SiftError> {
        let slot = stream_slot_of(stream_id);
        if slot >= self.streams.len() {
            return Err(corrupt(format!("wide stream id {stream_id} out of range")));
        }
        {
            let dirs = self.dirs.borrow();
            if dirs[slot].loaded {
                return Ok((dirs[slot].hdr, dirs[slot].blocks.clone()));
            }
        }

        let loc = self.streams[slot];
        if (loc.phys_len as usize) < SiftWideStreamHdr::WIRE_SIZE
            || !range_within(loc.phys_off, loc.phys_len, self.meta.phys_bytes)
        {
            return Err(corrupt(format!(
                "wide stream {stream_id} extent range invalid"
            )));
        }
        let mut hbuf = [0u8; SiftWideStreamHdr::WIRE_SIZE];
        part.read_phys_bytes(host, rel, loc.phys_off, &mut hbuf)?;
        let hdr = SiftWideStreamHdr::decode(&hbuf)?;
        if hdr.magic != SIFT_WIDE_STREAM_MAGIC
            || hdr.version != self.meta.version
            || hdr.stream_id != stream_id
        {
            return Err(corrupt(format!(
                "wide stream {stream_id} has invalid header"
            )));
        }
        let dir_bytes = (hdr.nblocks as usize) * SiftWideBlockDesc::WIRE_SIZE;
        if (SiftWideStreamHdr::WIRE_SIZE + dir_bytes) as u64 > loc.phys_len
            || u64::from(hdr.nblocks) * u64::from(self.meta.block_size) < hdr.raw_bytes
        {
            return Err(corrupt(format!(
                "wide stream {stream_id} block directory invalid"
            )));
        }
        let mut dbuf = vec![0u8; dir_bytes];
        if dir_bytes > 0 {
            part.read_phys_bytes(
                host,
                rel,
                loc.phys_off + SiftWideStreamHdr::WIRE_SIZE as u64,
                &mut dbuf,
            )?;
        }

        let mut hcheck = hdr;
        hcheck.crc32c = 0;
        let mut hcheck_buf = [0u8; SiftWideStreamHdr::WIRE_SIZE];
        hcheck.encode(&mut hcheck_buf);
        let mut hasher = Crc32cHasher::new();
        hasher.update(&hcheck_buf);
        if hdr.version >= SIFT_WIDE_FORMAT_VER && dir_bytes > 0 {
            hasher.update(&dbuf);
        }
        if hasher.finalize() != hdr.crc32c {
            return Err(corrupt(format!(
                "wide stream {stream_id} header checksum mismatch"
            )));
        }

        let mut blocks = Vec::with_capacity(hdr.nblocks as usize);
        for i in 0..(hdr.nblocks as usize) {
            let off = i * SiftWideBlockDesc::WIRE_SIZE;
            blocks.push(SiftWideBlockDesc::decode(
                &dbuf[off..off + SiftWideBlockDesc::WIRE_SIZE],
            )?);
        }

        let mut dirs = self.dirs.borrow_mut();
        dirs[slot] = WideStreamDir {
            loaded: true,
            hdr,
            blocks: blocks.clone(),
        };
        Ok((hdr, blocks))
    }

    fn load_block<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        loc: SiftWideStreamLoc,
        bd: &SiftWideBlockDesc,
        block_idx: u32,
    ) -> Result<Vec<u8>, SiftError> {
        let phys_off = loc.phys_off + bd.file_off;
        if bd.raw_len > self.meta.block_size
            || !range_within(bd.file_off, u64::from(bd.comp_len), loc.phys_len)
        {
            return Err(corrupt(format!("wide block {block_idx} bounds invalid")));
        }
        let mut out = vec![0u8; bd.raw_len as usize];
        match SecCompAlg::from_u16(bd.alg) {
            Some(SecCompAlg::None) => {
                if bd.comp_len != bd.raw_len {
                    return Err(corrupt(format!(
                        "wide block {block_idx} uncompressed length mismatch"
                    )));
                }
                part.read_phys_bytes(host, rel, phys_off, &mut out)?;
                if crc32c(&out) != bd.crc32c {
                    return Err(corrupt(format!("wide block {block_idx} CRC mismatch")));
                }
                Ok(out)
            }
            Some(alg @ (SecCompAlg::Lz4 | SecCompAlg::Zstd)) => {
                let mut comp = vec![0u8; bd.comp_len as usize];
                part.read_phys_bytes(host, rel, phys_off, &mut comp)?;
                if crc32c(&comp) != bd.crc32c {
                    return Err(corrupt(format!(
                        "wide block {block_idx} compressed CRC mismatch"
                    )));
                }
                host_decompress(
                    host,
                    alg,
                    &comp,
                    &mut out,
                    SiftSectionTag::SecWideStreams as u16,
                    Some(block_idx),
                )?;
                Ok(out)
            }
            None => Err(corrupt(format!(
                "wide block {block_idx} has unknown compression alg {}",
                bd.alg
            ))),
        }
    }

    fn read_stream_span<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        stream_id: u32,
        mut raw_off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        let (hdr, blocks) = self.ensure_stream_dir(host, rel, part, stream_id)?;
        if !range_within(raw_off, dst.len() as u64, hdr.raw_bytes) {
            return Err(corrupt(format!(
                "wide stream {stream_id} read past {} bytes",
                hdr.raw_bytes
            )));
        }
        let loc = self.streams[stream_slot_of(stream_id)];
        let bs = u64::from(self.meta.block_size);
        let mut out_pos = 0usize;
        let mut rem = dst.len();
        while rem > 0 {
            let bidx = (raw_off / bs) as u32;
            let boff = (raw_off % bs) as usize;
            let take = rem.min(self.meta.block_size as usize - boff);
            let bd = blocks
                .get(bidx as usize)
                .ok_or_else(|| corrupt("wide block index out of range"))?;
            let decoded = self.load_block(host, rel, part, loc, bd, bidx)?;
            dst[out_pos..out_pos + take].copy_from_slice(&decoded[boff..boff + take]);
            raw_off += take as u64;
            out_pos += take;
            rem -= take;
        }
        Ok(())
    }

    /// Reads logical bytes `[off, off + dst.len())` by touching ONLY the streams
    /// whose chunks overlap the requested byte interval.
    pub fn read_bytes<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        dst.fill(0);
        let end = off + dst.len() as u64;
        for ng in &self.nongran {
            let s_lo = off.max(ng.virt_off);
            let s_hi = end.min(ng.virt_off + ng.len);
            if s_lo < s_hi {
                let d0 = (s_lo - off) as usize;
                let dlen = (s_hi - s_lo) as usize;
                self.read_stream_span(
                    host,
                    rel,
                    part,
                    SIFT_WIDE_STREAM_HDR,
                    ng.hdr_raw_off + (s_lo - ng.virt_off),
                    &mut dst[d0..d0 + dlen],
                )?;
            }
        }
        if self.granules.is_empty()
            || end <= self.meta.granules_sec_off
            || off >= self.meta.granules_sec_off + self.meta.granules_sec_len
        {
            return Ok(());
        }
        let lo = self
            .granules
            .partition_point(|gi| gi.virt_off + u64::from(gi.data_len) <= off);
        for gi in &self.granules[lo..] {
            if gi.virt_off >= end {
                break;
            }
            let g_lo = off.max(gi.virt_off);
            let g_hi = end.min(gi.virt_off + u64::from(gi.data_len));
            if g_lo >= g_hi {
                continue;
            }
            let rel_lo = (g_lo - gi.virt_off) as u32;
            let rel_hi = (g_hi - gi.virt_off) as u32;
            if rel_lo < gi.hdr_len {
                let h_hi = rel_hi.min(gi.hdr_len);
                let d0 = (g_lo - off) as usize;
                let dlen = (h_hi - rel_lo) as usize;
                self.read_stream_span(
                    host,
                    rel,
                    part,
                    SIFT_WIDE_STREAM_HDR,
                    gi.hdr_raw_off + u64::from(rel_lo),
                    &mut dst[d0..d0 + dlen],
                )?;
            }
            if rel_hi <= gi.hdr_len || gi.nchunks_stored == 0 {
                continue;
            }
            let cbase = gi.chunk_base as usize;
            let cs = &self.chunks[cbase..cbase + gi.nchunks_stored as usize];
            let first = cs.partition_point(|c| c.virt_off + c.len <= rel_lo);
            for cl in &cs[first..] {
                if cl.virt_off >= rel_hi {
                    break;
                }
                let c_lo = rel_lo.max(cl.virt_off);
                let c_hi = rel_hi.min(cl.virt_off + cl.len);
                if c_lo < c_hi {
                    let d0 = ((gi.virt_off + u64::from(c_lo)) - off) as usize;
                    let dlen = (c_hi - c_lo) as usize;
                    self.read_stream_span(
                        host,
                        rel,
                        part,
                        u32::from(cl.stream_id),
                        cl.raw_off + u64::from(c_lo - cl.virt_off),
                        &mut dst[d0..d0 + dlen],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Reads multiple logical ranges, sorting stream pieces by `(stream_id, raw_off)`
    /// for sequential column-major I/O.
    pub fn read_ranges<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        ranges: &[ByteRange],
        dst_base: &mut [u8],
    ) -> Result<(), SiftError> {
        if ranges.len() == 1 {
            let r = ranges[0];
            let d0 = r.dst_off as usize;
            return self.read_bytes(
                host,
                rel,
                part,
                r.off,
                &mut dst_base[d0..d0 + r.len as usize],
            );
        }
        #[derive(Copy, Clone)]
        struct Piece {
            stream_id: u32,
            raw_off: u64,
            len: u32,
            dst_off: u32,
        }
        let mut pieces: Vec<Piece> = Vec::with_capacity(ranges.len() * 2);
        for &r in ranges {
            if r.len == 0 {
                continue;
            }
            let off = r.off;
            let end = off + u64::from(r.len);
            if off < self.meta.granules_sec_off
                || end > self.meta.granules_sec_off + self.meta.granules_sec_len
            {
                let d0 = r.dst_off as usize;
                self.read_bytes(host, rel, part, off, &mut dst_base[d0..d0 + r.len as usize])?;
                continue;
            }
            let lo = self
                .granules
                .partition_point(|gi| gi.virt_off + u64::from(gi.data_len) <= off);
            let Some(gi) = self.granules.get(lo) else {
                continue;
            };
            if end > gi.virt_off + u64::from(gi.data_len) {
                let d0 = r.dst_off as usize;
                self.read_bytes(host, rel, part, off, &mut dst_base[d0..d0 + r.len as usize])?;
                continue;
            }
            let d0 = r.dst_off as usize;
            dst_base[d0..d0 + r.len as usize].fill(0);
            let rel_lo = (off - gi.virt_off) as u32;
            let rel_hi = (end - gi.virt_off) as u32;
            if rel_lo < gi.hdr_len {
                let h_hi = rel_hi.min(gi.hdr_len);
                pieces.push(Piece {
                    stream_id: SIFT_WIDE_STREAM_HDR,
                    raw_off: gi.hdr_raw_off + u64::from(rel_lo),
                    len: h_hi - rel_lo,
                    dst_off: r.dst_off,
                });
            }
            if rel_hi > gi.hdr_len && gi.nchunks_stored > 0 {
                let cbase = gi.chunk_base as usize;
                let cs = &self.chunks[cbase..cbase + gi.nchunks_stored as usize];
                let first = cs.partition_point(|c| c.virt_off + c.len <= rel_lo);
                for cl in &cs[first..] {
                    if cl.virt_off >= rel_hi {
                        break;
                    }
                    let c_lo = rel_lo.max(cl.virt_off);
                    let c_hi = rel_hi.min(cl.virt_off + cl.len);
                    if c_lo < c_hi {
                        pieces.push(Piece {
                            stream_id: u32::from(cl.stream_id),
                            raw_off: cl.raw_off + u64::from(c_lo - cl.virt_off),
                            len: c_hi - c_lo,
                            dst_off: r.dst_off + (c_lo - rel_lo),
                        });
                    }
                }
            }
        }
        pieces.sort_by_key(|p| (p.stream_id, p.raw_off));
        for p in pieces {
            let d0 = p.dst_off as usize;
            self.read_stream_span(
                host,
                rel,
                part,
                p.stream_id,
                p.raw_off,
                &mut dst_base[d0..d0 + p.len as usize],
            )?;
        }
        Ok(())
    }

    /// Collects sorted deduplicated logical stream pages covering `want` columns
    /// across `granule_spans` (`sift_wide_prefetch_pages`).
    pub fn prefetch_pages<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        granule_spans: &[[u32; 2]],
        want_cols: Option<&[bool]>,
        want_tids: bool,
        max_pages: usize,
    ) -> Result<Vec<u64>, SiftError> {
        if granule_spans.is_empty() || max_pages == 0 || self.meta.block_size == 0 {
            return Ok(Vec::new());
        }
        let bs = u64::from(self.meta.block_size);
        let mut pspans: Vec<(u64, u64)> = Vec::new();
        for &[lo, hi] in granule_spans {
            for g in lo..hi.min(self.granules.len() as u32) {
                let gi = &self.granules[g as usize];
                let cbase = gi.chunk_base as usize;
                let cs = &self.chunks[cbase..cbase + gi.nchunks_stored as usize];
                for cl in cs {
                    if cl.len == 0 {
                        continue;
                    }
                    let sid = u32::from(cl.stream_id);
                    if let Some(want) = want_cols {
                        if sid == 0 {
                            if !want_tids {
                                continue;
                            }
                        } else if ((sid - 1) as usize) < want.len() && !want[(sid - 1) as usize] {
                            continue;
                        }
                    }
                    let (hdr, blocks) = self.ensure_stream_dir(host, rel, part, sid)?;
                    if hdr.nblocks == 0 {
                        continue;
                    }
                    let b_lo = (cl.raw_off / bs) as u32;
                    let b_hi = ((cl.raw_off + u64::from(cl.len) - 1) / bs)
                        .min(u64::from(hdr.nblocks - 1)) as u32;
                    let slot = stream_slot_of(sid);
                    for b in b_lo..=b_hi {
                        let bd = &blocks[b as usize];
                        if bd.comp_len == 0 {
                            continue;
                        }
                        let poff = self.streams[slot].phys_off + bd.file_off;
                        pspans.push((
                            payload_page(poff),
                            payload_page(poff + u64::from(bd.comp_len) - 1),
                        ));
                    }
                }
            }
        }
        if pspans.is_empty() {
            return Ok(Vec::new());
        }
        pspans.sort_unstable();
        let mut out = Vec::new();
        let (mut r0, mut r1) = pspans[0];
        for &(s0, s1) in &pspans[1..] {
            if s0 <= r1 + 1 {
                r1 = r1.max(s1);
            } else {
                for p in r0..=r1 {
                    if out.len() >= max_pages {
                        return Ok(out);
                    }
                    out.push(p);
                }
                r0 = s0;
                r1 = s1;
            }
        }
        for p in r0..=r1 {
            if out.len() >= max_pages {
                break;
            }
            out.push(p);
        }
        Ok(out)
    }

    /// Full `sift.check()` verification of every wide stream, block checksum,
    /// decompression, and chunk reference (`sift_wide_check`).
    pub fn check<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
    ) -> Result<(), SiftError> {
        if self.meta.block_size != SIFT_WIDE_BLOCK_SIZE {
            return Err(corrupt("wide part block size must be 65536"));
        }
        for slot in 0..self.streams.len() {
            if self.streams[slot].phys_len == 0 {
                continue;
            }
            let sid = if slot == 0 {
                SIFT_WIDE_STREAM_HDR
            } else {
                (slot - 1) as u32
            };
            let (hdr, blocks) = self.ensure_stream_dir(host, rel, part, sid)?;
            let data_base = (SiftWideStreamHdr::WIRE_SIZE
                + (hdr.nblocks as usize) * SiftWideBlockDesc::WIRE_SIZE)
                as u64;
            let mut raw_total = 0u64;
            for (bidx, bd) in blocks.iter().enumerate() {
                let bidx_u32 = bidx as u32;
                if bd.file_off < data_base
                    || (bidx_u32 + 1 < hdr.nblocks && bd.raw_len != self.meta.block_size)
                {
                    return Err(corrupt(format!(
                        "wide stream {sid} block {bidx} invalid offset or length"
                    )));
                }
                let decoded = self.load_block(host, rel, part, self.streams[slot], bd, bidx_u32)?;
                raw_total += decoded.len() as u64;
            }
            if raw_total != hdr.raw_bytes {
                return Err(corrupt(format!(
                    "wide stream {sid} raw bytes mismatch: {raw_total} vs {}",
                    hdr.raw_bytes
                )));
            }
        }
        let dirs = self.dirs.borrow();
        for (i, cl) in self.chunks.iter().enumerate() {
            if cl.len == 0 {
                continue;
            }
            let slot = stream_slot_of(u32::from(cl.stream_id));
            if slot >= dirs.len()
                || !dirs[slot].loaded
                || !range_within(cl.raw_off, u64::from(cl.len), dirs[slot].hdr.raw_bytes)
            {
                return Err(corrupt(format!(
                    "wide chunk {i} exceeds stream {} raw bytes",
                    cl.stream_id
                )));
            }
        }
        Ok(())
    }
}
