//! Live C-ABI cutover replacing `src/col/f2/part/read.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
fn is_inline(part: *const sift_pg_col::host::types::CSiftPart) -> bool {
    (part_flags(part) & SIFT_PART_FLAG_INLINE_STREAM) != 0
}

#[inline]
fn range_within(off: u64, len: u64, limit: u64) -> bool {
    off <= limit && len <= limit - off
}

fn check_range(
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
) -> Result<(), SiftError> {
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
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    phys_off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if len == 0 {
            return Ok(());
        }
        let first = phys_off / (SIFT_PAGE_PAYLOAD as u64);
        let last = (phys_off + len - 1) / (SIFT_PAGE_PAYLOAD as u64);
        let mut eb = SiftErrBuf::zeroed();
        let st = if first == last {
            let blk = sift_part_page_block(part, first);

            sift_r3_part_read_page_cached_try(
                rel,
                part,
                blk,
                phys_off % (SIFT_PAGE_PAYLOAD as u64),
                len,
                dst.cast(),
                &mut eb,
            )
        } else {
            sift_r3_part_read_streamed_try(rel, part, phys_off, len, dst.cast(), &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}

pub(crate) fn part_read_bytes_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        check_range(part, off, len)?;
        if len == 0 {
            return Ok(());
        }
        let remote = part_remote(part);
        if !remote.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_r3_part_tier_read_try(rel, remote, off, len, dst, &mut eb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(());
        }
        if !part_wide(part).is_null() {
            return wide_read_bytes_impl(rel, part, off, len, dst);
        }
        if is_inline(part) {
            ptr::copy_nonoverlapping(
                part_inline_payload(part).add(off as usize).cast::<u8>(),
                dst.cast::<u8>(),
                len as usize,
            );

            return Ok(());
        }
        part_read_phys_bytes_impl(rel, part, off, len, dst)
    }
}

fn read_stored_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    s: &CSecDirEntry,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let cx = sift_r3_mcxt_current();
        let out = sift_r3_rb_alloc(cx, (s.len as usize).max(1), false, true, &mut eb);
        if out.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            if s.len > 0 {
                ptr::copy_nonoverlapping(
                    part_inline_payload(part).add(s.off as usize).cast::<u8>(),
                    out.cast::<u8>(),
                    s.len as usize,
                );
            }
        } else {
            part_read_bytes_impl(rel, part, s.off, s.len, out)?;
        }
        if (s.flags & SIFT_SEC_FLAG_NO_CRC) == 0
            && s.crc32c != sift_r3_part_crc32c(out, s.len as usize)
        {
            return Err(corrupt_err(format!(
                "Section 0x{:04x} of the part does not match its checksum.",
                s.tag
            )));
        }
        Ok(out.cast())
    }
}

fn decoded_slot(
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> Result<(*mut CSecDecoded, *mut c_void), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let cx = sift_r3_gp_chunk_context(part_extents(part).cast());
        let slot = part_decoded_slot(part);
        let mut decoded = *slot;
        if decoded.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let bytes = (part_nsec(part) as usize).max(1) * core::mem::size_of::<CSecDecoded>();
            let p = sift_r3_rb_alloc(cx.cast(), bytes, true, false, &mut eb);
            if p.is_null() {
                return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
            }
            decoded = p.cast();
            *slot = decoded;
        }
        let idx = sec.offset_from(part_secdir(part)) as usize;
        Ok((decoded.add(idx), cx))
    }
}

fn blocked_dir(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (entry, cx) = decoded_slot(part, sec)?;
        if (*entry).blk_dir.is_null() {
            let mut dir = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            let st = sift_r3_part_blocked_dir_open_try(rel, part, sec, cx, &mut dir, &mut eb);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            (*entry).blk_dir = dir;
        }
        Ok((*entry).blk_dir)
    }
}

fn decoded_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
) -> Result<*const CSecDecoded, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (entry, cx) = decoded_slot(part, sec)?;
        let s = &*sec;
        if (*entry).data.is_null() {
            let mut data = ptr::null();
            let mut len = 0u64;
            let mut eb = SiftErrBuf::zeroed();
            if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
                let dir = blocked_dir(rel, part, sec)?;
                let st = sift_r3_part_blocked_decomp_all_try(
                    rel, part, sec, dir, cx, &mut len, &mut data, &mut eb,
                );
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
                let st = sift_r3_part_decomp_section_try(
                    rel.cast(),
                    part,
                    sec,
                    stored,
                    cx,
                    &mut len,
                    &mut data,
                    &mut eb,
                );
                scope_free(stored);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }

            (*entry).data = data;
            (*entry).len = len;
        }
        Ok(entry)
    }
}

