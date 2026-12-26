//! Live C-ABI cutover replacing `src/col/f2/part/read.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::common::{
    corrupt_err, err_from_buf, scope_alloc, scope_free, status_from_eb,
};
use crate::f2::storage::granule::part::sift_r3_gp_chunk_context;
use crate::f2::storage::l0::gbuf::CByteRange;
use crate::f2::storage::l0::rowbuf::sift_r3_rb_alloc;
use crate::f2::storage::part::base::wide::{wide_read_bytes_impl, wide_read_ranges_impl};
use crate::f2::storage::part::base::{
    CBlockReq, CCopySlice, CSecDecoded, CSecDirEntry, SIFT_PAGE_PAYLOAD,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_SEC_DECOMP_MAX, SIFT_SEC_FLAG_BLOCKED,
    SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC, part_decoded_slot,
    part_extents, part_extlist_pages, part_flags, part_header_blk, part_inline_len,
    part_inline_payload, part_is_packed, part_nextlist_pages, part_nsec, part_pagestart,
    part_part_gen, part_part_id, part_remote, part_secdir, part_stream_bytes, part_total_extents,
    part_wide, sift_r3_part_blocked_decomp_all_try, sift_r3_part_blocked_dir_open_try,
    sift_r3_part_blocked_dir_raw_len, sift_r3_part_blocked_read_slice_try, sift_r3_part_crc32c,
    sift_r3_part_decomp_prefix_try, sift_r3_part_decomp_section_try,
    sift_r3_part_ios_exec_slices_try, sift_r3_part_read_page_cached_try,
    sift_r3_part_read_single_req_try, sift_r3_part_read_streamed_try,
    sift_r3_part_tier_read_ranges_try, sift_r3_part_tier_read_try,
};

#[inline]
fn is_inline(part: *const c_void) -> bool {
    (part_flags(part) & SIFT_PART_FLAG_INLINE_STREAM) != 0
}

#[inline]
fn range_within(off: u64, len: u64, limit: u64) -> bool {
    off <= limit && len <= limit - off
}

fn check_range(part: *const c_void, off: u64, len: u64) -> Result<(), SiftError> {
    let limit = if is_inline(part) {
        part_inline_len(part) as u64
    } else {
        part_stream_bytes(part)
    };
    if !range_within(off, len, limit) {
        return Err(corrupt_err(format!(
            "A read of {len} bytes at {off} is past the {limit} bytes of the stream."
        )));
    }
    Ok(())
}

pub(crate) fn part_read_phys_bytes_impl(
    rel: *mut c_void,
    part: *const c_void,
    phys_off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    if len == 0 {
        return Ok(());
    }
    let first = phys_off / (SIFT_PAGE_PAYLOAD as u64);
    let last = (phys_off + len - 1) / (SIFT_PAGE_PAYLOAD as u64);
    let mut eb = SiftErrBuf::zeroed();
    let st = if first == last {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let blk = unsafe { sift_part_page_block(part, first) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_part_read_page_cached_try(
                rel,
                part,
                blk,
                phys_off % (SIFT_PAGE_PAYLOAD as u64),
                len,
                dst.cast(),
                &mut eb,
            )
        }
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_part_read_streamed_try(rel, part, phys_off, len, dst.cast(), &mut eb) }
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

pub(crate) fn part_read_bytes_impl(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    check_range(part, off, len)?;
    if len == 0 {
        return Ok(());
    }
    let remote = part_remote(part);
    if !remote.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_part_tier_read_try(rel, remote, off, len, dst, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        return Ok(());
    }
    if !part_wide(part).is_null() {
        return wide_read_bytes_impl(rel, part, off, len, dst);
    }
    if is_inline(part) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(
                part_inline_payload(part).add(off as usize).cast::<u8>(),
                dst.cast::<u8>(),
                len as usize,
            );
        }
        return Ok(());
    }
    part_read_phys_bytes_impl(rel, part, off, len, dst)
}

