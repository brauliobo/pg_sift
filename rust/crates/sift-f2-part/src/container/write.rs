//! Format 2.0–2.5 part writer, greedy metadata inlining, and tail relocation
//! (`src/col/f2/part/format.c`).

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType, crc32c, payload_bytes,
    payload_pages,
};
use sift_f2_wire::tags::{
    SIFT_INLINE_EXTENT_RESERVE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PARTHDR_MAGIC,
    SIFT_PARTHDR_VERSION_2_0, SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC,
    SiftPartHeaderData, SiftSecDirEntry, SiftSectionTag,
};
use sift_host::{CommitProof, RelHandle, SiftError};

use super::{Part, PartMoveResult, PartWriteOpts, PartWriteResult, SecInput, parse_part_payload};
use crate::extlist::{
    PageAlloc, SIFT_EXTLIST_CAP, SiftExtent, alloc_stream_extents, write_extlist,
};
use crate::sec_comp::prepare_sections;
use crate::{INVALID_BLOCK_NUMBER, PartHost, invalid, rup8, rup8_u64, write_pages_xlog};

pub(crate) fn section_inlinable(tag: u16) -> bool {
    matches!(
        SiftSectionTag::from_u16(tag),
        Some(
            SiftSectionTag::SecSchema
                | SiftSectionTag::SecGranuleDir
                | SiftSectionTag::SecDicts
                | SiftSectionTag::SecTidIndex
                | SiftSectionTag::SecTidOffsets
                | SiftSectionTag::SecGranuleTstride
                | SiftSectionTag::SecVariantExc
                | SiftSectionTag::SecWideStreams
                | SiftSectionTag::SecDynJsonb
                | SiftSectionTag::SecPreagg
                | SiftSectionTag::SecPoint
                | SiftSectionTag::SecSkipIndex
                | SiftSectionTag::SecKll
                | SiftSectionTag::SecKeyMarks
                | SiftSectionTag::SecColStats
                | SiftSectionTag::SecMergeableStats
                | SiftSectionTag::SecSchemaDefaults
                | SiftSectionTag::SecZones
                | SiftSectionTag::SecRangeZones
                | SiftSectionTag::SecDerivedList
                | SiftSectionTag::SecAggTotals
                | SiftSectionTag::SecLookupDeps
                | SiftSectionTag::SecLookupRawCube
                | SiftSectionTag::SecLookupRoute
                | SiftSectionTag::SecPreaggContrib
                | SiftSectionTag::SecPreaggCellCounts
                | SiftSectionTag::SecTimeDaymask
        )
    )
}

fn fits_header_page(secs: &[SecInput]) -> bool {
    let mut bytes = SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE;
    for s in secs {
        bytes = bytes.saturating_add(rup8(s.data.len()));
    }
    bytes <= SIFT_PAGE_PAYLOAD
}

fn extent_reserve(secs: &[SecInput]) -> usize {
    let mut stream = 0u64;
    for s in secs {
        if !s.inline_in_header {
            stream += rup8_u64(s.data.len() as u64);
        }
    }
    let pages = payload_pages(stream);
    let max_bytes = pages.saturating_mul(SiftExtent::WIRE_SIZE as u64);
    (max_bytes as usize).min(SIFT_INLINE_EXTENT_RESERVE)
}

