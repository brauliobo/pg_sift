//! Live Rust FFI implementation replacing `src/col/f2/scope/chunk_cow.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_PACK_LEVEL;
use sift_host::SiftError;

use super::{
    CRelFileLocator, INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE, SEC_SCOPE_COW_CHUNK, host_palloc,
    host_pfree,
};
use crate::c_host::{
    sift_host_colz_available, sift_host_colz_bound, sift_host_zstd_compress,
    sift_host_zstd_decompress,
};
use crate::ffi_guard;

use crate::f2::scope::common::SEC_SCOPE_COW_MM;
use crate::f2::scope::common::SIFT_SCOPE_COW_VERSION;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

/// Exact C ABI layout of `ScopeCowSpan` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowSpan {
    pub off: u64,
    pub len: u64,
    pub part_gen: u64,
    pub part_bytes: u64,
    pub header_blk: u32,
    pub crc: u32,
    pub tag: u16,
    pub pad: u16,
    pub part_off: u32,
    pub part_slot: u32,
    pub part_len: u32,
}

/// Exact C ABI header of `ScopeCowDir` (16 bytes, followed by `n` `CScopeCowSpan`s).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeCowDir {
    pub len: u64,
    pub n: u32,
    pub version: u32,
}

/// Exact C ABI layout of `ScopeHotSubKey` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeHotSubKey {
    pub locator: CRelFileLocator,
    pub pad: u32,
    pub chunk_gen: u64,
    pub stream_id: u32,
    pub sub_idx: u32,
}

pub(crate) use super::cow_rt::sift_f2b_hook_cow_batch_cost;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_flush_batch;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_link_run;
use super::cow_rt::sift_f2b_hook_cow_open_raw;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_plan_read_packed;
use super::cow_rt::sift_f2b_hook_cow_reader_read;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_repack_run;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_root_close_cx;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_root_open_dir;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_same_payload;
pub(crate) use super::cow_rt::sift_f2b_hook_cow_stats_add;
use super::cow_rt::sift_f2b_phase_visit_cow_span_index;
pub(crate) use super::pg_leaf::sift_f2b_hook_ctree_cow_ptr;
pub(crate) use super::pg_leaf::sift_f2b_hook_scope_write;
pub(crate) use super::pg_leaf::sift_f2b_hook_write_meta;
use super::pg_leaf::sift_pg_seg_corrupt as sift_f2b_hook_cow_seg_corrupt;

#[inline]
pub(crate) unsafe fn cow_spans<'a>(dir: *const CScopeCowDir) -> &'a [CScopeCowSpan] {
    // SAFETY: `dir` is a valid `ScopeCowDir` header followed by `dir.n` spans.
    let n = unsafe { (*dir).n as usize };
    if n == 0 {
        return &[];
    }
    // SAFETY: spans start at offset 16 immediately after `CScopeCowDir`.
    unsafe { slice::from_raw_parts(dir.add(1).cast::<CScopeCowSpan>(), n) }
}

#[inline]
pub(crate) unsafe fn cow_spans_mut<'a>(dir: *mut CScopeCowDir) -> &'a mut [CScopeCowSpan] {
    // SAFETY: `dir` is a valid mutable `ScopeCowDir` header followed by `dir.n` spans.
    let n = unsafe { (*dir).n as usize };
    if n == 0 {
        return &mut [];
    }
    // SAFETY: spans start at offset 16 immediately after `CScopeCowDir`.
    unsafe { slice::from_raw_parts_mut(dir.add(1).cast::<CScopeCowSpan>(), n) }
}

#[inline]
fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
fn span_index(spans: &[CScopeCowSpan], off: u64) -> usize {
    // SAFETY: records phase visit.
    unsafe { sift_f2b_phase_visit_cow_span_index() };
    spans.partition_point(|s| s.off + s.len <= off)
}

/// Replaces `sift_scope_cow_size` (`src/col/f2/scope/chunk_cow.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_cow_size(n: u32) -> u64 {
    (size_of::<CScopeCowDir>() as u64) + u64::from(n) * (size_of::<CScopeCowSpan>() as u64)
}

