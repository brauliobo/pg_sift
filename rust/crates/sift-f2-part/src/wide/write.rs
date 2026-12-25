//! Format 2.1 wide column-stream part writer (`src/col/f2/part/wide_write.c`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_wire::page::{
    BLCKSZ, Crc32cHasher, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType, crc32c, payload_bytes,
    payload_pages,
};
use sift_f2_wire::tags::{
    SIFT_PART_F21_WIDE, SIFT_PART_FLAG_SCOPE, SIFT_PARTHDR_VERSION_2_1, SIFT_SEC_FLAG_INLINE,
    SIFT_SEC_FLAG_REQUIRED, SiftPartHeaderData, SiftSecDirEntry, SiftSectionTag,
};
use sift_granule::{
    CHUNK_COMPRESSED, CHUNK_REF_SIZE, GRANULE_DESC_SIZE, GRANULE_HDR_PREFIX, GranuleDesc,
};
use sift_host::{CommitProof, RelHandle, SiftError};

use super::{
    SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_DEFAULT_GRANULE_BYTES, SIFT_WIDE_FORMAT_VER,
    SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_MIN_COLS,
    SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC, SiftWideAdaptiveMark, SiftWideBlockDesc,
    SiftWideChunkLoc, SiftWideGranIdx, SiftWideMeta, SiftWideNonGranSeg, SiftWideStreamHdr,
    SiftWideStreamLoc, WideIdxHdr,
};
use crate::container::{
    PartWriteOpts, PartWriteResult, SecInput, build_header_page, inline_small_sections,
    layout_sections, write_overflow_extlist,
};
use crate::extlist::{PageAlloc, SiftExtent, alloc_stream_extents};
use crate::sec_comp::{SecCompAlg, host_compress, prepare_sections};
use crate::{PartHost, corrupt, invalid, le, rup8, write_pages_xlog};

/// Options for [`write_wide_part`].
#[derive(Clone, Debug)]
pub struct WideWriteOpts {
    pub part: PartWriteOpts,
    /// `SFWP` version (`1`, `2`, or `3`; defaults to `3`).
    pub wide_version: u16,
    /// Adaptive mark byte target (defaults to `SIFT_WIDE_DEFAULT_GRANULE_BYTES`).
    pub granule_bytes_target: u32,
}

impl Default for WideWriteOpts {
    fn default() -> Self {
        Self {
            part: PartWriteOpts {
                version: SIFT_PARTHDR_VERSION_2_1,
                fmt21_flags: SIFT_PART_F21_WIDE,
                ..PartWriteOpts::default()
            },
            wide_version: SIFT_WIDE_FORMAT_VER,
            granule_bytes_target: SIFT_WIDE_DEFAULT_GRANULE_BYTES,
        }
    }
}

/// Returns whether a part write should automatically select Format 2.1 wide layout.
pub fn wide_should_write(
    opts: &PartWriteOpts,
    secs: &[SecInput],
    inline_stream: bool,
    stream_bytes: u64,
) -> bool {
    if opts.version < SIFT_PARTHDR_VERSION_2_1
        || inline_stream
        || stream_bytes == 0
        || (opts.flags & SIFT_PART_FLAG_SCOPE) != 0
        || opts.ngranules == 0
        || opts.ncols == 0
    {
        return false;
    }
    if (opts.fmt21_flags & SIFT_PART_F21_WIDE) == 0
        && (opts.level < 1 || opts.ncols < SIFT_WIDE_MIN_COLS)
    {
        return false;
    }
    let gdir = secs
        .iter()
        .find(|s| s.tag == SiftSectionTag::SecGranuleDir as u16);
    let grans = secs
        .iter()
        .find(|s| s.tag == SiftSectionTag::SecGranules as u16);
    match (gdir, grans) {
        (Some(gd), Some(gr)) => {
            !gr.inline_in_header && gd.data.len() == (opts.ngranules as usize) * GRANULE_DESC_SIZE
        }
        _ => false,
    }
}

struct WideStreamAccum {
    stream_id: u32,
    raw_bytes: u64,
    raw_buf: Vec<u8>,
    compress_block: bool,
    blocks: Vec<(SiftWideBlockDesc, Vec<u8>)>,
}

impl WideStreamAccum {
    fn new(stream_id: u32) -> Self {
        Self {
            stream_id,
            raw_bytes: 0,
            raw_buf: Vec::new(),
            compress_block: false,
            blocks: Vec::new(),
        }
    }