pub(crate) unsafe fn part_read_section_bytes_impl(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*sec;
        if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let decoded = *part_decoded_slot(part);
            if !decoded.is_null() {
                let idx = sec.offset_from(part_secdir(part)) as usize;
                let entry = &*decoded.add(idx);
                if !entry.data.is_null() {
                    if !range_within(off, len, entry.len) {
                        return Err(corrupt_err(format!(
                            "A read of {len} bytes at {off} is past the {} bytes of section 0x{:04x}.",
                            entry.len, s.tag
                        )));
                    }
                    if len > 0 {
                        ptr::copy_nonoverlapping(
                            entry.data.add(off as usize).cast::<u8>(),
                            dst.cast::<u8>(),
                            len as usize,
                        );
                    }
                    return Ok(());
                }
            }
            let dir = blocked_dir(rel, part, sec)?;
            sift_r3_part_blocked_read_slice_try(rel, part, sec, dir, off, len, dst)?;
            return Ok(());
        }
        let entry = if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            Some(&*decoded_section(rel, part, sec)?)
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
                ptr::copy_nonoverlapping(
                    e.data.add(off as usize).cast::<u8>(),
                    dst.cast::<u8>(),
                    len as usize,
                );
            }
        } else if (s.flags & SIFT_SEC_FLAG_INLINE) != 0 {
            if len > 0 {
                ptr::copy_nonoverlapping(
                    part_inline_payload(part)
                        .add((s.off + off) as usize)
                        .cast::<u8>(),
                    dst.cast::<u8>(),
                    len as usize,
                );
            }
        } else {
            part_read_bytes_impl(rel, part, s.off + off, len, dst)?;
        }
        Ok(())
    }
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_section(
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
) -> *const CSecDirEntry {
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
pub unsafe extern "C" fn sift_part_page_block(
    part: *const sift_pg_col::host::types::CSiftPart,
    page: u64,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let total = part_total_extents(part);
        debug_assert!(total > 0);
        let ps = part_pagestart(part);
        let exts = part_extents(part);
        let mut lo = 0u32;
        let mut hi = total - 1;
        while lo < hi {
            let mid = lo + ((hi - lo + 1) >> 1);
            if *ps.add(mid as usize) <= page {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let ext = &*exts.add(lo as usize);
        ext.start + (page - *ps.add(lo as usize)) as u32
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_part_slice_ranges(
    part: *const sift_pg_col::host::types::CSiftPart,
    sorted: *const CByteRange,
    n: c_int,
    reqs: *mut CBlockReq,
    slices: *mut CCopySlice,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut nreqs = 0u32;
        let mut nslices = 0u32;
        for &r in sift_pg_base::guard::opt_slice(sorted, n as usize) {
            let mut off = r.off;
            let mut len = r.len as u64;
            let mut done = 0u32;
            while len > 0 {
                let page = off / (SIFT_PAGE_PAYLOAD as u64);
                let in_page = off % (SIFT_PAGE_PAYLOAD as u64);
                let k = len.min((SIFT_PAGE_PAYLOAD as u64) - in_page);
                if nreqs == 0 || (*reqs.add(nreqs as usize - 1)).logical_page != page as u32 {
                    *reqs.add(nreqs as usize) = CBlockReq {
                        blkno: sift_part_page_block(part, page),
                        logical_page: page as u32,
                        slice_first: nslices,
                        slice_count: 0,
                    };

                    nreqs += 1;
                }

                (*reqs.add(nreqs as usize - 1)).slice_count += 1;
                *slices.add(nslices as usize) = CCopySlice {
                    page_off: in_page as u16,
                    len: k as u16,
                    dst_off: r.dst_off + done,
                };

                nslices += 1;
                off += k;
                len -= k;
                done += k as u32;
            }
        }
        nreqs
    }
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_read_bytes(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    part_read_bytes_impl(rel, part, off, len, dst)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_ranges(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let nu = n.max(0) as usize;
            if !part_wide(part).is_null() {
                for &r in sift_pg_base::guard::opt_slice(ranges, nu) {
                    check_range(part, r.off, r.len as u64)?;
                }
                return wide_read_ranges_impl(rel, part, ranges, n, dst_base, mode);
            }
            let remote = part_remote(part);
            if !remote.is_null() {
                for &r in sift_pg_base::guard::opt_slice(ranges, nu) {
                    check_range(part, r.off, r.len as u64)?;
                }
                sift_r3_part_tier_read_ranges_try(rel, remote, ranges, n, dst_base)?;
                return Ok(());
            }
            if is_inline(part) {
                for &r in sift_pg_base::guard::opt_slice(ranges, nu) {
                    part_read_bytes_impl(
                        rel,
                        part,
                        r.off,
                        r.len as u64,
                        dst_base.add(r.dst_off as usize).cast(),
                    )?;
                }
                return Ok(());
            }
            let mut sorted: Vec<CByteRange> = (0..nu).map(|i| *ranges.add(i)).collect();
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
            let nreqs = sift_part_slice_ranges(
                part,
                sorted.as_ptr(),
                n,
                reqs.as_mut_ptr(),
                slices.as_mut_ptr(),
            );
            let mut eb = SiftErrBuf::zeroed();
            if nreqs == 1 {
                let st = sift_r3_part_read_single_req_try(
                    rel,
                    part,
                    reqs.as_ptr(),
                    slices.as_ptr(),
                    dst_base,
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            } else if nreqs > 1 {
                let st = sift_r3_part_ios_exec_slices_try(
                    rel,
                    reqs.as_ptr(),
                    nreqs,
                    slices.as_ptr(),
                    dst_base,
                    part_part_gen(part),
                    part_part_id(part),
                    mode,
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_section_length(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    out: *mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*sec;
        let res = if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            let dir = blocked_dir(rel, part, sec)?;
            sift_r3_part_blocked_dir_raw_len(dir)
        } else if (s.flags & SIFT_SEC_FLAG_COMPRESSED) != 0 {
            (*decoded_section(rel, part, sec)?).len
        } else {
            s.len
        };
        *out = res;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    tag: u16,
    len_out: *mut u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let sec = sift_part_section(part, tag);
            if sec.is_null() {
                *out = ptr::null_mut();
                return Ok(());
            }
            let s = &*sec;
            if (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 {
                let entry = &*decoded_section(rel, part, sec)?;
                let copy = scope_alloc((entry.len as usize).max(1), false)?;
                if entry.len > 0 {
                    ptr::copy_nonoverlapping(
                        entry.data.cast::<u8>(),
                        copy.cast::<u8>(),
                        entry.len as usize,
                    );
                }

                *len_out = entry.len;
                *out = copy;

                return Ok(());
            }
            let stored = read_stored_section(rel, part, s)?;

            *len_out = s.len;
            *out = stored.cast();

            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_view_section(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    out: *mut *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*sec;
        let p = if (s.flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0 {
            (*decoded_section(rel, part, sec)?).data.cast()
        } else {
            read_stored_section(rel, part, s)?.cast()
        };
        *out = p;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_read_section_prefix(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    len: u64,
    dst: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = &*sec;
        if (s.flags & SIFT_SEC_FLAG_BLOCKED) != 0 {
            return part_read_section_bytes_impl(rel, part, sec, 0, len, dst);
        }
        let decoded = *part_decoded_slot(part);
        let have_dec = !decoded.is_null() && {
            let idx = sec.offset_from(part_secdir(part)) as usize;
            !(*decoded.add(idx)).data.is_null()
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
            let st =
                sift_r3_part_decomp_prefix_try(rel.cast(), part, sec, stored, dst, len, &mut eb);
            scope_free(stored);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            return Ok(());
        }
        part_read_section_bytes_impl(rel, part, sec, 0, len, dst)
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_part_read_section_bytes(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || unsafe { part_read_section_bytes_impl(rel, part, sec, off, len, dst) };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_read_section_kept(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    off: u64,
    len: u64,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let kept = sift_r3_rb_alloc(cx, (len as usize).max(1), false, false, &mut eb);
        if kept.is_null() {
            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
        }
        if let Err(e) = part_read_section_bytes_impl(rel, part, sec, off, len, kept) {
            scope_free(kept);
            return Err(e);
        }
        *out = kept;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_part_blocks(
    part: *const sift_pg_col::host::types::CSiftPart,
    n_out: *mut c_int,
    out: *mut *mut CExtent,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let nextlist = part_nextlist_pages(part);
        let text = part_total_extents(part);
        let total = 1usize + (nextlist as usize) + (text as usize);
        let exts =
            scope_alloc(total.max(1) * core::mem::size_of::<CExtent>(), false)?.cast::<CExtent>();
        if part_is_packed(part) || !part_remote(part).is_null() {
            *n_out = 0;
            *out = exts;

            return Ok(());
        }
        let mut k = 0usize;

        *exts.add(k) = CExtent {
            start: part_header_blk(part),
            nblocks: 1,
        };

        k += 1;
        let ep = part_extlist_pages(part);
        for i in 0..nextlist as usize {
            *exts.add(k) = CExtent {
                start: *ep.add(i),
                nblocks: 1,
            };

            k += 1;
        }
        if text > 0 {
            ptr::copy_nonoverlapping(part_extents(part), exts.add(k), text as usize);
        }

        *n_out = total as c_int;
        *out = exts;

        Ok(())
    }
}