/// Greedy inlining of small metadata sections into `SIFT_PT_PARTHDR`.
pub fn inline_small_sections(secs: &mut [SecInput], extent_reserve_bytes: usize) {
    let overhead = SiftPartHeaderData::WIRE_SIZE
        + secs.len() * SiftSecDirEntry::WIRE_SIZE
        + extent_reserve_bytes;
    let mut room = SIFT_PAGE_PAYLOAD.saturating_sub(overhead);
    let mut cands: Vec<(usize, usize)> = Vec::new();
    for (i, s) in secs.iter().enumerate() {
        if s.inline_in_header {
            room = room.saturating_sub(rup8(s.data.len()));
        } else if section_inlinable(s.tag) {
            cands.push((i, s.data.len()));
        }
    }
    cands.sort_by_key(|&(_, len)| len);
    for (idx, len) in cands {
        let aligned = rup8(len);
        if aligned <= room {
            room -= aligned;
            secs[idx].inline_in_header = true;
        } else {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_header_page(
    opts: &PartWriteOpts,
    hdr_ver: u16,
    fmt21_flags: u32,
    secs: &[SecInput],
    dir: &mut [SiftSecDirEntry],
    stream_bytes: u64,
    extents: &[SiftExtent],
    ninline: u32,
    extlist_blk: u32,
    inline_bytes: u32,
    inline_stream: bool,
) -> Result<[u8; BLCKSZ], SiftError> {
    let fixed = (SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE) as u32;
    let inline_meta_off = if inline_bytes > 0 {
        fixed + ninline * (SiftExtent::WIRE_SIZE as u32)
    } else {
        0
    };
    let hdr = SiftPartHeaderData {
        magic: SIFT_PARTHDR_MAGIC,
        version: hdr_ver,
        nsec: secs.len() as u16,
        crc32c: 0,
        flags: opts.flags
            | if inline_stream {
                SIFT_PART_FLAG_INLINE_STREAM
            } else {
                0
            },
        part_gen: opts.part_gen,
        part_id: opts.part_id,
        level: opts.level,
        ncols: opts.ncols,
        nrows: opts.nrows,
        stream_bytes,
        ngranules: opts.ngranules,
        granule_rows: opts.granule_rows,
        min_xid: opts.min_xid,
        max_xid: opts.max_xid,
        total_extents: extents.len() as u32,
        ninline_extents: ninline,
        extlist_blk,
        inline_meta_off,
        inline_meta_len: inline_bytes,
        secdir_off: SiftPartHeaderData::WIRE_SIZE as u32,
        extents_off: fixed,
        fmt21_flags,
    };

    let used = (fixed + ninline * (SiftExtent::WIRE_SIZE as u32) + inline_bytes) as usize;
    if used > SIFT_PAGE_PAYLOAD {
        return Err(SiftError::limit(
            format!("part header page payload {used} exceeds {SIFT_PAGE_PAYLOAD}"),
            "Move large sections out of the header page into data extents.",
        ));
    }

    let mut page = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(
        &mut page,
        SiftPageType::PartHdr,
        opts.part_gen,
        opts.part_id,
    );
    {
        let area = pw.payload_area_mut();
        hdr.encode(&mut area[..SiftPartHeaderData::WIRE_SIZE])?;
        for (i, ext) in extents.iter().take(ninline as usize).enumerate() {
            let off = hdr.extents_off as usize + i * SiftExtent::WIRE_SIZE;
            ext.encode(&mut area[off..off + SiftExtent::WIRE_SIZE])?;
        }
        for (i, s) in secs.iter().enumerate() {
            if s.inline_in_header {
                dir[i].off += u64::from(inline_meta_off);
                let off = dir[i].off as usize;
                area[off..off + s.data.len()].copy_from_slice(&s.data);
            }
        }
        for (i, d) in dir.iter().enumerate() {
            let off = hdr.secdir_off as usize + i * SiftSecDirEntry::WIRE_SIZE;
            d.encode(&mut area[off..off + SiftSecDirEntry::WIRE_SIZE])?;
        }
    }
    pw.set_used(used)?;
    pw.seal()?;
    Ok(page)
}

/// Writes an immutable `PHD2` v1..v4 part to `host` using `alloc`.
pub fn write_part<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    opts: &PartWriteOpts,
    sections: Vec<SecInput>,
) -> Result<PartWriteResult, SiftError> {
    if opts.version < SIFT_PARTHDR_VERSION_2_0 || opts.version > SIFT_PARTHDR_VERSION_2_4 {
        return Err(invalid(format!(
            "unsupported PHD2 version {}",
            opts.version
        )));
    }
    if opts.version == SIFT_PARTHDR_VERSION_2_0 && opts.fmt21_flags != 0 {
        return Err(invalid("Format 2.0 part cannot set fmt21_flags"));
    }

    let mut secs = sections;
    let mut fmt21_flags = opts.fmt21_flags;
    let req_compat = prepare_sections(
        host,
        &mut secs,
        opts.version,
        opts.compress_sections,
        opts.force_blocked_sections,
        &mut fmt21_flags,
    )?;

    let inline_stream = fits_header_page(&secs);
    if !inline_stream {
        let reserve = extent_reserve(&secs);
        inline_small_sections(&mut secs, reserve);
    }

    for s in &mut secs {
        s.inline_in_header |= inline_stream;
    }
    let (mut dir, inline_bytes, stream_bytes) = layout_sections(&secs);

    let fixed = (SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE) as u32;
    if (fixed + inline_bytes) as usize > SIFT_PAGE_PAYLOAD {
        return Err(SiftError::limit(
            "inline sections and section directory exceed header page",
            "Write large sections to data extents instead of inline.",
        ));
    }

    let npages = payload_pages(stream_bytes);
    let max_inline_ext =
        ((SIFT_PAGE_PAYLOAD - (fixed + inline_bytes) as usize) / SiftExtent::WIRE_SIZE) as u32;
    let inline_cap = opts
        .inline_extent_cap
        .map_or(max_inline_ext, |c| c.min(max_inline_ext));

    let extents = if npages > 0 {
        alloc_stream_extents(alloc, npages, opts.max_extent_blocks)?
    } else {
        Vec::new()
    };
    let ninline = inline_cap.min(extents.len() as u32);
    let (extlist_blk, extlist_pages) = if (ninline as usize) < extents.len() {
        write_extlist(
            host,
            rel,
            alloc,
            opts.part_gen,
            opts.part_id,
            &extents[ninline as usize..],
        )?
    } else {
        (INVALID_BLOCK_NUMBER, Vec::new())
    };

    // Write data pages.
    if npages > 0 {
        let mut staged: Vec<(u32, [u8; SIFT_RS_BLCKSZ])> = Vec::with_capacity(npages as usize);
        let mut g = 0u64;
        for ext in &extents {
            for b in 0..ext.nblocks {
                if g >= npages {
                    break;
                }
                let blk = ext.start + b;
                let from = payload_bytes(g);
                let n = (stream_bytes - from).min(SIFT_PAGE_PAYLOAD as u64) as usize;
                let mut page = [0u8; BLCKSZ];
                let mut pw =
                    PageWriter::init(&mut page, SiftPageType::Data, opts.part_gen, opts.part_id);
                {
                    let area = pw.payload_area_mut();
                    for (s, d) in secs.iter().zip(dir.iter()) {
                        if s.inline_in_header {
                            continue;
                        }
                        let lo = from.max(d.off);
                        let hi = (from + n as u64).min(d.off + d.len);
                        if lo < hi {
                            let dst_start = (lo - from) as usize;
                            let src_start = (lo - d.off) as usize;
                            let copy_len = (hi - lo) as usize;
                            area[dst_start..dst_start + copy_len]
                                .copy_from_slice(&s.data[src_start..src_start + copy_len]);
                        }
                    }
                }
                pw.set_used(n)?;
                staged.push((blk, page));
                g += 1;
            }
        }
        write_pages_xlog(host, rel, &staged)?;
    }

    let hdr_blk = alloc.alloc_meta_page()?;
    let hdr_page = build_header_page(
        opts,
        opts.version,
        fmt21_flags,
        &secs,
        &mut dir,
        stream_bytes,
        &extents,
        ninline,
        extlist_blk,
        inline_bytes,
        inline_stream,
    )?;
    let commit_proof = write_pages_xlog(host, rel, &[(hdr_blk, hdr_page)])?;
    let last_lsn = commit_proof.as_ref().map_or(0, CommitProof::lsn);

    let nbytes = if inline_stream {
        u64::from(fixed + inline_bytes)
    } else {
        stream_bytes + u64::from(inline_bytes)
    };
    Ok(PartWriteResult {
        header_blk: hdr_blk,
        hdr_version: opts.version,
        fmt21_flags,
        req_compat,
        inline_stream,
        total_extents: extents.len() as u32,
        extlist_pages: extlist_pages.len() as u32,
        data_pages: npages,
        nbytes,
        last_lsn,
        commit_proof,
    })
}

/// Builds an in-memory inline-stream [`Part`] without writing any disk page
/// (`sift_part_in_memory`).
pub fn write_part_in_memory<H: PartHost>(
    host: &H,
    rel: RelHandle,
    opts: &PartWriteOpts,
    mut secs: Vec<SecInput>,
) -> Result<Part, SiftError> {
    let mut fmt21_flags = opts.fmt21_flags;
    prepare_sections(
        host,
        &mut secs,
        opts.version,
        opts.compress_sections,
        false,
        &mut fmt21_flags,
    )?;
    let fixed = (SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE) as u32;
    let mut inline_bytes = 0u32;
    let mut dir = Vec::with_capacity(secs.len());
    for s in &mut secs {
        s.inline_in_header = true;
        let off = u64::from(fixed + inline_bytes);
        inline_bytes += rup8(s.data.len()) as u32;
        let crc = if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
            0
        } else {
            crc32c(&s.data)
        };
        dir.push(SiftSecDirEntry {
            tag: s.tag,
            flags: s.flags | SIFT_SEC_FLAG_INLINE,
            crc32c: crc,
            off,
            len: s.data.len() as u64,
        });
    }
    let total = (fixed + inline_bytes) as usize;
    let mut image = vec![0u8; total];
    let hdr = SiftPartHeaderData {
        magic: SIFT_PARTHDR_MAGIC,
        version: opts.version,
        nsec: secs.len() as u16,
        crc32c: 0,
        flags: opts.flags | SIFT_PART_FLAG_INLINE_STREAM,
        part_gen: opts.part_gen,
        part_id: opts.part_id,
        level: opts.level,
        ncols: opts.ncols,
        nrows: opts.nrows,
        stream_bytes: 0,
        ngranules: opts.ngranules,
        granule_rows: opts.granule_rows,
        min_xid: opts.min_xid,
        max_xid: opts.max_xid,
        total_extents: 0,
        ninline_extents: 0,
        extlist_blk: INVALID_BLOCK_NUMBER,
        inline_meta_off: if inline_bytes > 0 { fixed } else { 0 },
        inline_meta_len: inline_bytes,
        secdir_off: SiftPartHeaderData::WIRE_SIZE as u32,
        extents_off: fixed,
        fmt21_flags,
    };
    hdr.encode(&mut image[..SiftPartHeaderData::WIRE_SIZE])?;
    for (i, d) in dir.iter().enumerate() {
        let off = hdr.secdir_off as usize + i * SiftSecDirEntry::WIRE_SIZE;
        d.encode(&mut image[off..off + SiftSecDirEntry::WIRE_SIZE])?;
    }
    for (s, d) in secs.iter().zip(dir.iter()) {
        let off = d.off as usize;
        image[off..off + s.data.len()].copy_from_slice(&s.data);
    }
    parse_part_payload(
        host,
        rel,
        image,
        INVALID_BLOCK_NUMBER,
        opts.part_gen,
        opts.part_id,
        false,
    )
}

/// Relocates every stream page of `part` at block `>= cut` into the replacement
/// extents `to` (`sift_part_move_tail`), rewriting the header page and extlist.
pub fn move_part_tail<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    part: &Part,
    cut: u32,
    to: &[SiftExtent],
) -> Result<PartMoveResult, SiftError> {
    if part.is_packed {
        return Err(invalid("cannot move_part_tail on a packed part"));
    }
    let mut new_exts: Vec<SiftExtent> = Vec::new();
    let mut freed: Vec<SiftExtent> = Vec::new();
    let mut staged_data: Vec<(u32, [u8; SIFT_RS_BLCKSZ])> = Vec::new();

    let mut at = 0usize;
    let mut used = 0u32;
    let mut raw = [0u8; BLCKSZ];

    let push_ext = |list: &mut Vec<SiftExtent>, start: u32, nblocks: u32| {
        if let Some(last) = list.last_mut()
            && last.start + last.nblocks == start
        {
            last.nblocks += nblocks;
        } else {
            list.push(SiftExtent::new(start, nblocks));
        }
    };

    for &e in &part.extents {
        let end = u64::from(e.start) + u64::from(e.nblocks);
        if e.start < cut {
            let keep = (end.min(u64::from(cut)) - u64::from(e.start)) as u32;
            push_ext(&mut new_exts, e.start, keep);
        }
        if end <= u64::from(cut) {
            continue;
        }
        let mut from = e.start.max(cut);
        freed.push(SiftExtent::new(from, (end - u64::from(from)) as u32));
        while u64::from(from) < end {
            if at >= to.len() {
                return Err(invalid(
                    "replacement extents hold fewer blocks than tail pages above cut",
                ));
            }
            let take = ((end - u64::from(from)) as u32).min(to[at].nblocks - used);
            for b in 0..take {
                host.read_page(rel, from + b, &mut raw)?;
                let pr = PageReader::open(&raw)?;
                pr.expect(SiftPageType::Data, part.hdr.part_gen, part.hdr.part_id)?;
                staged_data.push((to[at].start + used + b, raw));
            }
            push_ext(&mut new_exts, to[at].start + used, take);
            from += take;
            used += take;
            if used == to[at].nblocks {
                at += 1;
                used = 0;
            }
        }
    }
    if at != to.len() || used != 0 {
        return Err(invalid(
            "replacement extents hold more blocks than tail pages above cut",
        ));
    }

    if !staged_data.is_empty() {
        write_pages_xlog(host, rel, &staged_data)?;
    }

    // Rewrite header page with new extents & shifted inline metadata.
    let fixed = part.hdr.extents_off;
    let old_meta = part.hdr.inline_meta_off;
    let inline_meta_len = part.hdr.inline_meta_len;
    let max_inline =
        ((SIFT_PAGE_PAYLOAD - (fixed + inline_meta_len) as usize) / SiftExtent::WIRE_SIZE) as u32;
    let ninline = max_inline.min(new_exts.len() as u32);
    let new_meta = if inline_meta_len > 0 {
        fixed + ninline * (SiftExtent::WIRE_SIZE as u32)
    } else {
        0
    };
    let (extlist_blk, new_extlist_pages) = write_overflow_extlist(
        host,
        rel,
        alloc,
        part.hdr.part_gen,
        part.hdr.part_id,
        &new_exts,
        ninline,
    )?;

    let mut hdr = part.hdr;
    hdr.total_extents = new_exts.len() as u32;
    hdr.ninline_extents = ninline;
    hdr.extlist_blk = extlist_blk;
    hdr.inline_meta_off = new_meta;
    hdr.crc32c = 0;

    let mut hdr_page = [0u8; BLCKSZ];
    let mut pw = PageWriter::init(
        &mut hdr_page,
        SiftPageType::PartHdr,
        hdr.part_gen,
        hdr.part_id,
    );
    let new_used = (fixed + ninline * (SiftExtent::WIRE_SIZE as u32) + inline_meta_len) as usize;
    {
        let area = pw.payload_area_mut();
        hdr.encode(&mut area[..SiftPartHeaderData::WIRE_SIZE])?;
        if inline_meta_len > 0 {
            let src0 = old_meta as usize;
            let dst0 = new_meta as usize;
            let len = inline_meta_len as usize;
            area[dst0..dst0 + len].copy_from_slice(&part.inline_payload[src0..src0 + len]);
        }
        for (i, &ext) in new_exts.iter().take(ninline as usize).enumerate() {
            let off = fixed as usize + i * SiftExtent::WIRE_SIZE;
            ext.encode(&mut area[off..off + SiftExtent::WIRE_SIZE])?;
        }
        for (i, &(mut d)) in part.secdir.iter().enumerate() {
            if (d.flags & SIFT_SEC_FLAG_INLINE) != 0 {
                d.off = d.off - u64::from(old_meta) + u64::from(new_meta);
            }
            let off = hdr.secdir_off as usize + i * SiftSecDirEntry::WIRE_SIZE;
            d.encode(&mut area[off..off + SiftSecDirEntry::WIRE_SIZE])?;
        }
    }
    pw.set_used(new_used)?;
    pw.seal()?;
    let new_hdr_blk = alloc.alloc_meta_page()?;
    write_pages_xlog(host, rel, &[(new_hdr_blk, hdr_page)])?;

    freed.push(SiftExtent::new(part.header_blk, 1));
    for &blk in &part.extlist_pages {
        freed.push(SiftExtent::new(blk, 1));
    }

    let mut made = Vec::with_capacity(1 + new_extlist_pages.len() + to.len());
    made.push(SiftExtent::new(new_hdr_blk, 1));
    for blk in new_extlist_pages {
        made.push(SiftExtent::new(blk, 1));
    }
    made.extend_from_slice(to);

    let _ = SIFT_EXTLIST_CAP;
    Ok(PartMoveResult {
        header_blk: new_hdr_blk,
        made,
        freed,
    })
}