/// Replaces `sift_scope_cow_encode` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `dir`, `len_out`, `ptr_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_cow_encode(
    dir: *const CScopeCowDir,
    len_out: *mut u64,
    ptr_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let hdr = size_of::<CScopeCowDir>();
        // SAFETY: `dir` is valid.
        let n = unsafe { (*dir).n };
        let raw = (sift_scope_cow_size(n) as usize) - hdr;
        // SAFETY: pure bound calculation.
        let bound = unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, raw) };
        let cap = if bound <= MAX_ALLOC_SIZE - hdr {
            bound
        } else {
            0
        };
        let bytes = host_palloc(hdr + raw.max(cap), false)?.cast::<u8>();
        // SAFETY: copies 16-byte header into `bytes`.
        unsafe { ptr::copy_nonoverlapping(dir.cast::<u8>(), bytes, hdr) };
        let mut clen = 0usize;
        let mut eb = SiftErrBuf::zeroed();
        let compressed = if cap > 0 && raw > 0 {
            // SAFETY: `dir + 1` holds `raw` bytes and `bytes + hdr` holds `cap` bytes.
            unsafe {
                sift_host_zstd_compress(
                    dir.add(1).cast::<u8>(),
                    raw,
                    SIFT_SCOPE_PACK_LEVEL,
                    bytes.add(hdr),
                    cap,
                    &mut clen,
                    &mut eb,
                ) == SiftStatus::Ok
                    && clen > 0
                    && clen < raw
            }
        } else {
            false
        };
        let body_len = if compressed {
            clen
        } else {
            if raw > 0 {
                // SAFETY: copies uncompressed spans into `bytes + hdr`.
                unsafe { ptr::copy_nonoverlapping(dir.add(1).cast::<u8>(), bytes.add(hdr), raw) };
            }
            raw
        };
        // SAFETY: output pointers are writable.
        unsafe {
            *len_out = (hdr + body_len) as u64;
            *ptr_out = bytes.cast::<c_void>();
        }
        Ok(())
    })
}

struct CowOpenRaw {
    root_gen: u64,
    root_blk: u32,
    data_len: u64,
    sec_len: u64,
    raw_ptr: *mut u8,
}

unsafe fn cow_open_raw(
    rel: *mut c_void,
    root: *const c_void,
    data_sec: *const c_void,
) -> Result<CowOpenRaw, SiftError> {
    let (mut g, mut blk, mut dlen, mut slen, mut p) = (0u64, 0u32, 0u64, 0u64, ptr::null_mut());
    crate::guard::host_try(|eb| {
        // SAFETY: guarded PG section lookup & read inside `SIFT_HOST_TRY`.
        unsafe {
            sift_f2b_hook_cow_open_raw(
                rel, root, data_sec, &mut g, &mut blk, &mut dlen, &mut slen, &mut p, eb,
            )
        }
    })?;
    Ok(CowOpenRaw {
        root_gen: g,
        root_blk: blk,
        data_len: dlen,
        sec_len: slen,
        raw_ptr: p,
    })
}

fn cow_corrupt(rel: *mut c_void, root_gen: u64, msg: &core::ffi::CStr) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: raises `SIFT_SEG_CORRUPT` inside `SIFT_HOST_TRY`.
        unsafe { sift_f2b_hook_cow_seg_corrupt(rel, root_gen, msg.as_ptr(), eb) }
    })
}

