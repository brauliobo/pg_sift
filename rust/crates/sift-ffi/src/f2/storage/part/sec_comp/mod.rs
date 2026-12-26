//! Live C-ABI cutover for `src/col/f2/part/sec_comp.c`, backed by
//! `sift_f2_part::sec_comp` and `sift_f2_wire::tags`.

use core::cell::Cell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::format::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_CC_ALG_ZSTD, SIFT_F2_FMT_2_0, SIFT_F2_FMT_2_1,
    SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5,
};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_part::sec_comp::{SIFT_SEC_BLK_CACHE_SLOTS, SIFT_SEC_DECOMP_MAX, SiftSecCompression};
use sift_f2_wire::caps::{
    SIFT_F21_COPART_HYBRID, SIFT_F21_DYN_JSONB, SIFT_F21_GRANULE_SOURCES, SIFT_F21_SEC_COMP,
    SIFT_F21_WIDE_PARTS, SIFT_F24_BLOCKED_SECTIONS, SIFT_F24_COMPACT_VERS,
    SIFT_F24_MERGEABLE_STATS, SIFT_F24_PAG2_COMPACT, SIFT_F24_PREAGG_CELL_COUNTS,
    SIFT_F24_SOA_PAG2, SIFT_F25_PAG2_SEEK,
};
use sift_f2_wire::page::{Crc32cHasher, crc32c};
use sift_f2_wire::tags::{
    SIFT_PART_F21_COPART_HYBRID, SIFT_PART_F21_DYN_JSONB, SIFT_PART_F21_SEC_COMP,
    SIFT_PART_F21_WIDE, SIFT_PART_F24_BLOCKED_SEC, SIFT_PART_F24_COMPACT_VERS,
    SIFT_PARTHDR_VERSION_2_1, SIFT_PARTHDR_VERSION_2_3, SIFT_PARTHDR_VERSION_2_4,
    SIFT_SEC_BLK_MAGIC, SIFT_SEC_BLK_VER, SIFT_SEC_BLOCK_SIZE, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC, SiftSecBlockDesc,
    SiftSecBlockHdr, section_allows_blocked, section_allows_compress, section_codec_valid,
    section_flags_allowed, section_known,
};

use crate::c_host::sift_host_check_interrupts;
use crate::f2d_storage_ffi::abi::{
    CBlockedSecStats, CSecDirEntry, CSecInput, PG_MAX_ALLOC_SIZE, SEC_COMPACT_SOURCE_GENS,
    SEC_DERIVED_LIST, SEC_GRANULE_SOURCE_GENS, SEC_LOOKUP_DEPS, SEC_MERGEABLE_STATS, SEC_PREAGG,
    SEC_PREAGG_CELL_COUNTS, SEC_PREAGG_ROLLUP, pg_alloc, pg_free, sift_f2d_colz_available,
    sift_f2d_colz_bound, sift_f2d_colz_compress, sift_f2d_colz_decompress,
    sift_f2d_colz_decompress_prefix, sift_f2d_format_version, sift_f2d_mcxt_create,
    sift_f2d_meta_read_f2, sift_f2d_meta_upgrade_minor_try, sift_f2d_part_read_bytes_try,
    sift_f2d_rel_nblocks,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftDerivedListHdr, CSiftPart, CSiftPreaggSecHdr};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, invalid_err, oom_err, unsupported_err};
use crate::ffi_guard;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_PREAGG_MAGIC;
const SIFT_PREAGG_VERSION: u16 = 5;
const SIFT_PREAGG_SOA_VERSION: u16 = 8;
const SIFT_PREAGG_SEEK_VERSION: u16 = 9;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DERIVED_MAGIC;
const SIFT_DERIVED_HDR_SIZE: usize = 168;
const SIFT_PREAGG_HDR_SIZE: usize = 32;

const BLOCK_SCRATCH_SHRINK_THRESHOLD: usize = 1024 * 1024;