pub(crate) fn layout_sections(secs: &[SecInput]) -> (Vec<SiftSecDirEntry>, u32, u64) {
    let mut dir = Vec::with_capacity(secs.len());
    let mut inline_bytes = 0u32;
    let mut stream_bytes = 0u64;
    for s in secs {
        let flags = s.flags
            | if s.inline_in_header {
                SIFT_SEC_FLAG_INLINE
            } else {
                0
            };
        let crc = if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 {
            0
        } else {
            crc32c(&s.data)
        };
        let off = if s.inline_in_header {
            let o = u64::from(inline_bytes);
            inline_bytes += rup8(s.data.len()) as u32;
            o
        } else {
            stream_bytes = rup8_u64(stream_bytes);
            let o = stream_bytes;
            stream_bytes += s.data.len() as u64;
            o
        };
        dir.push(SiftSecDirEntry {
            tag: s.tag,
            flags,
            crc32c: crc,
            off,
            len: s.data.len() as u64,
        });
    }
    (dir, inline_bytes, stream_bytes)
}

pub(crate) fn write_overflow_extlist<H: PartHost, A: PageAlloc>(
    host: &H,
    rel: RelHandle,
    alloc: &mut A,
    part_gen: u64,
    part_id: u32,
    extents: &[SiftExtent],
    ninline: u32,
) -> Result<(u32, Vec<u32>), SiftError> {
    if (ninline as usize) < extents.len() {
        write_extlist(
            host,
            rel,
            alloc,
            part_gen,
            part_id,
            &extents[ninline as usize..],
        )
    } else {
        Ok((INVALID_BLOCK_NUMBER, Vec::new()))
    }
}
