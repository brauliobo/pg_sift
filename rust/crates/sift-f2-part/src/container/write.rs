//! Writes a part: small sections go in the header page, the rest in the stream.

use sift_f2_wire::page::{PageWriter, SIFT_PAGE_PAYLOAD, SiftPageType, crc32c, payload_pages};
use sift_f2_wire::tags::{
    SIFT_INLINE_EXTENT_RESERVE, SIFT_PART_FLAG_INLINE_STREAM, SIFT_PARTHDR_MAGIC, SIFT_PARTHDR_VERSION_2_0,
    SIFT_PARTHDR_VERSION_2_4, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC, SiftPartHeaderData, SiftSecDirEntry,
    SiftSectionTag,
};
use sift_host::SiftError;
use sift_page::{ByteSink, Extent, PageBytes, PageId, PageSink, StreamWriter};

use super::{PartWriteOpts, PartWriteResult, SecInput};
use crate::extlist::{EXTENT_SIZE, put_extents, write_extlist, write_page};
use crate::sec_comp::prepare_sections;
use crate::{Codecs, invalid, rup8, rup8_u64};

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
    let max_bytes = pages.saturating_mul(EXTENT_SIZE as u64);
    (max_bytes as usize).min(SIFT_INLINE_EXTENT_RESERVE)
}

