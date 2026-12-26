//! Live C-ABI cutover replacing `src/col/f2/part/wide.c`.

mod read;
pub(crate) use self::read::wide_read_ranges_impl;
pub use self::read::{
    sift_r3_wide_check, sift_r3_wide_open, sift_r3_wide_prefetch_pages, sift_r3_wide_read_bytes,
    sift_r3_wide_read_ranges, sift_wide_disk_bytes,
};

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_colz_available};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, sift_colz_decompress, sift_r3_mcxt_current,
};
use crate::f2::storage::common::{corrupt_err, err_from_buf, scope_alloc, status_from_eb};
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use crate::f2::storage::part::base::read::{part_read_phys_bytes_impl, sift_part_section};
use crate::f2::storage::part::base::{
    CWideBlockDesc, CWideChunkLoc, CWideGranIdx, CWideIdxHdr, CWideMeta, CWideNonGranSeg,
    CWideStreamHdr, CWideStreamLoc, SEC_WIDE_STREAMS, SIFT_IOS_MAINT_SEQ, SIFT_PAGE_PAYLOAD,
    SIFT_SEC_FLAG_INLINE, SIFT_WIDE_BLOCK_SIZE, SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1,
    SIFT_WIDE_IDX_MAGIC, SIFT_WIDE_META_MAGIC, SIFT_WIDE_STREAM_HDR, SIFT_WIDE_STREAM_MAGIC,
    part_extents, part_inline_payload, part_io_mode, part_ncols, part_remote, part_total_extents,
    part_wide, sift_r3_part_crc32c, sift_r3_part_crc32c_pair, sift_r3_wide_colz_require_try,
    sift_r3_wide_note_disk, sift_r3_wide_note_stream, sift_r3_wide_read_block_try,
};

#[repr(C)]
struct WideStreamDir {
    loaded: bool,
    hdr: CWideStreamHdr,
    blocks: *mut CWideBlockDesc,
}

/// Opaque-to-C `SiftWidePart` allocated in `CurrentMemoryContext`.
#[repr(C)]
#[derive(Debug)]
pub struct CWidePart {
    cx: *mut c_void,
    meta: CWideMeta,
    streams: *mut CWideStreamLoc,
    dirs: *mut WideStreamDir,
    nongran: *mut CWideNonGranSeg,
    n_nongran: u32,
    granules: *mut CWideGranIdx,
    ngranules: u32,
    chunks: *mut CWideChunkLoc,
    n_chunks: u32,
    marks: *mut u8,
    n_marks: u32,
}

#[inline]
fn stream_slot_of(stream_id: u32) -> usize {
    if stream_id == SIFT_WIDE_STREAM_HDR {
        0
    } else {
        stream_id as usize + 1
    }
}

fn alloc_in(cx: *mut c_void, bytes: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let p = unsafe { sift_r3_rb_alloc(cx, bytes.max(1), zero, false, &mut eb) };
    if p.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    Ok(p)
}