/// Replaces `sift_scope_cow_open` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All non-optional pointers must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_open(
    rel: *mut c_void,
    root: *const c_void,
    data_sec: *const c_void,
    dir_out: *mut *const CScopeCowDir,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: default null output.
        unsafe { *dir_out = ptr::null() };
        // SAFETY: forwards validated PG pointers to `sift_f2b_hook_cow_open_raw`.
        let CowOpenRaw {
            root_gen,
            root_blk,
            data_len,
            sec_len,
            raw_ptr,
        } = unsafe { cow_open_raw(rel, root, data_sec) }?;
        if raw_ptr.is_null() {
            return Ok(());
        }
        let mut dir = raw_ptr.cast::<CScopeCowDir>();
        // SAFETY: `dir` has at least 16 bytes (verified by hook).
        let (ver, n, total_len) = unsafe { ((*dir).version, (*dir).n, (*dir).len) };
        let full_sz = sift_scope_cow_size(n);
        if ver != SIFT_SCOPE_COW_VERSION || sec_len > full_sz || full_sz > MAX_ALLOC_SIZE as u64 {
            return cow_corrupt(rel, root_gen, c"Invalid scope chunk directory.");
        }
        if sec_len < full_sz {
            // SAFETY: pure availability query.
            if !unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) } {
                return Err(SiftError::Unsupported {
                    msg: "sift index has a scope chunk directory compressed with Zstandard"
                        .to_owned(),
                    detail: String::new(),
                    hint: "Install the Zstandard library and rebuild pg_sift without SIFT_NO_ZSTD."
                        .to_owned(),
                });
            }
            let hdr_sz = size_of::<CScopeCowDir>();
            let unpacked = host_palloc(full_sz as usize, false)?.cast::<u8>();
            let mut eb = SiftErrBuf::uninit_header();
            // SAFETY: copies header and decompresses spans.
            let dst_st = unsafe {
                ptr::copy_nonoverlapping(raw_ptr, unpacked, hdr_sz);
                sift_host_zstd_decompress(
                    raw_ptr.add(hdr_sz),
                    (sec_len as usize) - hdr_sz,
                    unpacked.add(hdr_sz),
                    (full_sz as usize) - hdr_sz,
                    eb.as_mut_ptr(),
                )
            };
            if dst_st != SiftStatus::Ok {
                return cow_corrupt(rel, root_gen, c"Invalid compressed scope chunk directory.");
            }
            // SAFETY: `raw_ptr` came from PG `sift_part_read_section`.
            unsafe { host_pfree(raw_ptr.cast()) };
            dir = unpacked.cast::<CScopeCowDir>();
        }
        // SAFETY: `dir` holds `n` valid `ScopeCowSpan` entries.
        let spans = unsafe { cow_spans(dir) };
        let mut end = 0u64;
        let mut nlocal = total_len;
        for (i, s) in spans.iter().enumerate() {
            let slot = s.part_slot as usize;
            let bad = s.off < end
                || s.len == 0
                || !range_within(s.off, s.len, total_len)
                || s.part_gen == 0
                || s.part_gen == root_gen
                || s.header_blk == root_blk
                || slot > i
                || spans[slot].part_gen != s.part_gen
                || spans[slot].header_blk != s.header_blk
                || spans[slot].tag != s.tag
                || spans[slot].part_len != s.part_len
                || s.header_blk == INVALID_BLOCK_NUMBER
                || s.tag < SEC_SCOPE_COW_CHUNK
                || s.tag > SEC_SCOPE_COW_MM;
            if bad {
                return cow_corrupt(rel, root_gen, c"Invalid scope chunk reference.");
            }
            end = s.off + s.len;
            nlocal -= s.len;
        }
        if nlocal != data_len {
            return cow_corrupt(
                rel,
                root_gen,
                c"Scope chunk directory does not match the root stream.",
            );
        }
        // SAFETY: `dir_out` is writable.
        unsafe { *dir_out = dir };
        Ok(())
    })
}

/// Replaces `sift_scope_cow_has_range` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `dir` may be null or a valid `const ScopeCowDir *`.
pub(crate) unsafe fn sift_scope_cow_has_range(
    dir: *const CScopeCowDir,
    off: u64,
    len: u64,
    tag: u16,
) -> bool {
    if dir.is_null() || len == 0 {
        return false;
    }
    // SAFETY: `dir` is valid.
    let (dlen, spans) = unsafe { ((*dir).len, cow_spans(dir)) };
    if spans.is_empty() || !range_within(off, len, dlen) {
        return false;
    }
    let end = off + len;
    let mut pos = off;
    for s in &spans[span_index(spans, off)..] {
        if pos >= end {
            break;
        }
        if s.off != pos || s.len == 0 || s.len > end - pos || s.tag != tag || s.part_gen == 0 {
            return false;
        }
        pos += s.len;
    }
    pos == end
}