    fn append<H: PartHost>(&mut self, host: &H, mut data: &[u8], already_compressed: bool) {
        let bs = SIFT_WIDE_BLOCK_SIZE as usize;
        while !data.is_empty() {
            let take = data.len().min(bs - self.raw_buf.len());
            self.raw_buf.extend_from_slice(&data[..take]);
            self.compress_block |= !already_compressed;
            self.raw_bytes += take as u64;
            data = &data[take..];
            if self.raw_buf.len() == bs {
                self.flush(host);
            }
        }
    }

    fn flush<H: PartHost>(&mut self, host: &H) {
        if self.raw_buf.is_empty() {
            return;
        }
        let raw_len = self.raw_buf.len() as u32;
        let (alg, stored) = if self.compress_block && self.raw_buf.len() >= 128 {
            match host_compress(host, SecCompAlg::Lz4, &self.raw_buf) {
                Some(comp) if comp.len() + 16 < self.raw_buf.len() => {
                    (SecCompAlg::Lz4 as u16, comp)
                }
                _ => (SecCompAlg::None as u16, core::mem::take(&mut self.raw_buf)),
            }
        } else {
            (SecCompAlg::None as u16, core::mem::take(&mut self.raw_buf))
        };
        let bd = SiftWideBlockDesc {
            file_off: 0,
            comp_len: stored.len() as u32,
            raw_len,
            crc32c: crc32c(&stored),
            alg,
            flags: 0,
        };
        self.blocks.push((bd, stored));
        self.raw_buf.clear();
        self.compress_block = false;
    }

    fn finalize<H: PartHost>(
        &mut self,
        host: &H,
        wide_version: u16,
    ) -> (SiftWideStreamHdr, Vec<u8>) {
        self.flush(host);
        if self.raw_bytes == 0 {
            return (SiftWideStreamHdr::default(), Vec::new());
        }
        let nblocks = self.blocks.len() as u32;
        let data_base = (SiftWideStreamHdr::WIRE_SIZE
            + (nblocks as usize) * SiftWideBlockDesc::WIRE_SIZE) as u64;
        let mut cursor = data_base;
        for (bd, bytes) in &mut self.blocks {
            bd.file_off = cursor;
            cursor += bytes.len() as u64;
        }
        let disk_bytes = cursor;
        let mut hdr = SiftWideStreamHdr {
            magic: SIFT_WIDE_STREAM_MAGIC,
            version: wide_version,
            pad: 0,
            stream_id: self.stream_id,
            block_size: SIFT_WIDE_BLOCK_SIZE,
            nblocks,
            crc32c: 0,
            raw_bytes: self.raw_bytes,
            disk_bytes,
        };
        let mut out = vec![0u8; disk_bytes as usize];
        hdr.encode(&mut out[..SiftWideStreamHdr::WIRE_SIZE]);
        for (i, (bd, _)) in self.blocks.iter().enumerate() {
            let off = SiftWideStreamHdr::WIRE_SIZE + i * SiftWideBlockDesc::WIRE_SIZE;
            bd.encode(&mut out[off..off + SiftWideBlockDesc::WIRE_SIZE]);
        }
        let mut hasher = Crc32cHasher::new();
        hasher.update(&out[..SiftWideStreamHdr::WIRE_SIZE]);
        if wide_version >= SIFT_WIDE_FORMAT_VER {
            hasher.update(&out[SiftWideStreamHdr::WIRE_SIZE..data_base as usize]);
        }
        hdr.crc32c = hasher.finalize();
        hdr.encode(&mut out[..SiftWideStreamHdr::WIRE_SIZE]);

        let mut pos = data_base as usize;
        for (_, bytes) in &self.blocks {
            out[pos..pos + bytes.len()].copy_from_slice(bytes);
            pos += bytes.len();
        }
        (hdr, out)
    }
}

