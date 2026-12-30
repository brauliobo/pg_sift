//! Format 2.1 wide column-stream part reader (`src/col/f2/part/wide.c`).

use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
use sift_page::ByteSource;

use super::{
    SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC,
    SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC, SiftWideAdaptiveMark, SiftWideBlockDesc, SiftWideChunkLoc,
    SiftWideGranIdx, SiftWideMeta, SiftWideNonGranSeg, SiftWideStreamHdr, SiftWideStreamLoc, WideIdxHdr,
};
use crate::sec_comp::{SecCompAlg, host_decompress};
use crate::{Codecs, corrupt, range_within};

#[derive(Debug)]
struct StreamDir {
    hdr: SiftWideStreamHdr,
    blocks: Vec<SiftWideBlockDesc>,
}

#[derive(Debug)]
struct DecodedBlock {
    slot: usize,
    index: usize,
    bytes: Vec<u8>,
}

/// The body of a wide part: one stream of blocks per column. The directory of a stream is read
/// when the stream is first used, so columns that are not read cost nothing.
#[derive(Debug)]
pub(crate) struct WidePart {
    meta: SiftWideMeta,
    streams: Vec<SiftWideStreamLoc>,
    dirs: Vec<Option<StreamDir>>,
    recent: Option<DecodedBlock>,
    nongran: Vec<SiftWideNonGranSeg>,
    granules: Vec<SiftWideGranIdx>,
    chunks: Vec<SiftWideChunkLoc>,
}

#[inline]
fn stream_slot_of(stream_id: u32) -> usize {
    if stream_id == SIFT_WIDE_STREAM_HDR { 0 } else { (stream_id as usize) + 1 }
}

impl WidePart {
    /// `meta` is the section that describes the streams, `phys` the pages of the part.
    pub(crate) fn open(meta: &[u8], phys: &mut dyn ByteSource) -> Result<Self, SiftError> {
        let m = SiftWideMeta::decode(meta)?;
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

        if phys.len() < m.phys_bytes
            || (m.idx_phys_len as usize) < WideIdxHdr::WIRE_SIZE
            || !range_within(m.idx_phys_off, m.idx_phys_len, m.phys_bytes)
        {
            return Err(corrupt("wide part extents do not cover physical bytes"));
        }

        let mut blob = vec![0u8; m.idx_phys_len as usize];
        phys.read(m.idx_phys_off, &mut blob)?;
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
        let nongran: Vec<SiftWideNonGranSeg> = super::decode_wide_items(&blob, &mut pos, ih.n_nongran as usize)?;
        let granules: Vec<SiftWideGranIdx> = super::decode_wide_items(&blob, &mut pos, ih.ngranules as usize)?;
        let chunks: Vec<SiftWideChunkLoc> = super::decode_wide_items(&blob, &mut pos, ih.n_chunks as usize)?;
        let _marks: Vec<SiftWideAdaptiveMark> = super::decode_wide_items(&blob, &mut pos, ih.n_marks as usize)?;

        let ends = |at: u64, len: u64| at.checked_add(len).is_some();
        let addressable = m.block_size > 0
            && ends(m.granules_sec_off, m.granules_sec_len)
            && nongran.iter().all(|s| ends(s.virt_off, s.len) && ends(s.hdr_raw_off, s.len))
            && granules.iter().all(|g| ends(g.virt_off, g.data_len.into()) && ends(g.hdr_raw_off, g.hdr_len.into()))
            && chunks.iter().all(|c| c.virt_off.checked_add(c.len).is_some() && ends(c.raw_off, c.len.into()));
        if !addressable {
            return Err(corrupt("wide part footer index names bytes past the end of its streams"));
        }

        let dirs = streams.iter().map(|_| None).collect();
        Ok(Self { meta: m, streams, dirs, recent: None, nongran, granules, chunks })
    }

    /// Loads the directory of a stream and returns its slot.
    fn load_dir(&mut self, phys: &mut dyn ByteSource, stream_id: u32) -> Result<usize, SiftError> {
        let slot = stream_slot_of(stream_id);
        match self.dirs.get(slot) {
            None => return Err(corrupt(format!("wide stream id {stream_id} out of range"))),
            Some(Some(_)) => return Ok(slot),
            Some(None) => {}
        }
        let loc = self.streams[slot];
        if (loc.phys_len as usize) < SiftWideStreamHdr::WIRE_SIZE
            || !range_within(loc.phys_off, loc.phys_len, self.meta.phys_bytes)
        {
            return Err(corrupt(format!("wide stream {stream_id} extent range invalid")));
        }
        let mut hbuf = [0u8; SiftWideStreamHdr::WIRE_SIZE];
        phys.read(loc.phys_off, &mut hbuf)?;
        let hdr = SiftWideStreamHdr::decode(&hbuf)?;
        if hdr.magic != SIFT_WIDE_STREAM_MAGIC || hdr.version != self.meta.version || hdr.stream_id != stream_id {
            return Err(corrupt(format!("wide stream {stream_id} has invalid header")));
        }
        let dir_bytes = (hdr.nblocks as usize) * SiftWideBlockDesc::WIRE_SIZE;
        if (SiftWideStreamHdr::WIRE_SIZE + dir_bytes) as u64 > loc.phys_len
            || u64::from(hdr.nblocks) * u64::from(self.meta.block_size) < hdr.raw_bytes
        {
            return Err(corrupt(format!("wide stream {stream_id} block directory invalid")));
        }
        let mut dbuf = vec![0u8; dir_bytes];
        phys.read(loc.phys_off + SiftWideStreamHdr::WIRE_SIZE as u64, &mut dbuf)?;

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
            return Err(corrupt(format!("wide stream {stream_id} header checksum mismatch")));
        }

