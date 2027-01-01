use super::*;
pub(crate) fn wide_read_ranges(
    rel: &HostRel,
    part: PartViewRef<'_>,
    ranges: &[CByteRange],
    dst: &mut [u8],
    mode: c_int,
) -> Result<(), SiftError> {
    let Some(wp) = part.wide() else { return Ok(()) };
    let cache_put = mode != SIFT_IOS_MAINT_SEQ;
    let mut pieces: Vec<Piece> = Vec::with_capacity(ranges.len() * 2 + 8);
    for r in ranges.iter().filter(|r| r.len > 0) {
        let (off, end, to) = (r.off, r.off + r.len as u64, r.dst_off as usize);
        let out = &mut dst[to..to + r.len as usize];
        let m = &wp.meta;
        let in_granules = off >= m.granules_sec_off && end <= m.granules_sec_off + m.granules_sec_len;
        let holds = |g: &&CWideGranIdx| in_granules && ranges.len() > 1 && end <= g.virt_off + g.data_len as u64;
        let Some(g) = wp.granules().get(wp.granule_at(off)).filter(holds) else {
            wide_read_one(rel, part, wp, off, out, cache_put)?;
            continue;
        };
        out.fill(0);
        let span = ((off - g.virt_off) as u32, (end - g.virt_off) as u32);
        granule_pieces(wp, g, span, to, |p| {
            pieces.push(p);
            Ok(())
        })?;
    }
    sift_host::sort::sort_unstable_by_key(&mut pieces[..], |p| (p.stream_id, p.raw_off));
    for p in pieces {
        read_stream_span(rel, part, wp, p.stream_id, p.raw_off, &mut dst[p.to..p.to + p.len], cache_put)?;
    }
    Ok(())
}
pub fn sift_wide_disk_bytes(wp: Option<&CWidePart>) -> u64 {
    wp.map_or(0, |wp| wp.meta.phys_bytes)
}
/// Copies `len` records out of the front of `body`.
fn take_records<T: Plain>(body: &mut &[u8], len: usize) -> Result<NonNull<T>, SiftError> {
    let mut records = alloc_records::<T>(None, len)?;
    let (head, rest) = body.split_at(len * size_of::<T>());
    // SAFETY: the memory was just allocated and nothing else names it.
    records_as_bytes_mut(&mut records).copy_from_slice(head);
    *body = rest;
    Ok(NonNull::from(records.leak()).cast())
}
/// Reads the index of a wide part into the current memory context, which is the one of the part.
pub fn sift_r3_wide_open<'a>(
    rel: &HostRel,
    part: PartViewRef<'a>,
) -> Result<sift_pg_base::pg::PgBox<'a, CWidePart>, SiftError> {
    let sec = part.section(SEC_WIDE_STREAMS).filter(|s| s.entry().len == size_of::<CWideMeta>() as u64);
    let Some(stored) = sec.map(|s| s.inline_stored()).transpose()?.flatten() else {
        return Err(corrupt_err("Wide part is missing inline SEC_WIDE_STREAMS metadata.".to_string()));
    };
    let mut m = CWideMeta::default();
    m.as_bytes_mut().copy_from_slice(stored);
    if m.magic != SIFT_WIDE_META_MAGIC
        || m.version < SIFT_WIDE_FORMAT_VER_1
        || m.version > SIFT_WIDE_FORMAT_VER
        || crc32c(CWideMeta { crc32c: 0, ..m }.as_bytes()) != m.crc32c
    {
        return Err(corrupt_err("Wide part SEC_WIDE_STREAMS metadata is corrupted.".to_string()));
    }
    let total_pages: u64 = part.extents().iter().map(|e| u64::from(e.nblocks)).sum();
    let ihsz = size_of::<CWideIdxHdr>();
    if total_pages * (SIFT_PAGE_PAYLOAD as u64) < m.phys_bytes
        || m.idx_phys_len < ihsz as u64
        || m.idx_phys_off + m.idx_phys_len > m.phys_bytes
    {
        return Err(corrupt_err(format!(
            "Wide part extents ({total_pages} pages) do not cover {} physical bytes.",
            m.phys_bytes
        )));
    }
    let mut blob = vec![0u8; m.idx_phys_len as usize];
    part.read_phys(rel, m.idx_phys_off, &mut blob)?;
    let (head, mut body) = blob.split_at(ihsz);
    let mut ih = CWideIdxHdr::default();
    ih.as_bytes_mut().copy_from_slice(head);
    if ih.magic != SIFT_WIDE_IDX_MAGIC
        || ih.version != m.version
        || ih.ngranules != m.ngranules
        || ih.nstreams != m.nstreams
    {
        return Err(corrupt_err("Wide part footer index header is corrupted.".to_string()));
    }
    let nstreams = ih.nstreams as usize + 1;
    let want = nstreams * size_of::<CWideStreamLoc>()
        + (ih.n_nongran as usize) * size_of::<CWideNonGranSeg>()
        + (ih.ngranules as usize) * size_of::<CWideGranIdx>()
        + (ih.n_chunks as usize) * size_of::<CWideChunkLoc>()
        + (ih.n_marks as usize) * WIDE_MARK_SIZE;
    if want != body.len() {
        return Err(corrupt_err("Wide part footer index length mismatch.".to_string()));
    }
    let mut crc = Crc32cHasher::new();
    if ih.version >= SIFT_WIDE_FORMAT_VER {
        crc.update(CWideIdxHdr { crc32c: 0, ..ih }.as_bytes());
    }
    crc.update(body);
    if crc.finalize() != ih.crc32c {
        return Err(corrupt_err("Wide part footer index checksum mismatch.".to_string()));
    }
    let wide = CWidePart {
        meta: m,
        streams: take_records(&mut body, nstreams)?,
        dirs: alloc_cells(nstreams)?,
        nongran: take_records(&mut body, ih.n_nongran as usize)?,
        n_nongran: ih.n_nongran,
        granules: take_records(&mut body, ih.ngranules as usize)?,
        ngranules: ih.ngranules,
        chunks: take_records(&mut body, ih.n_chunks as usize)?,
        n_chunks: ih.n_chunks,
    };
    let out = alloc_bytes(None, size_of::<CWidePart>())?.into_raw().cast::<CWidePart>();
    // SAFETY: the memory was just allocated for this value.
    unsafe { out.write(wide) };
    unsafe { sift_pg_base::pg::PgBox::from_raw(out) }.ok_or_else(crate::storage::common::oom_err)
}
const WIDE_MARK_SIZE: usize = 24;
/// Empty stream directories in the current memory context.
fn alloc_cells(len: usize) -> Result<NonNull<OnceCell<WideStreamDir>>, SiftError> {
    let cells =
        alloc_bytes(None, len * size_of::<OnceCell<WideStreamDir>>())?.into_raw().cast::<OnceCell<WideStreamDir>>();
    for at in 0..len {
        // SAFETY: the memory was just allocated for `len` cells.
        unsafe { cells.add(at).write(OnceCell::new()) };
    }
    Ok(NonNull::new(cells).unwrap_or(NonNull::dangling()))
}
/// The pages of the part that hold the wanted columns of the granules in `spans`, in ascending order, as many as fit in
/// `pages`; how many there are. A part that is not wide, or is remote, has none.
pub fn wide_prefetch_pages(
    rel: &HostRel,
    part: PartViewRef<'_>,
    spans: &[[u32; 2]],
    want: Option<&[bool]>,
    want_tids: bool,
    pages: &mut [u64],
) -> Result<usize, SiftError> {
    const MAX_GRANULES: usize = 32;
    const MAX_BLOCKS: usize = 512;
    let Some(wp) = part.wide().filter(|wp| part.remote().is_none() && wp.meta.block_size > 0) else { return Ok(0) };
    let bs = wp.meta.block_size as u64;
    let wanted = |sid: u32| match (want, sid) {
        (None, _) => true,
        (Some(_), 0) => want_tids,
        (Some(want), col) => want.get(col as usize - 1).is_none_or(|w| *w),
    };
    let granules = spans.iter().flat_map(|&[from, to]| from..to).filter_map(|g| wp.granules().get(g as usize));
    let mut blocks: Vec<(u64, u64)> = Vec::with_capacity(64);
    'granules: for g in granules.take(MAX_GRANULES) {
        for c in wp.granule_chunks(g)?.iter().filter(|c| c.len > 0 && wanted(c.stream_id as u32)) {
            let dir = stream_dir(rel, part, wp, c.stream_id as u32)?;
            let from = wp.streams()[stream_slot_of(c.stream_id as u32)].phys_off;
            let (first, last) = ((c.raw_off / bs) as usize, ((c.raw_off + c.len as u64 - 1) / bs) as usize);
            let held = dir.blocks().iter().take(last + 1).skip(first).filter(|bd| bd.comp_len > 0);
            for bd in held {
                if blocks.len() == MAX_BLOCKS {
                    break 'granules;
                }
                let at = from + bd.file_off;
                let page = |off: u64| off / SIFT_PAGE_PAYLOAD as u64;
                blocks.push((page(at), page(at + bd.comp_len as u64 - 1)));
            }
        }
    }
    blocks.sort_unstable();
    let (mut n, mut next) = (0, 0u64);
    for (first, last) in blocks {
        for page in first.max(next)..=last {
            let Some(slot) = pages.get_mut(n) else { return Ok(n) };
            *slot = page;
            n += 1;
        }
        next = next.max(last + 1);
    }
    Ok(n)
}
/// Reads every stream of a wide part and checks that the blocks, headers and chunks agree.
pub fn sift_r3_wide_check(rel: &HostRel, part: PartViewRef<'_>) -> Result<(), SiftError> {
    let Some(wp) = part.wide() else { return Ok(()) };
    let bs = wp.meta.block_size;
    if bs != SIFT_WIDE_BLOCK_SIZE as u32 {
        return Err(corrupt_err(format!("Wide part blocks are {bs} bytes.")));
    }
    let mut scratch = vec![0u8; SIFT_WIDE_BLOCK_SIZE];
    for (slot, &loc) in wp.streams().iter().enumerate().filter(|(_, loc)| loc.phys_len > 0) {
        let sid = if slot == 0 { SIFT_WIDE_STREAM_HDR } else { (slot - 1) as u32 };
        let dir = stream_dir(rel, part, wp, sid)?;
        let data_base = (size_of::<CWideStreamHdr>() + size_of_val(dir.blocks())) as u64;
        let mut raw = 0u64;
        for (block_idx, bd) in (0..dir.hdr.nblocks).zip(dir.blocks()) {
            sift_pg_base::pg::check_interrupts()?;
            if bd.file_off < data_base || (block_idx + 1 < dir.hdr.nblocks && bd.raw_len != bs) {
                return Err(corrupt_err(format!(
                    "Wide stream {sid} block {block_idx} lies at {} with {} bytes.",
                    bd.file_off, bd.raw_len
                )));
            }
            let ctx = WideBlockLoadCtx { rel, part, loc, dir, block_idx, err: None };
            raw += load_wide_block(&ctx, &mut scratch)? as u64;
        }
        if raw != dir.hdr.raw_bytes {
            return Err(corrupt_err(format!(
                "Wide stream {sid} blocks hold {raw} bytes and its header {}.",
                dir.hdr.raw_bytes
            )));
        }
    }
    for (i, cl) in wp.chunks().iter().enumerate().filter(|(_, cl)| cl.len > 0) {
        let dir = wp.dirs().get(stream_slot_of(cl.stream_id as u32)).and_then(OnceCell::get);
        if dir.is_none_or(|d| cl.raw_off + cl.len as u64 > d.hdr.raw_bytes) {
            return Err(corrupt_err(format!(
                "Wide chunk {i} names [{}, +{}) of stream {}, which does not hold it.",
                cl.raw_off, cl.len, cl.stream_id
            )));
        }
    }
    Ok(())
}