fn wide_load_stream_dir(
    rel: *mut c_void,
    part: *const c_void,
    wp: &mut CWidePart,
    stream_id: u32,
) -> Result<*const WideStreamDir, SiftError> {
    let slot = stream_slot_of(stream_id);
    if slot > wp.meta.nstreams as usize {
        return Err(corrupt_err(format!(
            "Wide stream id {stream_id} out of range."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let sd = unsafe { &mut *wp.dirs.add(slot) };
    if sd.loaded {
        return Ok(sd);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let loc = unsafe { *wp.streams.add(slot) };
    let hsz = core::mem::size_of::<CWideStreamHdr>() as u64;
    if loc.phys_len < hsz || loc.phys_off + loc.phys_len > wp.meta.phys_bytes {
        return Err(corrupt_err(format!(
            "Wide stream {stream_id} extent range invalid."
        )));
    }
    let mut hdr = CWideStreamHdr::default();
    part_read_phys_bytes_impl(
        rel,
        part,
        loc.phys_off,
        hsz,
        (&mut hdr as *mut CWideStreamHdr).cast(),
    )?;
    if hdr.magic != SIFT_WIDE_STREAM_MAGIC
        || hdr.version != wp.meta.version
        || hdr.stream_id != stream_id
    {
        return Err(corrupt_err(format!(
            "Wide stream {stream_id} has invalid header."
        )));
    }
    let dir_bytes = (hdr.nblocks as u64) * (core::mem::size_of::<CWideBlockDesc>() as u64);
    if hsz + dir_bytes > loc.phys_len
        || (hdr.nblocks as u64) * (wp.meta.block_size as u64) < hdr.raw_bytes
    {
        return Err(corrupt_err(format!(
            "Wide stream {stream_id} block directory invalid."
        )));
    }
    if dir_bytes > 0 {
        let blks = alloc_in(wp.cx, dir_bytes as usize, false)?.cast::<CWideBlockDesc>();
        part_read_phys_bytes_impl(rel, part, loc.phys_off + hsz, dir_bytes, blks.cast())?;
        sd.blocks = blks;
    }
    let mut check = hdr;
    check.crc32c = 0;
    let scrc = if hdr.version >= SIFT_WIDE_FORMAT_VER && dir_bytes > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_part_crc32c_pair(
                (&check as *const CWideStreamHdr).cast(),
                hsz as usize,
                sd.blocks.cast(),
                dir_bytes as usize,
            )
        }
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_part_crc32c((&check as *const CWideStreamHdr).cast(), hsz as usize) }
    };
    if scrc != hdr.crc32c {
        return Err(corrupt_err(format!(
            "Wide stream {stream_id} header checksum mismatch."
        )));
    }
    sd.hdr = hdr;
    sd.loaded = true;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_wide_note_stream() };
    Ok(sd)
}

struct WideBlockLoadCtx {
    rel: *mut c_void,
    part: *const c_void,
    loc: CWideStreamLoc,
    sd: *const WideStreamDir,
    block_idx: u32,
    err: Option<SiftError>,
}

fn wide_block_load_inner(
    c: &mut WideBlockLoadCtx,
    out_buf: *mut c_char,
    out_cap: u32,
) -> Result<u32, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let sd = unsafe { &*c.sd };
    if c.block_idx >= sd.hdr.nblocks {
        return Err(corrupt_err(format!(
            "Wide block {} out of range ({}).",
            c.block_idx, sd.hdr.nblocks
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let bd = unsafe { *sd.blocks.add(c.block_idx as usize) };
    let phys_off = c.loc.phys_off + bd.file_off;
    if bd.raw_len > out_cap || bd.file_off + (bd.comp_len as u64) > c.loc.phys_len {
        return Err(corrupt_err(format!(
            "Wide block {} bounds invalid ({} / {}).",
            c.block_idx, bd.raw_len, bd.comp_len
        )));
    }
    if bd.alg == SIFT_CC_ALG_NONE as u16 {
        if bd.comp_len != bd.raw_len {
            return Err(corrupt_err(format!(
                "Wide block {} uncompressed length mismatch ({} / {}).",
                c.block_idx, bd.comp_len, bd.raw_len
            )));
        }
        part_read_phys_bytes_impl(c.rel, c.part, phys_off, bd.comp_len as u64, out_buf.cast())?;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_wide_note_disk(bd.comp_len as u64) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_r3_part_crc32c(out_buf.cast(), bd.comp_len as usize) } != bd.crc32c {
            return Err(corrupt_err(format!(
                "Wide block {} CRC mismatch.",
                c.block_idx
            )));
        }
        return Ok(bd.raw_len);
    }
    let mut comp = vec![0u8; (bd.comp_len as usize).max(1)];
    part_read_phys_bytes_impl(
        c.rel,
        c.part,
        phys_off,
        bd.comp_len as u64,
        comp.as_mut_ptr().cast(),
    )?;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_wide_note_disk(bd.comp_len as u64) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_part_crc32c(comp.as_ptr().cast(), bd.comp_len as usize) } != bd.crc32c {
        return Err(corrupt_err(format!(
            "Wide block {} compressed CRC mismatch.",
            c.block_idx
        )));
    }
    if bd.alg != SIFT_CC_ALG_LZ4 as u16 && bd.alg != SIFT_CC_ALG_ZSTD as u16 {
        return Err(corrupt_err(format!(
            "Wide block {} has invalid compression algorithm {}.",
            c.block_idx, bd.alg
        )));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if !unsafe { sift_host_colz_available(bd.alg as u8) } {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_wide_colz_require_try(bd.alg as c_int, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe {
        sift_colz_decompress(
            bd.alg as c_int,
            comp.as_ptr().cast(),
            bd.comp_len as usize,
            out_buf.cast(),
            bd.raw_len as usize,
        )
    } {
        return Err(corrupt_err(format!(
            "Wide block {} decompression failed.",
            c.block_idx
        )));
    }
    Ok(bd.raw_len)
}

unsafe extern "C" fn wide_block_loader_cb(
    arg: *mut c_void,
    out_buf: *mut c_char,
    out_cap: u32,
) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let c = unsafe { &mut *arg.cast::<WideBlockLoadCtx>() };
    match wide_block_load_inner(c, out_buf, out_cap) {
        Ok(n) => n,
        Err(e) => {
            c.err = Some(e);
            0
        }
    }
}

fn first_chunk(cs: *const CWideChunkLoc, n: u32, rel_lo: u32) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { &*cs.add(mid as usize) };
        if c.virt_off + c.len <= rel_lo {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

fn read_stream_span(
    rel: *mut c_void,
    part: *const c_void,
    stream_id: u32,
    mut raw_off: u64,
    mut len: u64,
    mut dst: *mut c_char,
    cache_put: bool,
) -> Result<(), SiftError> {
    if len == 0 {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let wp = unsafe { &mut *part_wide(part).cast::<CWidePart>() };
    let bs = wp.meta.block_size as u64;
    let slot = stream_slot_of(stream_id);
    let sd = wide_load_stream_dir(rel, part, wp, stream_id)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let raw_bytes = unsafe { (*sd).hdr.raw_bytes };
    if raw_off + len > raw_bytes {
        return Err(corrupt_err(format!(
            "Wide stream {stream_id} read [{raw_off}, +{len}) past {raw_bytes}."
        )));
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let loc = unsafe { *wp.streams.add(slot) };
    while len > 0 {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st_i = unsafe { sift_host_check_interrupts(&mut eb) };
        if st_i != SiftStatus::Ok {
            return Err(err_from_buf(st_i, &eb));
        }
        let bidx = (raw_off / bs) as u32;
        let boff = (raw_off % bs) as u32;
        let take = len.min(bs - boff as u64) as u32;
        let mut ctx = WideBlockLoadCtx {
            rel,
            part,
            loc,
            sd,
            block_idx: bidx,
            err: None,
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_r3_wide_read_block_try(
                rel,
                part,
                stream_id,
                bidx,
                boff,
                take,
                dst,
                cache_put,
                wide_block_loader_cb,
                (&mut ctx as *mut WideBlockLoadCtx).cast(),
                &mut eb,
            )
        };
        if let Some(e) = ctx.err.take() {
            return Err(e);
        }
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        raw_off += take as u64;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        dst = unsafe { dst.add(take as usize) };
        len -= take as u64;
    }
    Ok(())
}

fn wide_read_one(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_char,
    cache_put: bool,
) -> Result<(), SiftError> {
    if len == 0 {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let wp = unsafe { &*part_wide(part).cast::<CWidePart>() };
    let end = off + len;
    // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
    unsafe { ptr::write_bytes(dst, 0, len as usize) };
    for i in 0..wp.n_nongran as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ng = unsafe { &*wp.nongran.add(i) };
        let s_lo = off.max(ng.virt_off);
        let s_hi = end.min(ng.virt_off + ng.len);
        if s_lo < s_hi {
            read_stream_span(
                rel,
                part,
                SIFT_WIDE_STREAM_HDR,
                ng.hdr_raw_off + (s_lo - ng.virt_off),
                s_hi - s_lo,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { dst.add((s_lo - off) as usize) },
                cache_put,
            )?;
        }
    }
    if wp.ngranules == 0
        || end <= wp.meta.granules_sec_off
        || off >= wp.meta.granules_sec_off + wp.meta.granules_sec_len
    {
        return Ok(());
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
    for g in lo..wp.ngranules {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let gi = unsafe { &*wp.granules.add(g as usize) };
        if gi.virt_off >= end {
            break;
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st_i = unsafe { sift_host_check_interrupts(&mut eb) };
        if st_i != SiftStatus::Ok {
            return Err(err_from_buf(st_i, &eb));
        }
        let g_lo = off.max(gi.virt_off);
        let g_hi = end.min(gi.virt_off + gi.data_len as u64);
        if g_lo >= g_hi {
            continue;
        }
        let rel_lo = (g_lo - gi.virt_off) as u32;
        let rel_hi = (g_hi - gi.virt_off) as u32;
        if rel_lo < gi.hdr_len {
            let h_hi = rel_hi.min(gi.hdr_len);
            read_stream_span(
                rel,
                part,
                SIFT_WIDE_STREAM_HDR,
                gi.hdr_raw_off + rel_lo as u64,
                (h_hi - rel_lo) as u64,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { dst.add((g_lo - off) as usize) },
                cache_put,
            )?;
        }
        if rel_hi <= gi.hdr_len || gi.nchunks_stored == 0 {
            continue;
        }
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
                read_stream_span(
                    rel,
                    part,
                    c.stream_id as u32,
                    c.raw_off + (c_lo - c.virt_off) as u64,
                    (c_hi - c_lo) as u64,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { dst.add(((gi.virt_off + c_lo as u64) - off) as usize) },
                    cache_put,
                )?;
            }
            ci += 1;
        }
    }
    Ok(())
}

pub(crate) fn wide_read_bytes_impl(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    let cache_put =
        part_io_mode(part) != SIFT_IOS_MAINT_SEQ && len < 8 * (SIFT_PAGE_PAYLOAD as u64);
    wide_read_one(rel, part, off, len, dst.cast(), cache_put)
}