thread_local! {
    static BLOCK_COMP_SCRATCH: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

struct BlockScratchGuard(Vec<u8>);

impl BlockScratchGuard {
    #[inline]
    fn take(len: usize) -> Self {
        let mut buf = BLOCK_COMP_SCRATCH.with(Cell::take);
        if buf.len() < len {
            buf.resize(len, 0);
        }
        Self(buf)
    }

    #[inline]
    fn slice_mut(&mut self, len: usize) -> &mut [u8] {
        &mut self.0[..len]
    }
}

impl Drop for BlockScratchGuard {
    fn drop(&mut self) {
        let mut buf = core::mem::take(&mut self.0);
        if buf.capacity() > BLOCK_SCRATCH_SHRINK_THRESHOLD {
            buf = Vec::new();
        }
        BLOCK_COMP_SCRATCH.with(|slot| slot.set(buf));
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct CSecBlockDir {
    cx: *mut HostMemCtx,
    hdr: SiftSecBlockHdr,
    descs: *mut SiftSecBlockDesc,
    cached_blk: [u32; SIFT_SEC_BLK_CACHE_SLOTS],
    cached_age: [u32; SIFT_SEC_BLK_CACHE_SLOTS],
    cached_data: [*mut u8; SIFT_SEC_BLK_CACHE_SLOTS],
    cache_tick: u32,
}

static STAT_DIR_OPENS: AtomicU64 = AtomicU64::new(0);
static STAT_BLOCKS_DECODED: AtomicU64 = AtomicU64::new(0);
static STAT_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_BYTES_DECODED: AtomicU64 = AtomicU64::new(0);
static STAT_COMP_BYTES_READ: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static STAT_SNAPSHOT: Cell<CBlockedSecStats> = const {
        Cell::new(CBlockedSecStats {
            dir_opens: 0,
            blocks_decoded: 0,
            cache_hits: 0,
            bytes_decoded: 0,
            comp_bytes_read: 0,
        })
    };
}

/// # Safety
/// Returns a pointer to thread-local blocked section stats (single-backend PG model).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blocked_sec_stats() -> *const CBlockedSecStats {
    let snap = CBlockedSecStats {
        dir_opens: STAT_DIR_OPENS.load(Ordering::Relaxed),
        blocks_decoded: STAT_BLOCKS_DECODED.load(Ordering::Relaxed),
        cache_hits: STAT_CACHE_HITS.load(Ordering::Relaxed),
        bytes_decoded: STAT_BYTES_DECODED.load(Ordering::Relaxed),
        comp_bytes_read: STAT_COMP_BYTES_READ.load(Ordering::Relaxed),
    };
    STAT_SNAPSHOT.with(|slot| {
        slot.set(snap);
        slot.as_ptr().cast_const()
    })
}

/// Resets blocked-section test counters.
#[unsafe(no_mangle)]
pub extern "C" fn sift_blocked_sec_stats_reset() {
    STAT_DIR_OPENS.store(0, Ordering::Relaxed);
    STAT_BLOCKS_DECODED.store(0, Ordering::Relaxed);
    STAT_CACHE_HITS.store(0, Ordering::Relaxed);
    STAT_BYTES_DECODED.store(0, Ordering::Relaxed);
    STAT_COMP_BYTES_READ.store(0, Ordering::Relaxed);
}

#[inline]
const fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
const fn alloc_size_valid(sz: u64) -> bool {
    sz <= PG_MAX_ALLOC_SIZE as u64
}

unsafe fn check_interrupts() -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_check_interrupts` is SIFT_HOST_TRY-guarded.
    let st = unsafe { sift_host_check_interrupts(&mut eb) };
    if st != SiftStatus::Ok {
        Err(err_from_buf(st, &eb))
    } else {
        Ok(())
    }
}

unsafe fn read_sec_raw(
    rel: *mut c_void,
    part: *const c_void,
    sec: &CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    if !range_within(off, len, sec.len) {
        return Err(corrupt_err(format!(
            "Section 0x{:04x} raw read [{off}, +{len}) exceeds {} bytes.",
            sec.tag, sec.len
        )));
    }
    if len == 0 {
        return Ok(());
    }
    if (sec.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        // SAFETY: `part` points to a valid `SiftPart`.
        let payload = unsafe { (*part.cast::<CSiftPart>()).inline_payload.cast::<u8>() };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            ptr::copy_nonoverlapping(payload.add((sec.off + off) as usize), dst, len as usize)
        };
        return Ok(());
    }
    crate::guard::host_try(|eb| {
        // SAFETY: SIFT_HOST_TRY-guarded part byte read.
        unsafe {
            sift_f2d_part_read_bytes_try(rel, part, sec.off + off, len, dst.cast::<c_void>(), eb)
        }
    })?;
    Ok(())
}

fn validate_blocked_hdr(
    sec: &CSecDirEntry,
    hdr: &SiftSecBlockHdr,
) -> Result<(), sift_host::SiftError> {
    if !alloc_size_valid(hdr.raw_len) {
        return Err(corrupt_err(format!(
            "Section 0x{:04x} has an invalid blocked header.",
            sec.tag
        )));
    }
    sift_f2_part::sec_comp::validate_blocked_hdr_fields(sec.tag, sec.len, hdr)
}

pub(crate) unsafe fn create_mcxt(
    name: &core::ffi::CStr,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: creates a child PG memory context under `CurrentMemoryContext`.
    let cx = unsafe { sift_f2d_mcxt_create(ptr::null_mut(), name.as_ptr(), &mut eb) };
    if cx.is_null() {
        return Err(err_from_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(cx)
}

unsafe fn compress_section_blocked(
    sec: &mut CSecInput,
    alg: c_int,
    cxp: &mut *mut HostMemCtx,
) -> Result<bool, sift_host::SiftError> {
    let blk_sz = SIFT_SEC_BLOCK_SIZE;
    let nblocks = sec.len.div_ceil(u64::from(blk_sz)) as u32;
    let dir_bytes = (core::mem::size_of::<SiftSecBlockHdr>() as u64)
        + u64::from(nblocks) * (core::mem::size_of::<SiftSecBlockDesc>() as u64);
    let max_out = dir_bytes + sec.len;
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let comp_bound = unsafe { sift_f2d_colz_bound(alg, blk_sz as usize) };
    if !alloc_size_valid(max_out) || comp_bound == 0 {
        return Ok(false);
    }
    if cxp.is_null() {
        // SAFETY: creates memory context for compressed sections.
        *cxp = unsafe { create_mcxt(c"sift compressed sections")? };
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let out = unsafe { pg_alloc(*cxp, max_out as usize, false) };
    if out.is_null() {
        return Err(oom_err());
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let descs = unsafe {
        out.add(core::mem::size_of::<SiftSecBlockHdr>())
            .cast::<SiftSecBlockDesc>()
    };
    let mut comp_buf = vec![0u8; comp_bound];
    let mut fill_buf = if sec.fill.is_some() {
        vec![0u8; blk_sz as usize]
    } else {
        Vec::new()
    };

    let mut pos = dir_bytes;
    for b in 0..nblocks {
        let raw_off = u64::from(b) * u64::from(blk_sz);
        let raw_len = u64::from(blk_sz).min(sec.len - raw_off) as u32;
        let src_ptr = if let Some(fill_fn) = sec.fill {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { check_interrupts()? };
            // SAFETY: invokes caller-supplied section fill callback into `fill_buf`.
            unsafe {
                fill_fn(
                    sec.fill_arg,
                    raw_off,
                    u64::from(raw_len),
                    fill_buf.as_mut_ptr().cast::<c_void>(),
                );
            }
            fill_buf.as_ptr()
        } else {
            // SAFETY: `sec.data` holds `sec.len` readable bytes.
            unsafe { sec.data.cast::<u8>().add(raw_off as usize) }
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let clen = unsafe {
            sift_f2d_colz_compress(
                c_int::from(alg),
                0,
                src_ptr,
                raw_len as usize,
                comp_buf.as_mut_ptr(),
                comp_bound,
            )
        };
        let (store_len, store_alg) = if clen > 0 && clen < (raw_len as usize) {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { ptr::copy_nonoverlapping(comp_buf.as_ptr(), out.add(pos as usize), clen) };
            (clen as u32, alg as u16)
        } else {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { ptr::copy_nonoverlapping(src_ptr, out.add(pos as usize), raw_len as usize) };
            (raw_len, SIFT_CC_ALG_NONE as u16)
        };
        let blk_crc =
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            crc32c(unsafe { slice::from_raw_parts(out.add(pos as usize), store_len as usize) });
        let desc = SiftSecBlockDesc {
            off: pos,
            comp_len: store_len,
            raw_len,
            crc32c: blk_crc,
            alg: store_alg,
            flags: 0,
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { ptr::write(descs.add(b as usize), desc) };
        pos += u64::from(store_len);
    }

    let mut hdr = SiftSecBlockHdr {
        magic: SIFT_SEC_BLK_MAGIC,
        version: SIFT_SEC_BLK_VER,
        alg: alg as u16,
        block_size: blk_sz,
        nblocks,
        raw_len: sec.len,
        dir_crc32c: 0,
        reserved: 0,
    };
    let mut hdr_bytes = [0u8; 32];
    // SAFETY: `SiftSecBlockHdr` is 32 bytes.
    unsafe { ptr::copy_nonoverlapping((&raw const hdr).cast::<u8>(), hdr_bytes.as_mut_ptr(), 32) };
    let mut h = Crc32cHasher::new();
    h.update(&hdr_bytes);
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    h.update(unsafe {
        slice::from_raw_parts(
            descs.cast::<u8>(),
            (nblocks as usize) * core::mem::size_of::<SiftSecBlockDesc>(),
        )
    });
    hdr.dir_crc32c = h.finalize();
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { ptr::write(out.cast::<SiftSecBlockHdr>(), hdr) };

    sec.data = out.cast::<c_void>();
    sec.len = pos;
    sec.fill = None;
    sec.fill_arg = ptr::null_mut();
    sec.flags =
        (sec.flags & !(SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_COMPRESSED)) | SIFT_SEC_FLAG_BLOCKED;
    Ok(true)
}

unsafe fn compress_sections_impl(
    secs: &mut [CSecInput],
    allow_blocked: bool,
    allow_f24_comp: bool,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    let alg = if unsafe { sift_f2d_colz_available(c_int::from(SIFT_CC_ALG_ZSTD)) } {
        SIFT_CC_ALG_ZSTD
    } else {
        SIFT_CC_ALG_LZ4
    };
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    if !unsafe { sift_f2d_colz_available(c_int::from(alg)) } {
        return Ok(ptr::null_mut());
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let comp_hdr_sz = core::mem::size_of::<SiftSecCompression>() as u64;
    for sec in secs.iter_mut() {
        if !section_allows_compress(sec.tag)
            || (!allow_f24_comp && sec.tag == SEC_LOOKUP_DEPS)
            || (sec.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
            || sec.len <= comp_hdr_sz
            || !alloc_size_valid(sec.len)
            || sec.len > SIFT_SEC_DECOMP_MAX
        {
            continue;
        }
        if allow_blocked
            && section_allows_blocked(sec.tag)
            && sec.len > u64::from(SIFT_SEC_BLOCK_SIZE)
            && (sec.tag != SEC_LOOKUP_DEPS || sec.fill.is_some())
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            && unsafe { compress_section_blocked(sec, c_int::from(alg), &mut cx)? }
        {
            continue;
        }
        if sec.fill.is_some() {
            continue;
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let bound = unsafe { sift_f2d_colz_bound(c_int::from(alg), sec.len as usize) };
        if bound == 0 || !alloc_size_valid((bound as u64) + comp_hdr_sz) {
            continue;
        }
        if cx.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            cx = unsafe {
                sift_f2d_mcxt_create(
                    ptr::null_mut(),
                    c"sift compressed sections".as_ptr(),
                    &mut eb,
                )
            };
            if cx.is_null() {
                return Err(err_from_buf(SiftStatus::ErrOom, &eb));
            }
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let data = unsafe { pg_alloc(cx, bound + (comp_hdr_sz as usize), false) };
        if data.is_null() {
            return Err(oom_err());
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let clen = unsafe {
            sift_f2d_colz_compress(
                c_int::from(alg),
                0,
                sec.data.cast::<u8>(),
                sec.len as usize,
                data.add(comp_hdr_sz as usize),
                bound,
            )
        };
        if clen == 0 || (clen as u64) + comp_hdr_sz >= sec.len {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { pg_free(data.cast::<c_void>()) };
            continue;
        }
        let hdr = SiftSecCompression {
            raw_len: sec.len,
            alg,
            reserved: [0; 7],
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { ptr::write(data.cast::<SiftSecCompression>(), hdr) };
        sec.data = data.cast::<c_void>();
        sec.len = (clen as u64) + comp_hdr_sz;
        sec.flags = (sec.flags & !SIFT_SEC_FLAG_NO_CRC) | SIFT_SEC_FLAG_COMPRESSED;
    }
    Ok(cx)
}

unsafe fn decode_one_block(
    rel: *mut c_void,
    part: *const c_void,
    sec: &CSecDirEntry,
    dir: &CSecBlockDir,
    blk: u32,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `blk < dir.hdr.nblocks`.
    let bd = unsafe { &*dir.descs.add(blk as usize) };
    if bd.alg == u16::from(SIFT_CC_ALG_NONE) {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { read_sec_raw(rel, part, sec, bd.off, u64::from(bd.comp_len), dst)? };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let got = crc32c(unsafe { slice::from_raw_parts(dst, bd.comp_len as usize) });
        if got != bd.crc32c {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} block {blk} checksum mismatch.",
                sec.tag
            )));
        }
    } else {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe { sift_f2d_colz_available(c_int::from(bd.alg)) } {
            return Err(unsupported_err(
                format!(
                    "sift: section 0x{:04x} block {blk} uses unavailable compression algorithm {}",
                    sec.tag, bd.alg
                ),
                "Build pg_sift with support for the compression library that wrote the section.",
            ));
        }
        let comp_len = bd.comp_len as usize;
        let mut scratch = BlockScratchGuard::take(comp_len);
        let comp = scratch.slice_mut(comp_len);
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe {
            read_sec_raw(
                rel,
                part,
                sec,
                bd.off,
                u64::from(bd.comp_len),
                comp.as_mut_ptr(),
            )?
        };
        if crc32c(comp) != bd.crc32c {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} block {blk} checksum mismatch.",
                sec.tag
            )));
        }
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        if !unsafe {
            sift_f2d_colz_decompress(
                c_int::from(bd.alg),
                comp.as_ptr(),
                comp.len(),
                dst,
                bd.raw_len as usize,
            )
        } {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} block {blk} could not be decompressed.",
                sec.tag
            )));
        }
    }
    STAT_BLOCKS_DECODED.fetch_add(1, Ordering::Relaxed);
    STAT_BYTES_DECODED.fetch_add(u64::from(bd.raw_len), Ordering::Relaxed);
    STAT_COMP_BYTES_READ.fetch_add(u64::from(bd.comp_len), Ordering::Relaxed);
    Ok(())
}

fn cache_find(dir: &CSecBlockDir, blk: u32) -> Option<usize> {
    (0..SIFT_SEC_BLK_CACHE_SLOTS)
        .find(|&s| dir.cached_blk[s] == blk && !dir.cached_data[s].is_null())
}

unsafe fn cache_get(
    rel: *mut c_void,
    part: *const c_void,
    sec: &CSecDirEntry,
    dir: &mut CSecBlockDir,
    blk: u32,
) -> Result<*const u8, sift_host::SiftError> {
    if let Some(slot) = cache_find(dir, blk) {
        dir.cache_tick = dir.cache_tick.wrapping_add(1);
        dir.cached_age[slot] = dir.cache_tick;
        STAT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok(dir.cached_data[slot].cast_const());
    }
    let mut slot = 0usize;
    for s in 1..SIFT_SEC_BLK_CACHE_SLOTS {
        if dir.cached_blk[s] == u32::MAX {
            slot = s;
            break;
        }
        if dir.cached_blk[slot] != u32::MAX && dir.cached_age[s] < dir.cached_age[slot] {
            slot = s;
        }
    }
    if dir.cached_data[slot].is_null() {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let p = unsafe { pg_alloc(dir.cx, dir.hdr.block_size as usize, false) };
        if p.is_null() {
            return Err(oom_err());
        }
        dir.cached_data[slot] = p;
    }
    let dst = dir.cached_data[slot];
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    unsafe { decode_one_block(rel, part, sec, dir, blk, dst)? };
    dir.cached_blk[slot] = blk;
    dir.cache_tick = dir.cache_tick.wrapping_add(1);
    dir.cached_age[slot] = dir.cache_tick;
    Ok(dst.cast_const())
}

fn check_comp_hdr(
    sec: &CSecDirEntry,
    hdr: &SiftSecCompression,
) -> Result<(), sift_host::SiftError> {
    if (sec.flags & SIFT_SEC_FLAG_NO_CRC) != 0
        || sec.len <= (core::mem::size_of::<SiftSecCompression>() as u64)
        || !alloc_size_valid(hdr.raw_len)
        || hdr.raw_len > SIFT_SEC_DECOMP_MAX
        || hdr.raw_len <= sec.len
        || !section_codec_valid(sec.tag, hdr.alg)
        || hdr.reserved != [0; 7]
    {
        return Err(corrupt_err(format!(
            "Section 0x{:04x} has an invalid compression header.",
            sec.tag
        )));
    }
    // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
    if !unsafe { sift_f2d_colz_available(c_int::from(hdr.alg)) } {
        return Err(unsupported_err(
            format!(
                "sift: section 0x{:04x} uses unavailable compression algorithm {}",
                sec.tag, hdr.alg
            ),
            "Build pg_sift with support for the compression library that wrote the section.",
        ));
    }
    Ok(())
}

unsafe fn preagg_section_compat(sec: &CSecInput) -> u64 {
    if sec.data.is_null()
        || sec.fill.is_some()
        || (sec.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0
    {
        return 0;
    }
    let (raw, raw_len) = if sec.tag == SEC_PREAGG || sec.tag == SEC_PREAGG_ROLLUP {
        (sec.data.cast::<u8>(), sec.len)
    } else if sec.tag == SEC_DERIVED_LIST {
        if (sec.len as usize) < SIFT_DERIVED_HDR_SIZE {
            return 0;
        }
        // SAFETY: `sec.len >= SIFT_DERIVED_HDR_SIZE` checked above.
        let dhdr = unsafe { ptr::read_unaligned(sec.data.cast::<CSiftDerivedListHdr>()) };
        let magic = dhdr.magic;
        let preagg_off = dhdr.preagg_off;
        let preagg_len = dhdr.preagg_len;
        if magic != SIFT_DERIVED_MAGIC
            || (preagg_len as usize) < SIFT_PREAGG_HDR_SIZE
            || (preagg_off as usize) < SIFT_DERIVED_HDR_SIZE
            || u64::from(preagg_off) + u64::from(preagg_len) > sec.len
        {
            return 0;
        }
        (
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { sec.data.cast::<u8>().add(preagg_off as usize) },
            u64::from(preagg_len),
        )
    } else {
        return 0;
    };
    if (raw_len as usize) < SIFT_PREAGG_HDR_SIZE {
        return 0;
    }
    // SAFETY: `raw_len >= SIFT_PREAGG_HDR_SIZE` checked above.
    let phdr = unsafe { ptr::read_unaligned(raw.cast::<CSiftPreaggSecHdr>()) };
    if phdr.magic != SIFT_PREAGG_MAGIC {
        return 0;
    }
    if phdr.version >= SIFT_PREAGG_SEEK_VERSION {
        SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2 | SIFT_F25_PAG2_SEEK
    } else if phdr.version >= SIFT_PREAGG_SOA_VERSION {
        SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2
    } else if phdr.version >= SIFT_PREAGG_VERSION {
        SIFT_F24_PAG2_COMPACT
    } else {
        0
    }
}

/// # Safety
/// `dir` is a valid `SiftSecBlockDir*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_blocked_dir_raw_len(dir: *const CSecBlockDir) -> u64 {
    if dir.is_null() {
        0
    } else {
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { (*dir).hdr.raw_len }
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_part_compress_sections`.
pub unsafe extern "C" fn sift_rs_part_compress_sections(
    secs: *mut CSecInput,
    nsec: c_int,
    allow_blocked: bool,
    cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let s = if nsec <= 0 || secs.is_null() {
            &mut []
        } else {
            // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
            unsafe { slice::from_raw_parts_mut(secs, nsec as usize) }
        };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        let cx = unsafe { compress_sections_impl(s, allow_blocked, true)? };
        // SAFETY: C-ABI pointers and invariants validated at FFI boundary.
        unsafe { *cx_out = cx };
        Ok(())
    })
}

mod ext;
pub use ext::*;