        let blocks = super::decode_wide_items(&dbuf, &mut 0, hdr.nblocks as usize)?;
        self.dirs[slot] = Some(StreamDir { hdr, blocks });
        Ok(slot)
    }

    fn dir(&self, slot: usize) -> Result<&StreamDir, SiftError> {
        let dir = self.dirs.get(slot).and_then(Option::as_ref);
        dir.ok_or_else(|| corrupt(format!("wide stream slot {slot} is not loaded")))
    }

    fn load_block<C: Codecs>(
        &self,
        codecs: &C,
        phys: &mut dyn ByteSource,
        slot: usize,
        block_idx: usize,
    ) -> Result<Vec<u8>, SiftError> {
        let loc = self.streams[slot];
        let bd = self.dir(slot)?.blocks.get(block_idx);
        let bd = bd.ok_or_else(|| corrupt("wide block index out of range"))?;
        if bd.raw_len > self.meta.block_size || !range_within(bd.file_off, u64::from(bd.comp_len), loc.phys_len) {
            return Err(corrupt(format!("wide block {block_idx} bounds invalid")));
        }
        let phys_off = loc.phys_off + bd.file_off;
        let mut out = vec![0u8; bd.raw_len as usize];
        match SecCompAlg::from_u16(bd.alg) {
            Some(SecCompAlg::None) => {
                if bd.comp_len != bd.raw_len {
                    return Err(corrupt(format!("wide block {block_idx} uncompressed length mismatch")));
                }
                phys.read(phys_off, &mut out)?;
                if crc32c(&out) != bd.crc32c {
                    return Err(corrupt(format!("wide block {block_idx} CRC mismatch")));
                }
                Ok(out)
            }
            Some(alg @ (SecCompAlg::Lz4 | SecCompAlg::Zstd)) => {
                let mut comp = vec![0u8; bd.comp_len as usize];
                phys.read(phys_off, &mut comp)?;
                if crc32c(&comp) != bd.crc32c {
                    return Err(corrupt(format!("wide block {block_idx} compressed CRC mismatch")));
                }
                host_decompress(
                    codecs,
                    alg,
                    &comp,
                    &mut out,
                    SiftSectionTag::SecWideStreams as u16,
                    Some(block_idx as u32),
                )?;
                Ok(out)
            }
            None => Err(corrupt(format!("wide block {block_idx} has unknown compression alg {}", bd.alg))),
        }
    }

    fn read_stream<C: Codecs>(
        &mut self,
        codecs: &C,
        phys: &mut dyn ByteSource,
        stream_id: u32,
        raw_off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        let slot = self.load_dir(phys, stream_id)?;
        let raw_bytes = self.dir(slot)?.hdr.raw_bytes;
        if !range_within(raw_off, dst.len() as u64, raw_bytes) {
            return Err(corrupt(format!("wide stream {stream_id} read past {raw_bytes} bytes")));
        }
        let size = self.meta.block_size as usize;
        let (mut index, mut at) = ((raw_off / size as u64) as usize, (raw_off % size as u64) as usize);
        let mut rest = dst;
        while !rest.is_empty() {
            let (part, later) = rest.split_at_mut(rest.len().min(size - at));
            let bytes = self.block(codecs, phys, slot, index)?.get(at..at + part.len());
            part.copy_from_slice(bytes.ok_or_else(|| corrupt(format!("wide block {index} is short")))?);
            (index, at, rest) = (index + 1, 0, later);
        }
        Ok(())
    }

    /// The decoded bytes of a block. The last one is kept, as neighbouring chunks share blocks.
    fn block<C: Codecs>(
        &mut self,
        codecs: &C,
        phys: &mut dyn ByteSource,
        slot: usize,
        index: usize,
    ) -> Result<&[u8], SiftError> {
        let kept = self.recent.take().filter(|block| (block.slot, block.index) == (slot, index));
        let block = match kept {
            Some(block) => block,
            None => DecodedBlock { slot, index, bytes: self.load_block(codecs, phys, slot, index)? },
        };
        Ok(&self.recent.insert(block).bytes)
    }

    /// Reads logical bytes `[off, off + dst.len())` by touching ONLY the streams
    /// whose chunks overlap the requested byte interval.
    pub(crate) fn read<C: Codecs>(
        &mut self,
        codecs: &C,
        phys: &mut dyn ByteSource,
        off: u64,
        dst: &mut [u8],
    ) -> Result<(), SiftError> {
        if dst.is_empty() {
            return Ok(());
        }
        dst.fill(0);
        let end = off + dst.len() as u64;
        for i in 0..self.nongran.len() {
            let ng = self.nongran[i];
            let s_lo = off.max(ng.virt_off);
            let s_hi = end.min(ng.virt_off + ng.len);
            if s_lo < s_hi {
                let d0 = (s_lo - off) as usize;
                let dlen = (s_hi - s_lo) as usize;
                self.read_stream(
                    codecs,
                    phys,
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
        let lo = self.granules.partition_point(|gi| gi.virt_off + u64::from(gi.data_len) <= off);
        for g in lo..self.granules.len() {
            let gi = self.granules[g];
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
                self.read_stream(
                    codecs,
                    phys,
                    SIFT_WIDE_STREAM_HDR,
                    gi.hdr_raw_off + u64::from(rel_lo),
                    &mut dst[d0..d0 + dlen],
                )?;
            }
            if rel_hi <= gi.hdr_len || gi.nchunks_stored == 0 {
                continue;
            }
            let cbase = gi.chunk_base as usize;
            let end_chunk = cbase + gi.nchunks_stored as usize;
            let Some(cs) = self.chunks.get(cbase..end_chunk) else {
                return Err(corrupt(format!("wide granule {g} names chunks past the index")));
            };
            let first = cbase + cs.partition_point(|c| c.virt_off + c.len <= rel_lo);
            for c in first..end_chunk {
                let cl = self.chunks[c];
                if cl.virt_off >= rel_hi {
                    break;
                }
                let c_lo = rel_lo.max(cl.virt_off);
                let c_hi = rel_hi.min(cl.virt_off + cl.len);
                if c_lo < c_hi {
                    let d0 = ((gi.virt_off + u64::from(c_lo)) - off) as usize;
                    let dlen = (c_hi - c_lo) as usize;
                    self.read_stream(
                        codecs,
                        phys,
                        u32::from(cl.stream_id),
                        cl.raw_off + u64::from(c_lo - cl.virt_off),
                        &mut dst[d0..d0 + dlen],
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Reads every block of every stream and checks that each chunk lies in its stream.
    pub(crate) fn check<C: Codecs>(&mut self, codecs: &C, phys: &mut dyn ByteSource) -> Result<(), SiftError> {
        if self.meta.block_size != SIFT_WIDE_BLOCK_SIZE {
            return Err(corrupt("wide part block size must be 65536"));
        }
        for slot in 0..self.streams.len() {
            if self.streams[slot].phys_len > 0 {
                self.check_stream(codecs, phys, slot)?;
            }
        }
        for (i, cl) in self.chunks.iter().enumerate().filter(|(_, cl)| cl.len > 0) {
            let dir = self.dir(stream_slot_of(u32::from(cl.stream_id)))?;
            if !range_within(cl.raw_off, u64::from(cl.len), dir.hdr.raw_bytes) {
                return Err(corrupt(format!("wide chunk {i} exceeds stream {} raw bytes", cl.stream_id)));
            }
        }
        Ok(())
    }

    fn check_stream<C: Codecs>(&mut self, codecs: &C, phys: &mut dyn ByteSource, slot: usize) -> Result<(), SiftError> {
        let stream_id = slot.checked_sub(1).map_or(SIFT_WIDE_STREAM_HDR, |id| id as u32);
        self.load_dir(phys, stream_id)?;
        let dir = self.dir(slot)?;
        let (last, raw_bytes) = (dir.blocks.len().saturating_sub(1), dir.hdr.raw_bytes);
        let data = (SiftWideStreamHdr::WIRE_SIZE + dir.blocks.len() * SiftWideBlockDesc::WIRE_SIZE) as u64;
        let whole = self.meta.block_size;
        let fits = |(i, bd): (usize, &SiftWideBlockDesc)| bd.file_off >= data && (i == last || bd.raw_len == whole);
        if let Some(bad) = dir.blocks.iter().enumerate().position(|block| !fits(block)) {
            return Err(corrupt(format!("wide stream {stream_id} block {bad} invalid offset or length")));
        }
        let mut total = 0;
        for index in 0..dir.blocks.len() {
            total += self.load_block(codecs, phys, slot, index)?.len() as u64;
        }
        if total != raw_bytes {
            return Err(corrupt(format!("wide stream {stream_id} raw bytes mismatch: {total} vs {raw_bytes}")));
        }
        Ok(())
    }
}
