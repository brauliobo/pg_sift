//! Split submodule of `wide`.

use super::*;

pub(crate) fn wide_read_ranges_impl(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
) -> Result<(), SiftError> {
    if n <= 0 {
        return Ok(());
    }
    let cache_put = mode != SIFT_IOS_MAINT_SEQ;
    if n == 1 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r0 = unsafe { *ranges };
        return wide_read_one(
            rel,
            part,
            r0.off,
            r0.len as u64,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { dst_base.add(r0.dst_off as usize) },
            cache_put,
        );
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let wp = unsafe { &*part_wide(part).cast::<CWidePart>() };
    let mut pieces: Vec<(u32, u64, u32, u32)> = Vec::with_capacity((n as usize) * 2 + 8);
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { *ranges.add(i) };
        if r.len == 0 {
            continue;
        }
        let off = r.off;
        let len = r.len as u64;
        if off < wp.meta.granules_sec_off
            || off + len > wp.meta.granules_sec_off + wp.meta.granules_sec_len
        {
            wide_read_one(
                rel,
                part,
                off,
                len,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { dst_base.add(r.dst_off as usize) },
                cache_put,
            )?;
            continue;
        }
        let mut lo = 0u32;
        let mut hi = wp.ngranules;
        while lo < hi {
            let mid = lo + ((hi - lo) >> 1);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let g = unsafe { &*wp.granules.add(mid as usize) };
            if g.virt_off + g.data_len as u64 <= off {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= wp.ngranules
            || off + len
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                > unsafe {
                    (*wp.granules.add(lo as usize)).virt_off
                        + (*wp.granules.add(lo as usize)).data_len as u64
                }
        {
            wide_read_one(
                rel,
                part,
                off,
                len,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { dst_base.add(r.dst_off as usize) },
                cache_put,
            )?;
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gi = unsafe { &*wp.granules.add(lo as usize) };
        let rel_lo = (off - gi.virt_off) as u32;
        let rel_hi = (off + len - gi.virt_off) as u32;
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::write_bytes(dst_base.add(r.dst_off as usize), 0, len as usize) };
        if rel_lo < gi.hdr_len {
            let h_hi = rel_hi.min(gi.hdr_len);
            pieces.push((
                SIFT_WIDE_STREAM_HDR,
                gi.hdr_raw_off + rel_lo as u64,
                h_hi - rel_lo,
                r.dst_off,
            ));
        }
        if rel_hi > gi.hdr_len && gi.nchunks_stored > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cs = unsafe { wp.chunks.add(gi.chunk_base as usize) };
            let mut ci = first_chunk(cs, gi.nchunks_stored, rel_lo);
            while ci < gi.nchunks_stored {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let c = unsafe { &*cs.add(ci as usize) };
                if c.virt_off >= rel_hi {
                    break;
                }
                let c_lo = rel_lo.max(c.virt_off);
                let c_hi = rel_hi.min(c.virt_off + c.len);
                if c_lo < c_hi {
                    pieces.push((
                        c.stream_id as u32,
                        c.raw_off + (c_lo - c.virt_off) as u64,
                        c_hi - c_lo,
                        r.dst_off + (c_lo - rel_lo),
                    ));
                }
                ci += 1;
            }
        }
    }
    pieces.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (sid, raw_off, plen, dst_off) in pieces {
        read_stream_span(
            rel,
            part,
            sid,
            raw_off,
            plen as u64,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { dst_base.add(dst_off as usize) },
            cache_put,
        )?;
    }
    Ok(())
}