/// Writes a Format 2.1 wide column-stream part (`SFWP` v1..v3) over WAL-logged
/// extents, splitting each granule's column chunks into contiguous per-column
/// 64 KiB compressed streams.
pub fn write_wide_part<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    opts: &WideWriteOpts,
    sections: Vec<SecInput>,
) -> Result<PartWriteResult, SiftError> {
    if opts.wide_version < SIFT_WIDE_FORMAT_VER_1 || opts.wide_version > SIFT_WIDE_FORMAT_VER {
        return Err(invalid(format!(
            "unsupported SFWP version {}",
            opts.wide_version
        )));
    }
    if opts.part.version < SIFT_PARTHDR_VERSION_2_1 {
        return Err(invalid("wide part requires PHD2 version >= 2"));
    }

    let mut secs = sections;
    let mut fmt21_flags = opts.part.fmt21_flags | SIFT_PART_F21_WIDE;
    let req_compat = prepare_sections(
        host,
        &mut secs,
        opts.part.version,
        opts.part.compress_sections,
        opts.part.force_blocked_sections,
        &mut fmt21_flags,
    )?;

    // Keep SEC_GRANULES out of header; inline small metadata sections with room for SEC_WIDE_STREAMS.
    for s in &mut secs {
        if s.tag == SiftSectionTag::SecGranules as u16 {
            s.inline_in_header = false;
        }
    }
    inline_small_sections(
        &mut secs,
        sift_f2_wire::tags::SIFT_INLINE_EXTENT_RESERVE
            + SiftSecDirEntry::WIRE_SIZE
            + rup8(SiftWideMeta::WIRE_SIZE),
    );

    let (mut dir, mut inline_bytes, stream_bytes) = layout_sections(&secs);
    dir.reserve(1);

    let gdir_idx = secs
        .iter()
        .position(|s| s.tag == SiftSectionTag::SecGranuleDir as u16)
        .ok_or_else(|| invalid("wide part requires SEC_GRANULE_DIR"))?;
    let gran_idx = secs
        .iter()
        .position(|s| s.tag == SiftSectionTag::SecGranules as u16)
        .ok_or_else(|| invalid("wide part requires SEC_GRANULES"))?;

    let ng = opts.part.ngranules;
    if secs[gdir_idx].data.len() != (ng as usize) * GRANULE_DESC_SIZE {
        return Err(invalid("SEC_GRANULE_DIR length does not match ngranules"));
    }

    let nstreams = u32::from(opts.part.ncols) + 1;
    let mut hdr_w = WideStreamAccum::new(SIFT_WIDE_STREAM_HDR);
    let mut col_w: Vec<WideStreamAccum> = (0..nstreams).map(WideStreamAccum::new).collect();

    // Non-granule stream sections go into hdr_w.
    let mut nongran: Vec<SiftWideNonGranSeg> = Vec::new();
    for (i, s) in secs.iter().enumerate() {
        if s.inline_in_header || i == gran_idx || s.data.is_empty() {
            continue;
        }
        nongran.push(SiftWideNonGranSeg {
            virt_off: dir[i].off,
            len: s.data.len() as u64,
            hdr_raw_off: hdr_w.raw_bytes,
        });
        hdr_w.append(host, &s.data, false);
    }
    nongran.sort_by_key(|n| n.virt_off);

    // Split granules into hdr_w (GranuleHeader + ChunkRef[]) and per-column streams.
    let gran_data = &secs[gran_idx].data;
    let gran_sec_off = dir[gran_idx].off;
    let mut gidx = Vec::with_capacity(ng as usize);
    let mut chunks = Vec::new();
    let mut marks = Vec::new();
    let mut mark_first_g = 0u32;
    let mut cum_bytes = 0u64;
    let mut mark_bytes = 0u64;
    let mut row_cursor = 0u64;

    for g in 0..ng {
        let gd_off = (g as usize) * GRANULE_DESC_SIZE;
        let gd = GranuleDesc::from_bytes(&secs[gdir_idx].data[gd_off..gd_off + GRANULE_DESC_SIZE])?;
        let r_start = gd.data_off as usize;
        let r_end = r_start + gd.data_len as usize;
        let rec = gran_data
            .get(r_start..r_end)
            .ok_or_else(|| corrupt("wide write: granule record out of bounds"))?;
        if rec.len() < GRANULE_HDR_PREFIX {
            return Err(corrupt("wide write: granule record shorter than header"));
        }
        let nchunks = u32::from(le::u16_at(rec, 6));
        let hdr_len = (GRANULE_HDR_PREFIX + (nchunks as usize) * CHUNK_REF_SIZE) as u32;
        if hdr_len > gd.data_len || nchunks > nstreams {
            return Err(corrupt(
                "wide write: invalid granule header length or nchunks",
            ));
        }
        let g_chunk_base = chunks.len() as u32;
        let hdr_raw_off = hdr_w.raw_bytes;
        hdr_w.append(host, &rec[..hdr_len as usize], false);

        let mut g_chunks = Vec::new();
        for c in 0..nchunks {
            let ref_off = GRANULE_HDR_PREFIX + (c as usize) * CHUNK_REF_SIZE;
            let c_off = le::u32_at(rec, ref_off);
            let c_len = le::u32_at(rec, ref_off + 4);
            let c_flags = le::u16_at(rec, ref_off + 10);
            if c_len == 0 {
                continue;
            }
            if u64::from(c_off) + u64::from(c_len) > u64::from(gd.data_len) {
                return Err(corrupt("wide write: chunk ref out of granule bounds"));
            }
            let raw_off = col_w[c as usize].raw_bytes;
            let c_slice = &rec[c_off as usize..c_off as usize + c_len as usize];
            col_w[c as usize].append(host, c_slice, (c_flags & CHUNK_COMPRESSED) != 0);
            g_chunks.push(SiftWideChunkLoc {
                virt_off: c_off,
                len: c_len,
                raw_off,
                stream_id: c as u16,
                pad: 0,
                pad2: 0,
            });
        }
        g_chunks.sort_by_key(|c| c.virt_off);
        let nchunks_stored = g_chunks.len() as u32;
        chunks.extend(g_chunks);
        gidx.push(SiftWideGranIdx {
            virt_off: gran_sec_off + gd.data_off,
            hdr_raw_off,
            data_len: gd.data_len,
            hdr_len,
            chunk_base: g_chunk_base,
            nchunks_stored,
        });

        cum_bytes += u64::from(gd.data_len);
        mark_bytes += u64::from(gd.data_len);
        if mark_bytes >= u64::from(opts.granule_bytes_target) || g + 1 == ng {
            marks.push(SiftWideAdaptiveMark {
                row_start: row_cursor,
                cum_bytes,
                first_granule: mark_first_g,
                ngranules: (g - mark_first_g) + 1,
            });
            mark_first_g = g + 1;
            mark_bytes = 0;
        }
        row_cursor += u64::from(gd.nrows);
    }

    // Assemble physical byte image: hdr_stream, col streams 0..nstreams, then SFWI footer.
    let mut phys_buf: Vec<u8> = Vec::new();
    let mut slocs: Vec<SiftWideStreamLoc> = Vec::with_capacity(nstreams as usize + 1);
    let (_, hdr_bytes) = hdr_w.finalize(host, opts.wide_version);
    slocs.push(SiftWideStreamLoc {
        phys_off: phys_buf.len() as u64,
        phys_len: hdr_bytes.len() as u64,
    });
    phys_buf.extend_from_slice(&hdr_bytes);
    for cw in &mut col_w {
        let (_, cbytes) = cw.finalize(host, opts.wide_version);
        slocs.push(SiftWideStreamLoc {
            phys_off: phys_buf.len() as u64,
            phys_len: cbytes.len() as u64,
        });
        phys_buf.extend_from_slice(&cbytes);
    }

    let idx_phys_off = phys_buf.len() as u64;
    let idx_phys_len = (WideIdxHdr::WIRE_SIZE
        + slocs.len() * SiftWideStreamLoc::WIRE_SIZE
        + nongran.len() * SiftWideNonGranSeg::WIRE_SIZE
        + gidx.len() * SiftWideGranIdx::WIRE_SIZE
        + chunks.len() * SiftWideChunkLoc::WIRE_SIZE
        + marks.len() * SiftWideAdaptiveMark::WIRE_SIZE) as u64;

    let mut idx_blob = vec![0u8; idx_phys_len as usize];
    let mut ih = WideIdxHdr {
        magic: SIFT_WIDE_IDX_MAGIC,
        version: opts.wide_version,
        pad: 0,
        ngranules: ng,
        nstreams,
        n_nongran: nongran.len() as u32,
        n_chunks: chunks.len() as u32,
        n_marks: marks.len() as u32,
        crc32c: 0,
    };
    ih.encode(&mut idx_blob[..WideIdxHdr::WIRE_SIZE]);
    let mut pos = WideIdxHdr::WIRE_SIZE;
    super::encode_wide_items(&mut idx_blob, &mut pos, &slocs);
    super::encode_wide_items(&mut idx_blob, &mut pos, &nongran);
    super::encode_wide_items(&mut idx_blob, &mut pos, &gidx);
    super::encode_wide_items(&mut idx_blob, &mut pos, &chunks);
    super::encode_wide_items(&mut idx_blob, &mut pos, &marks);
    let mut ihasher = Crc32cHasher::new();
    if opts.wide_version >= SIFT_WIDE_FORMAT_VER {
        ihasher.update(&idx_blob[..WideIdxHdr::WIRE_SIZE]);
    }
    ihasher.update(&idx_blob[WideIdxHdr::WIRE_SIZE..]);
    ih.crc32c = ihasher.finalize();
    ih.encode(&mut idx_blob[..WideIdxHdr::WIRE_SIZE]);

    phys_buf.extend_from_slice(&idx_blob);
    let phys_bytes = phys_buf.len() as u64;

    // Build inline SEC_WIDE_STREAMS metadata and insert in tag-sorted position.
    let mut meta = SiftWideMeta {
        magic: SIFT_WIDE_META_MAGIC,
        version: opts.wide_version,
        flags: 0,
        nstreams,
        ngranules: ng,
        block_size: SIFT_WIDE_BLOCK_SIZE,
        granule_bytes_target: opts.granule_bytes_target,
        n_adaptive_marks: marks.len() as u32,
        crc32c: 0,
        idx_phys_off,
        idx_phys_len,
        phys_bytes,
        granules_sec_off: gran_sec_off,
        granules_sec_len: gran_data.len() as u64,
        stream_bytes,
    };
    let mut meta_bytes = vec![0u8; SiftWideMeta::WIRE_SIZE];
    meta.encode(&mut meta_bytes)?;
    meta.crc32c = crc32c(&meta_bytes);
    meta.encode(&mut meta_bytes)?;

    let insert_pos = secs
        .iter()
        .position(|s| s.tag > SiftSectionTag::SecWideStreams as u16)
        .unwrap_or(secs.len());
    secs.insert(
        insert_pos,
        SecInput {
            tag: SiftSectionTag::SecWideStreams as u16,
            flags: SIFT_SEC_FLAG_REQUIRED,
            data: meta_bytes.clone(),
            inline_in_header: true,
        },
    );
    dir.insert(
        insert_pos,
        SiftSecDirEntry {
            tag: SiftSectionTag::SecWideStreams as u16,
            flags: SIFT_SEC_FLAG_REQUIRED | SIFT_SEC_FLAG_INLINE,
            crc32c: crc32c(&meta_bytes),
            off: u64::from(inline_bytes),
            len: SiftWideMeta::WIRE_SIZE as u64,
        },
    );
    inline_bytes += rup8(SiftWideMeta::WIRE_SIZE) as u32;

    // Allocate extents for phys_buf and emit SIFT_PT_DATA pages.
    let npages = payload_pages(phys_bytes);
    let fixed = (SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE) as u32;
    let max_inline_ext =
        ((SIFT_PAGE_PAYLOAD - (fixed + inline_bytes) as usize) / SiftExtent::WIRE_SIZE) as u32;
    let inline_cap = opts
        .part
        .inline_extent_cap
        .map_or(max_inline_ext, |c| c.min(max_inline_ext));

    let extents = alloc_stream_extents(alloc, npages, opts.part.max_extent_blocks)?;
    let ninline = inline_cap.min(extents.len() as u32);
    let (extlist_blk, extlist_pages) = write_overflow_extlist(
        host,
        rel,
        alloc,
        opts.part.part_gen,
        opts.part.part_id,
        &extents,
        ninline,
    )?;

    let mut staged: Vec<(u32, [u8; SIFT_RS_BLCKSZ])> = Vec::with_capacity(npages as usize);
    let mut g = 0u64;
    for ext in &extents {
        for b in 0..ext.nblocks {
            if g >= npages {
                break;
            }
            let from = payload_bytes(g) as usize;
            let n = (phys_buf.len() - from).min(SIFT_PAGE_PAYLOAD);
            let mut page = [0u8; BLCKSZ];
            let mut pw = PageWriter::init(
                &mut page,
                SiftPageType::Data,
                opts.part.part_gen,
                opts.part.part_id,
            );
            pw.payload_area_mut()[..n].copy_from_slice(&phys_buf[from..from + n]);
            pw.set_used(n)?;
            staged.push((ext.start + b, page));
            g += 1;
        }
    }
    write_pages_xlog(host, rel, &staged)?;

    let hdr_blk = alloc.alloc_meta_page()?;
    let hdr_page = build_header_page(
        &opts.part,
        opts.part.version,
        fmt21_flags,
        &secs,
        &mut dir,
        stream_bytes,
        &extents,
        ninline,
        extlist_blk,
        inline_bytes,
        false,
    )?;
    let commit_proof = write_pages_xlog(host, rel, &[(hdr_blk, hdr_page)])?;
    let last_lsn = commit_proof.as_ref().map_or(0, CommitProof::lsn);

    Ok(PartWriteResult {
        header_blk: hdr_blk,
        hdr_version: opts.part.version,
        fmt21_flags,
        req_compat,
        inline_stream: false,
        total_extents: extents.len() as u32,
        extlist_pages: extlist_pages.len() as u32,
        data_pages: npages,
        nbytes: stream_bytes + u64::from(inline_bytes),
        last_lsn,
        commit_proof,
    })
}