/// Replaces `sift_scope_cow_key` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `dir` and `key` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_cow_key(
    dir: *const CScopeCowDir,
    off: u64,
    len: u64,
    key: *mut CScopeHotSubKey,
) {
    if dir.is_null() || key.is_null() {
        return;
    }
    // SAFETY: `dir` and `key` are valid.
    let spans = unsafe { cow_spans(dir) };
    let i = span_index(spans, off);
    if let Some(s) = spans.get(i)
        && s.off == off
        && s.len == len
    {
        // SAFETY: `key` is writable.
        unsafe {
            (*key).chunk_gen = s.part_gen;
            (*key).stream_id = s.part_off;
        }
    }
}

/// Replaces `sift_scope_cow_copy_spans` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_rs_f2b_cow_copy_spans(
    prior: *const CScopeCowDir,
    old_off: u64,
    len: u64,
    tag: u16,
    new_off: u64,
    spans_p: *mut *mut CScopeCowSpan,
    borrowed_p: *mut *mut u64,
    nspans_p: *mut u32,
    cap_p: *mut u32,
    borrowed_total: *mut u64,
    mcxt: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: pure range check on `prior`.
        if !unsafe { sift_scope_cow_has_range(prior, old_off, len, tag) } {
            // SAFETY: `ok_out` is writable.
            unsafe { *ok_out = false };
            return Ok(());
        }
        // SAFETY: `prior` is valid and non-null.
        let pspans = unsafe { cow_spans(prior) };
        let mut pos = old_off;
        let mut i = span_index(pspans, old_off);
        while pos < old_off + len {
            let mut s = pspans[i];
            i += 1;
            // SAFETY: caller pointers are valid.
            let (nspans, cap) = unsafe { (&mut *nspans_p, &mut *cap_p) };
            if *nspans == *cap {
                let ncap = (*cap).saturating_mul(2).max(16).max(*nspans + 1);
                // SAFETY: grows PG buffers inside `mcxt` via `host_grow_buf`.
                unsafe {
                    let mut sp_raw = (*spans_p).cast::<u8>();
                    let mut sp_cap = (*cap as usize) * size_of::<CScopeCowSpan>();
                    let mut br_raw = (*borrowed_p).cast::<u8>();
                    let mut br_cap = (*cap as usize) * size_of::<u64>();
                    super::host_grow_buf(
                        mcxt.cast::<HostMemCtx>(),
                        &mut sp_raw,
                        &mut sp_cap,
                        (ncap as usize) * size_of::<CScopeCowSpan>(),
                    )?;
                    *spans_p = sp_raw.cast::<CScopeCowSpan>();
                    super::host_grow_buf(
                        mcxt.cast::<HostMemCtx>(),
                        &mut br_raw,
                        &mut br_cap,
                        (ncap as usize) * size_of::<u64>(),
                    )?;
                    *borrowed_p = br_raw.cast::<u64>();
                }
                *cap = ncap;
            }
            s.off = new_off + (s.off - old_off);
            // SAFETY: updates caller arrays and counters within capacity.
            unsafe {
                *borrowed_total += s.len;
                *(*spans_p).add(*nspans as usize) = s;
                *(*borrowed_p).add(*nspans as usize) = *borrowed_total;
                *nspans += 1;
            }
            pos += s.len;
        }
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = true };
        Ok(())
    })
}

/// Replaces `sift_scope_cow_read` (`src/col/f2/scope/chunk_cow.c`).
///
/// # Safety
/// `r`, `dst`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_cow_read(
    r: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded COW read inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_cow_reader_read(r, off, len, dst, eb) }
        })
    })
}