/// Greedy inlining of small metadata sections into `SIFT_PT_PARTHDR`.
pub(crate) fn inline_small_sections(secs: &mut [SecInput], extent_reserve_bytes: usize) {
    let overhead = SiftPartHeaderData::WIRE_SIZE + secs.len() * SiftSecDirEntry::WIRE_SIZE + extent_reserve_bytes;
    let mut room = SIFT_PAGE_PAYLOAD.saturating_sub(overhead);
    let mut cands: Vec<(usize, usize)> = Vec::new();
    for (i, s) in secs.iter().enumerate() {
        if s.inline_in_header {
            room = room.saturating_sub(rup8(s.data.len()));
        } else if section_inlinable(s.tag) {
            cands.push((i, s.data.len()));
        }
    }
    sift_host::sort::sort_by_key(&mut cands[..], |&(_, len)| len);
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

fn fill_header_page(
    page: &mut PageBytes,
    hdr: &SiftPartHeaderData,
    secs: &[SecInput],
    dir: &[SiftSecDirEntry],
    extents: &[Extent],
) -> Result<(), SiftError> {
    let meta_at = hdr.extents_off as usize + extents.len() * EXTENT_SIZE;
    let used = meta_at + hdr.inline_meta_len as usize;
    if used > SIFT_PAGE_PAYLOAD {
        return Err(SiftError::limit(
            format!("part header page payload {used} exceeds {SIFT_PAGE_PAYLOAD}"),
            "Move large sections out of the header page into data extents.",
        ));
    }
    let mut pw = PageWriter::init(page, SiftPageType::PartHdr, hdr.part_gen, hdr.part_id);
    let area = &mut pw.payload_area_mut()[..used];
    hdr.encode(&mut area[..SiftPartHeaderData::WIRE_SIZE])?;
    let entries = area[hdr.secdir_off as usize..].as_chunks_mut::<{ SiftSecDirEntry::WIRE_SIZE }>().0;
    for (d, dst) in dir.iter().zip(entries) {
        d.encode(dst)?;
    }
    put_extents(&mut area[hdr.extents_off as usize..meta_at], extents);
    for (s, d) in secs.iter().zip(dir).filter(|(s, _)| s.inline_in_header) {
        area[d.off as usize..][..s.data.len()].copy_from_slice(&s.data);
    }
    pw.set_used(used)?;
    pw.seal().map(drop)
}

/// Reserves exactly these blocks. The sink decides how long one run may be.
fn reserve_runs<K: PageSink>(sink: &mut K, mut blocks: u64) -> Result<Vec<Extent>, SiftError> {
    let mut runs = Vec::new();
    while blocks > 0 {
        let run = sink.reserve(u32::try_from(blocks).unwrap_or(u32::MAX), 1)?;
        if run.nblocks == 0 {
            return Err(SiftError::invariant("a page sink reserved no blocks"));
        }
        blocks = blocks.saturating_sub(u64::from(run.nblocks));
        runs.push(run);
    }
    Ok(runs)
}

/// Writes a part: its stream, the extents that do not fit the header, then the header page.
pub fn write_part<K: PageSink, C: Codecs>(
    sink: &mut K,
    codecs: &C,
    opts: &PartWriteOpts,
    sections: Vec<SecInput>,
) -> Result<PartWriteResult, SiftError> {
    if opts.version < SIFT_PARTHDR_VERSION_2_0 || opts.version > SIFT_PARTHDR_VERSION_2_4 {
        return Err(invalid(format!("unsupported PHD2 version {}", opts.version)));
    }
    if opts.version == SIFT_PARTHDR_VERSION_2_0 && opts.fmt21_flags != 0 {
        return Err(invalid("Format 2.0 part cannot set fmt21_flags"));
    }

    let mut secs = sections;
    let mut fmt21_flags = opts.fmt21_flags;
    let req_compat = prepare_sections(
        codecs,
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
    let max_inline_ext = ((SIFT_PAGE_PAYLOAD - (fixed + inline_bytes) as usize) / EXTENT_SIZE) as u32;
    let inline_cap = opts.inline_extent_cap.map_or(max_inline_ext, |c| c.min(max_inline_ext));

    let id = PageId::new(SiftPageType::Data as u16, opts.part_gen).in_part(opts.part_id);
    let runs = reserve_runs(sink, npages)?;
    let mut stream = StreamWriter::over(&mut *sink, id, runs);
    for (s, d) in secs.iter().zip(&dir).filter(|(s, _)| !s.inline_in_header) {
        stream.write(&[0; 8][..(d.off - stream.tell()) as usize])?;
        stream.write(&s.data)?;
    }
    let extents = stream.finish()?;
    let ninline = inline_cap.min(extents.len() as u32);
    let (extlist_blk, extlist_pages) = write_extlist(sink, opts.part_gen, opts.part_id, &extents[ninline as usize..])?;
    let inline_meta_off = if inline_bytes > 0 { fixed + ninline * (EXTENT_SIZE as u32) } else { 0 };
    for (d, _) in dir.iter_mut().zip(&secs).filter(|(_, s)| s.inline_in_header) {
        d.off += u64::from(inline_meta_off);
    }
    let inline_flag = if inline_stream { SIFT_PART_FLAG_INLINE_STREAM } else { 0 };
    let hdr = SiftPartHeaderData {
        magic: SIFT_PARTHDR_MAGIC,
        version: opts.version,
        nsec: secs.len() as u16,
        crc32c: 0,
        flags: opts.flags | inline_flag,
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
    let header_extents = &extents[..ninline as usize];
    let header_blk = write_page(sink, |page| fill_header_page(page, &hdr, &secs, &dir, header_extents))?;
    sink.flush()?;

    let nbytes = if inline_stream { u64::from(fixed + inline_bytes) } else { stream_bytes + u64::from(inline_bytes) };
    Ok(PartWriteResult {
        header_blk,
        hdr_version: opts.version,
        fmt21_flags,
        req_compat,
        inline_stream,
        total_extents: extents.len() as u32,
        extlist_pages,
        data_pages: npages,
        nbytes,
    })
}

pub(crate) fn layout_sections(secs: &[SecInput]) -> (Vec<SiftSecDirEntry>, u32, u64) {
    let mut dir = Vec::with_capacity(secs.len());
    let mut inline_bytes = 0u32;
    let mut stream_bytes = 0u64;
    for s in secs {
        let flags = s.flags | if s.inline_in_header { SIFT_SEC_FLAG_INLINE } else { 0 };
        let crc = if (s.flags & SIFT_SEC_FLAG_NO_CRC) != 0 { 0 } else { crc32c(&s.data) };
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
        dir.push(SiftSecDirEntry { tag: s.tag, flags, crc32c: crc, off, len: s.data.len() as u64 });
    }
    (dir, inline_bytes, stream_bytes)
}