fn read_stored_section(
    rel: *mut c_void,
    part: *const c_void,
    s: &CSecDirEntry,
) -> Result<*mut c_char, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_mcxt_current() };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let out = unsafe { sift_r3_rb_alloc(cx, (s.len as usize).max(1), false, true, &mut eb) };
    if out.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        if s.len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    part_inline_payload(part).add(s.off as usize).cast::<u8>(),
                    out.cast::<u8>(),
                    s.len as usize,
                );
            }
        }
    } else {
        part_read_bytes_impl(rel, part, s.off, s.len, out)?;
    }
    if (s.flags & SIFT_SEC_FLAG_NO_CRC) == 0
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && s.crc32c != unsafe { sift_r3_part_crc32c(out, s.len as usize) }
    {
        return Err(corrupt_err(format!(
            "Section 0x{:04x} of the part does not match its checksum.",
            s.tag
        )));
    }
    Ok(out.cast())
}

fn decoded_slot(
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> Result<(*mut CSecDecoded, *mut c_void), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_gp_chunk_context(part_extents(part).cast()) };
    let slot = part_decoded_slot(part);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut decoded = unsafe { *slot };
    if decoded.is_null() {
        let mut eb = SiftErrBuf::zeroed();
        let bytes = (part_nsec(part) as usize).max(1) * core::mem::size_of::<CSecDecoded>();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let p = unsafe { sift_r3_rb_alloc(cx, bytes, true, false, &mut eb) };
        if p.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        decoded = p.cast();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *slot = decoded };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let idx = unsafe { sec.offset_from(part_secdir(part)) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok((unsafe { decoded.add(idx) }, cx))
}

fn blocked_dir(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> Result<*mut c_void, SiftError> {
    let (entry, cx) = decoded_slot(part, sec)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*entry).blk_dir.is_null() } {
        let mut dir = ptr::null_mut();
        let mut eb = SiftErrBuf::zeroed();
        let st =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_part_blocked_dir_open_try(rel, part, sec, cx, &mut dir, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*entry).blk_dir = dir };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(unsafe { (*entry).blk_dir })
}

fn decoded_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
) -> Result<*const CSecDecoded, SiftError> {
    let (entry, cx) = decoded_slot(part, sec)?;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let s = unsafe { &*sec };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*entry).data.is_null() } {
        let mut data = ptr::null();
        let mut len = 0u64;
        let mut eb = SiftErrBuf::zeroed();
        if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let dir = blocked_dir(rel, part, sec)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_blocked_decomp_all_try(
                    rel, part, sec, dir, cx, &mut len, &mut data, &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        } else {
            if s.len >= SIFT_SEC_DECOMP_MAX {
                return Err(corrupt_err(format!(
                    "Compressed section 0x{:04x} exceeds its size limit.",
                    s.tag
                )));
            }
            let stored = read_stored_section(rel, part, s)?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_decomp_section_try(
                    rel, part, sec, stored, cx, &mut len, &mut data, &mut eb,
                )
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(stored.cast()) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*entry).data = data;
            (*entry).len = len;
        }
    }
    Ok(entry)
}