// ---- Non-throwing direct C export ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_wide_disk_bytes(wp: *const CWidePart) -> u64 {
    if wp.is_null() {
        0
    } else {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*wp).meta.phys_bytes }
    }
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_wide_open(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *mut CWidePart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sec = unsafe { sift_part_section(part, SEC_WIDE_STREAMS) };
        let msz = core::mem::size_of::<CWideMeta>() as u64;
        if sec.is_null()
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || unsafe { (*sec).len } != msz
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || (unsafe { (*sec).flags } & SIFT_SEC_FLAG_INLINE) == 0
        {
            return Err(corrupt_err(
                "Wide part is missing inline SEC_WIDE_STREAMS metadata.".to_string(),
            ));
        }
        let mut m = CWideMeta::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                part_inline_payload(part)
                    .add((*sec).off as usize)
                    .cast::<u8>(),
                (&mut m as *mut CWideMeta).cast::<u8>(),
                msz as usize,
            );
        }
        let mut check = m;
        check.crc32c = 0;
        if m.magic != SIFT_WIDE_META_MAGIC
            || m.version < SIFT_WIDE_FORMAT_VER_1
            || m.version > SIFT_WIDE_FORMAT_VER
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            || unsafe { sift_r3_part_crc32c((&check as *const CWideMeta).cast(), msz as usize) }
                != m.crc32c
        {
            return Err(corrupt_err(
                "Wide part SEC_WIDE_STREAMS metadata is corrupted.".to_string(),
            ));
        }
        let mut total_pages = 0u64;
        let exts = part_extents(part);
        for i in 0..part_total_extents(part) as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            total_pages += unsafe { (*exts.add(i)).nblocks as u64 };
        }
        let ihsz = core::mem::size_of::<CWideIdxHdr>() as u64;
        if total_pages * (SIFT_PAGE_PAYLOAD as u64) < m.phys_bytes
            || m.idx_phys_len < ihsz
            || m.idx_phys_off + m.idx_phys_len > m.phys_bytes
        {
            return Err(corrupt_err(format!(
                "Wide part extents ({total_pages} pages) do not cover {} physical bytes.",
                m.phys_bytes
            )));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_mcxt_current() };
        let wp = scope_alloc(core::mem::size_of::<CWidePart>(), true)?.cast::<CWidePart>();
        let mut blob = vec![0u8; m.idx_phys_len as usize];
        part_read_phys_bytes_impl(
            rel,
            part,
            m.idx_phys_off,
            m.idx_phys_len,
            blob.as_mut_ptr().cast(),
        )?;
        let mut ih = CWideIdxHdr::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                blob.as_ptr(),
                (&mut ih as *mut CWideIdxHdr).cast::<u8>(),
                ihsz as usize,
            )
        };
        if ih.magic != SIFT_WIDE_IDX_MAGIC
            || ih.version != m.version
            || ih.ngranules != m.ngranules
            || ih.nstreams != m.nstreams
        {
            return Err(corrupt_err(
                "Wide part footer index header is corrupted.".to_string(),
            ));
        }
        let sz_sl = (ih.nstreams as usize + 1) * core::mem::size_of::<CWideStreamLoc>();
        let sz_ng = (ih.n_nongran as usize) * core::mem::size_of::<CWideNonGranSeg>();
        let sz_gr = (ih.ngranules as usize) * core::mem::size_of::<CWideGranIdx>();
        let sz_ch = (ih.n_chunks as usize) * core::mem::size_of::<CWideChunkLoc>();
        let sz_mk = (ih.n_marks as usize) * 24;
        if (ihsz as usize) + sz_sl + sz_ng + sz_gr + sz_ch + sz_mk != m.idx_phys_len as usize {
            return Err(corrupt_err(
                "Wide part footer index length mismatch.".to_string(),
            ));
        }
        let body = &blob[ihsz as usize..];
        let crc = if ih.version >= SIFT_WIDE_FORMAT_VER {
            let mut ih_check = ih;
            ih_check.crc32c = 0;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_part_crc32c_pair(
                    (&ih_check as *const CWideIdxHdr).cast(),
                    ihsz as usize,
                    body.as_ptr().cast(),
                    body.len(),
                )
            }
        } else {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_part_crc32c(body.as_ptr().cast(), body.len()) }
        };
        if crc != ih.crc32c {
            return Err(corrupt_err(
                "Wide part footer index checksum mismatch.".to_string(),
            ));
        }
        let mut at = 0usize;
        let streams = scope_alloc(sz_sl, false)?.cast::<CWideStreamLoc>();
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(body.as_ptr().add(at), streams.cast::<u8>(), sz_sl) };
        at += sz_sl;
        let dirs = scope_alloc(
            (ih.nstreams as usize + 1) * core::mem::size_of::<WideStreamDir>(),
            true,
        )?
        .cast::<WideStreamDir>();
        unsafe fn take_copy<T>(
            body: &[u8],
            at: &mut usize,
            sz: usize,
            cx: Option<*mut c_void>,
        ) -> Result<*mut T, SiftError> {
            if sz == 0 {
                return Ok(ptr::null_mut());
            }
            let p = match cx {
                Some(c) => alloc_in(c, sz, false)?,
                None => scope_alloc(sz, false)?,
            };
            // SAFETY: `*at + sz <= body.len()` validated by caller.
            unsafe { ptr::copy_nonoverlapping(body.as_ptr().add(*at), p.cast::<u8>(), sz) };
            *at += sz;
            Ok(p.cast::<T>())
        }
        // SAFETY: sizes sum to `body.len()` as validated above.
        let nongran: *mut CWideNonGranSeg = unsafe { take_copy(body, &mut at, sz_ng, None)? };
        // SAFETY: sizes sum to `body.len()` as validated above.
        let granules: *mut CWideGranIdx = unsafe { take_copy(body, &mut at, sz_gr, None)? };
        // SAFETY: sizes sum to `body.len()` as validated above.
        let chunks: *mut CWideChunkLoc = unsafe { take_copy(body, &mut at, sz_ch, Some(cx))? };
        // SAFETY: sizes sum to `body.len()` as validated above.
        let marks: *mut u8 = unsafe { take_copy(body, &mut at, sz_mk, None)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *wp = CWidePart {
                cx,
                meta: m,
                streams,
                dirs,
                nongran,
                n_nongran: ih.n_nongran,
                granules,
                ngranules: ih.ngranules,
                chunks,
                n_chunks: ih.n_chunks,
                marks,
                n_marks: ih.n_marks,
            };
            *out = wp;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_wide_read_bytes(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { wide_read_bytes_impl(rel, part, off, len, dst) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_wide_read_ranges(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        wide_read_ranges_impl(rel, part, ranges, n, dst_base, mode)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_wide_prefetch_pages(
    rel: *mut c_void,
    part: *const c_void,
    spans: *const [u32; 2],
    nspans: c_int,
    want: *const bool,
    want_tids: bool,
    pages_out: *mut u64,
    max_pages: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let wp_p = part_wide(part).cast::<CWidePart>();
        if wp_p.is_null() || nspans <= 0 || max_pages == 0 || !part_remote(part).is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let wp = unsafe { &mut *wp_p };
        let bs = wp.meta.block_size as u64;
        if bs == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        let mut glist: Vec<u32> = Vec::with_capacity(32);
        for i in 0..nspans as usize {
            if glist.len() >= 32 {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sp = unsafe { *spans.add(i) };
            for g in sp[0]..sp[1] {
                if glist.len() >= 32 {
                    break;
                }
                if g < wp.ngranules {
                    glist.push(g);
                }
            }
        }
        if glist.is_empty() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        let ncols = part_ncols(part) as u32;
        let mut pspans: Vec<(u64, u64)> = Vec::with_capacity(64);
        for &g in &glist {
            if pspans.len() >= 512 {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let gi = unsafe { *wp.granules.add(g as usize) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cs = unsafe { wp.chunks.add(gi.chunk_base as usize) };
            for ci in 0..gi.nchunks_stored as usize {
                if pspans.len() >= 512 {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let c = unsafe { *cs.add(ci) };
                if c.len == 0 {
                    continue;
                }
                let sid = c.stream_id as u32;
                if !want.is_null() {
                    if sid == 0 {
                        if !want_tids {
                            continue;
                        }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    } else if sid - 1 < ncols && !unsafe { *want.add((sid - 1) as usize) } {
                        continue;
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let sd = unsafe { &*wide_load_stream_dir(rel, part, wp, sid)? };
                if sd.hdr.nblocks == 0 {
                    continue;
                }
                let b_lo = (c.raw_off / bs) as u32;
                let b_hi = (((c.raw_off + c.len as u64 - 1) / bs) as u32).min(sd.hdr.nblocks - 1);
                let slot = stream_slot_of(sid);
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let loc_off = unsafe { (*wp.streams.add(slot)).phys_off };
                for b in b_lo..=b_hi {
                    if pspans.len() >= 512 {
                        break;
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let bd = unsafe { *sd.blocks.add(b as usize) };
                    if bd.comp_len == 0 {
                        continue;
                    }
                    let poff = loc_off + bd.file_off;
                    pspans.push((
                        poff / (SIFT_PAGE_PAYLOAD as u64),
                        (poff + bd.comp_len as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64),
                    ));
                }
            }
        }
        if pspans.is_empty() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = 0 };
            return Ok(());
        }
        pspans.sort_unstable();
        let mut npages = 0u32;
        let mut run_first = pspans[0].0;
        let mut run_last = pspans[0].1;
        for i in 1..=pspans.len() {
            if i < pspans.len() && pspans[i].0 <= run_last + 1 {
                run_last = run_last.max(pspans[i].1);
                continue;
            }
            for p in run_first..=run_last {
                if npages >= max_pages {
                    break;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *pages_out.add(npages as usize) = p };
                npages += 1;
            }
            if npages >= max_pages {
                break;
            }
            if i < pspans.len() {
                run_first = pspans[i].0;
                run_last = pspans[i].1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = npages };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_wide_check(
    rel: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let wp_p = part_wide(part).cast::<CWidePart>();
        if wp_p.is_null() {
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let wp = unsafe { &mut *wp_p };
        if wp.meta.block_size != SIFT_WIDE_BLOCK_SIZE {
            return Err(corrupt_err(format!(
                "Wide part blocks are {} bytes.",
                wp.meta.block_size
            )));
        }
        let mut scratch = vec![0u8; SIFT_WIDE_BLOCK_SIZE as usize];
        for slot in 0..=wp.meta.nstreams as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let loc = unsafe { *wp.streams.add(slot) };
            if loc.phys_len == 0 {
                continue;
            }
            let sid = if slot == 0 {
                SIFT_WIDE_STREAM_HDR
            } else {
                (slot - 1) as u32
            };
            let sd_p = wide_load_stream_dir(rel, part, wp, sid)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let sd = unsafe { &*sd_p };
            let data_base = (core::mem::size_of::<CWideStreamHdr>() as u64)
                + (sd.hdr.nblocks as u64) * (core::mem::size_of::<CWideBlockDesc>() as u64);
            let mut raw = 0u64;
            for bidx in 0..sd.hdr.nblocks {
                crate::guard::host_try(|eb| {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let bd = unsafe { *sd.blocks.add(bidx as usize) };
                if bd.file_off < data_base
                    || (bidx + 1 < sd.hdr.nblocks && bd.raw_len != wp.meta.block_size)
                {
                    return Err(corrupt_err(format!(
                        "Wide stream {sid} block {bidx} lies at {} with {} bytes.",
                        bd.file_off, bd.raw_len
                    )));
                }
                let mut ctx = WideBlockLoadCtx {
                    rel,
                    part,
                    loc,
                    sd: sd_p,
                    block_idx: bidx,
                    err: None,
                };
                raw += wide_block_load_inner(
                    &mut ctx,
                    scratch.as_mut_ptr().cast(),
                    wp.meta.block_size,
                )? as u64;
            }
            if raw != sd.hdr.raw_bytes {
                return Err(corrupt_err(format!(
                    "Wide stream {sid} blocks hold {raw} bytes and its header {}.",
                    sd.hdr.raw_bytes
                )));
            }
        }
        for i in 0..wp.n_chunks as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cl = unsafe { *wp.chunks.add(i) };
            let slot = stream_slot_of(cl.stream_id as u32);
            if cl.len > 0
                && (slot > wp.meta.nstreams as usize
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    || !unsafe { (*wp.dirs.add(slot)).loaded }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    || cl.raw_off + cl.len as u64 > unsafe { (*wp.dirs.add(slot)).hdr.raw_bytes })
            {
                return Err(corrupt_err(format!(
                    "Wide chunk {i} names [{}, +{}) of stream {}, which does not hold it.",
                    cl.raw_off, cl.len, cl.stream_id
                )));
            }
        }
        Ok(())
    })
}