fn part_read_section_bytes_impl(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let s = unsafe { &*sec };
    if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let decoded = unsafe { *part_decoded_slot(part) };
        if !decoded.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let idx = unsafe { sec.offset_from(part_secdir(part)) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let entry = unsafe { &*decoded.add(idx) };
            if !entry.data.is_null() {
                if !range_within(off, len, entry.len) {
                    return Err(corrupt_err(format!(
                        "A read of {len} bytes at {off} is past the {} bytes of section 0x{:04x}.",
                        entry.len, s.tag
                    )));
                }
                if len > 0 {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        ptr::copy_nonoverlapping(
                            entry.data.add(off as usize).cast::<u8>(),
                            dst.cast::<u8>(),
                            len as usize,
                        );
                    }
                }
                return Ok(());
            }
        }
        let dir = blocked_dir(rel, part, sec)?;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st = unsafe {
            sift_r3_part_blocked_read_slice_try(rel, part, sec, dir, off, len, dst, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        return Ok(());
    }
    let entry = if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        Some(unsafe { &*decoded_section(rel, part, sec)? })
    } else {
        None
    };
    let size = entry.map_or(s.len, |e| e.len);
    if !range_within(off, len, size) {
        return Err(corrupt_err(format!(
            "A read of {len} bytes at {off} is past the {size} bytes of section 0x{:04x}.",
            s.tag
        )));
    }
    if let Some(e) = entry {
        if len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    e.data.add(off as usize).cast::<u8>(),
                    dst.cast::<u8>(),
                    len as usize,
                );
            }
        }
    } else if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
        if len > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(
                    part_inline_payload(part)
                        .add((s.off + off) as usize)
                        .cast::<u8>(),
                    dst.cast::<u8>(),
                    len as usize,
                );
            }
        }
    } else {
        part_read_bytes_impl(rel, part, s.off + off, len, dst)?;
    }
    Ok(())
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section(part: *const c_void, tag: u16) -> *const CSecDirEntry {
    let secdir = part_secdir(part);
    let mut lo: c_int = 0;
    let mut hi: c_int = part_nsec(part) as c_int - 1;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { secdir.add(mid as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let t = unsafe { (*s).tag };
        if t == tag {
            return s;
        }
        if t < tag {
            lo = mid + 1;
        } else {
            hi = mid - 1;
        }
    }
    ptr::null()
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_page_block(part: *const c_void, page: u64) -> u32 {
    let total = part_total_extents(part);
    debug_assert!(total > 0);
    let ps = part_pagestart(part);
    let exts = part_extents(part);
    let mut lo = 0u32;
    let mut hi = total - 1;
    while lo < hi {
        let mid = lo + ((hi - lo + 1) >> 1);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *ps.add(mid as usize) } <= page {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ext = unsafe { &*exts.add(lo as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    ext.start + (page - unsafe { *ps.add(lo as usize) }) as u32
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_slice_ranges(
    part: *const c_void,
    sorted: *const CByteRange,
    n: c_int,
    reqs: *mut CBlockReq,
    slices: *mut CCopySlice,
) -> u32 {
    let mut nreqs = 0u32;
    let mut nslices = 0u32;
    for i in 0..n as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { *sorted.add(i) };
        let mut off = r.off;
        let mut len = r.len as u64;
        let mut done = 0u32;
        while len > 0 {
            let page = off / (SIFT_PAGE_PAYLOAD as u64);
            let in_page = off % (SIFT_PAGE_PAYLOAD as u64);
            let k = len.min((SIFT_PAGE_PAYLOAD as u64) - in_page);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if nreqs == 0 || unsafe { (*reqs.add(nreqs as usize - 1)).logical_page } != page as u32
            {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *reqs.add(nreqs as usize) = CBlockReq {
                        blkno: sift_part_page_block(part, page),
                        logical_page: page as u32,
                        slice_first: nslices,
                        slice_count: 0,
                    };
                }
                nreqs += 1;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                (*reqs.add(nreqs as usize - 1)).slice_count += 1;
                *slices.add(nslices as usize) = CCopySlice {
                    page_off: in_page as u16,
                    len: k as u16,
                    dst_off: r.dst_off + done,
                };
            }
            nslices += 1;
            off += k;
            len -= k;
            done += k as u32;
        }
    }
    nreqs
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_phys_bytes(
    rel: *mut c_void,
    part: *const c_void,
    phys_off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        part_read_phys_bytes_impl(rel, part, phys_off, len, dst)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_bytes(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, { part_read_bytes_impl(rel, part, off, len, dst) })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_ranges(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nu = n.max(0) as usize;
        if !part_wide(part).is_null() {
            for i in 0..nu {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *ranges.add(i) };
                check_range(part, r.off, r.len as u64)?;
            }
            return wide_read_ranges_impl(rel, part, ranges, n, dst_base, mode);
        }
        let remote = part_remote(part);
        if !remote.is_null() {
            for i in 0..nu {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *ranges.add(i) };
                check_range(part, r.off, r.len as u64)?;
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_tier_read_ranges_try(rel, remote, ranges, n, dst_base, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(());
        }
        if is_inline(part) {
            for i in 0..nu {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let r = unsafe { *ranges.add(i) };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                part_read_bytes_impl(rel, part, r.off, r.len as u64, unsafe {
                    dst_base.add(r.dst_off as usize).cast()
                })?;
            }
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let mut sorted: Vec<CByteRange> = (0..nu).map(|i| unsafe { *ranges.add(i) }).collect();
        sorted.sort_unstable_by_key(|r| r.off);
        let mut cap = 0u64;
        for r in &sorted {
            check_range(part, r.off, r.len as u64)?;
            if r.len > 0 {
                cap += ((r.off + r.len as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64))
                    - (r.off / (SIFT_PAGE_PAYLOAD as u64))
                    + 1;
            }
        }
        let mut reqs = vec![CBlockReq::default(); (cap as usize).max(1)];
        let mut slices = vec![CCopySlice::default(); (cap as usize).max(1)];
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let nreqs = unsafe {
            sift_part_slice_ranges(
                part,
                sorted.as_ptr(),
                n,
                reqs.as_mut_ptr(),
                slices.as_mut_ptr(),
            )
        };
        let mut eb = SiftErrBuf::zeroed();
        if nreqs == 1 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_read_single_req_try(
                    rel,
                    part,
                    reqs.as_ptr(),
                    slices.as_ptr(),
                    dst_base,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        } else if nreqs > 1 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_ios_exec_slices_try(
                    rel,
                    reqs.as_ptr(),
                    nreqs,
                    slices.as_ptr(),
                    dst_base,
                    part_part_gen(part),
                    part_part_id(part),
                    mode,
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_section_length(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*sec };
        let res = if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let dir = blocked_dir(rel, part, sec)?;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_part_blocked_dir_raw_len(dir) }
        } else if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*decoded_section(rel, part, sec)?).len }
        } else {
            s.len
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = res };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let sec = unsafe { sift_part_section(part, tag) };
        if sec.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*sec };
        if (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let entry = unsafe { &*decoded_section(rel, part, sec)? };
            let copy = scope_alloc((entry.len as usize).max(1), false)?;
            if entry.len > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        entry.data.cast::<u8>(),
                        copy.cast::<u8>(),
                        entry.len as usize,
                    )
                };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *len_out = entry.len;
                *out = copy;
            }
            return Ok(());
        }
        let stored = read_stored_section(rel, part, s)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *len_out = s.len;
            *out = stored.cast();
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_view_section(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*sec };
        let p = if (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*decoded_section(rel, part, sec)?).data.cast() }
        } else {
            read_stored_section(rel, part, s)?.cast()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = p };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section_prefix(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*sec };
        if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            return part_read_section_bytes_impl(rel, part, sec, 0, len, dst);
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let decoded = unsafe { *part_decoded_slot(part) };
        let have_dec = !decoded.is_null() && {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let idx = unsafe { sec.offset_from(part_secdir(part)) } as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            !unsafe { (*decoded.add(idx)).data.is_null() }
        };
        if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 && !have_dec {
            if s.len >= SIFT_SEC_DECOMP_MAX {
                return Err(corrupt_err(format!(
                    "Compressed section 0x{:04x} exceeds its size limit.",
                    s.tag
                )));
            }
            let stored = read_stored_section(rel, part, s)?;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_decomp_prefix_try(rel, part, sec, stored, dst, len, &mut eb)
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(stored.cast()) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(());
        }
        part_read_section_bytes_impl(rel, part, sec, 0, len, dst)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section_bytes(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        part_read_section_bytes_impl(rel, part, sec, off, len, dst)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section_kept(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let kept = unsafe { sift_r3_rb_alloc(cx, (len as usize).max(1), false, false, &mut eb) };
        if kept.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        if let Err(e) = part_read_section_bytes_impl(rel, part, sec, off, len, kept) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(kept) };
            return Err(e);
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = kept };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_blocks(
    part: *const c_void,
    n_out: *mut c_int,
    out: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nextlist = part_nextlist_pages(part);
        let text = part_total_extents(part);
        let total = 1usize + (nextlist as usize) + (text as usize);
        let exts =
            scope_alloc(total.max(1) * core::mem::size_of::<CExtent>(), false)?.cast::<CExtent>();
        if part_is_packed(part) || !part_remote(part).is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *n_out = 0;
                *out = exts;
            }
            return Ok(());
        }
        let mut k = 0usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *exts.add(k) = CExtent {
                start: part_header_blk(part),
                nblocks: 1,
            };
        }
        k += 1;
        let ep = part_extlist_pages(part);
        for i in 0..nextlist as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *exts.add(k) = CExtent {
                    start: *ep.add(i),
                    nblocks: 1,
                };
            }
            k += 1;
        }
        if text > 0 {
            // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
            unsafe { ptr::copy_nonoverlapping(part_extents(part), exts.add(k), text as usize) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *n_out = total as c_int;
            *out = exts;
        }
        Ok(())
    })
}
