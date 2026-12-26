//! Rust cutover of `src/core/reader.c` (stream reader, extent lookup, MRU pin ring, sequential/cold read-ahead, multi-wave prefetch).

pub(crate) use crate::sys::crt::host::io_stream::{
    sift_r3_host_sr_copy_stream, sift_r3_host_sr_eff_io_concurrency, sift_r3_host_sr_init_env,
    sift_r3_host_sr_io_combine_limit, sift_r3_host_sr_lock_check_bytes, sift_r3_host_sr_multi_wave,
    sift_r3_host_sr_prefetch_limit, sift_r3_host_sr_read_buf, sift_r3_host_sr_read_range,
    sift_r3_host_sr_read_ranges, sift_r3_host_sr_release_buf, sift_r3_host_sr_shared_blks_read,
    sift_r3_host_sr_stream_begin, sift_r3_host_sr_stream_end, sift_r3_host_sr_stream_next,
    sift_r3_host_sr_test_ahead_cold, sift_r3_host_sr_unlock_buf,
};
use core::ffi::c_void;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::progress_ops::sift_progress_requests;
use super::verify::CExtent;
use super::{INVALID_BLOCK_NUMBER, MAX_BLOCK_NUMBER, set_err, sift_r3_host_check_interrupts};
use crate::abi::consts::FIRST_DATA_BLKNO;
use crate::r3_f1_ws_ffi::scan::check_status;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_SR_PINS;
pub const SIFT_PREFETCH_MAX_BLKS: usize = 512;
const SR_SLOW_US: u64 = 25;
const SR_SLOW_READS: i32 = 2;

pub type CSrAheadFn = Option<unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> bool>;

#[repr(C)]
#[derive(Debug)]
pub struct CStreamReader {
    pub index: *mut c_void,
    pub mcxt: *mut c_void,
    pub extents: *const CExtent,
    pub nextents: i32,
    pub gen_id: u64,
    pub buf: i32,
    pub blkno: u32,
    pub locked: bool,
    pub pin: [i32; SIFT_SR_PINS],
    pub pin_blk: [u32; SIFT_SR_PINS],
    pub cur: i32,
    pub npages: u32,
    pub pagestart: *mut u32,
    pub stream: *mut c_void,
    pub ahead: CSrAheadFn,
    pub ahead_arg: *mut c_void,
    pub cold: bool,
    pub slow: i32,
    pub pf_cur: i32,
    pub pf_limit: u32,
    pub pf_page: u32,
    pub pf_end: u32,
    pub pf_buf: i32,
    pub pf_buf_page: u32,
    pub ra: u32,
    pub miss_page: i64,
    pub bas: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CStreamReader>() == 216);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CSrRange {
    pub off: u64,
    pub len: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CMultiRange {
    pub sr: *const CStreamReader,
    pub off: u64,
    pub len: u64,
}

#[inline]
pub fn page_block(sr: &CStreamReader, lpage: u32, hint: &mut i32) -> u32 {
    let mut lo = *hint;
    // SAFETY: `pagestart` has `nextents + 1` elements and `extents` has `nextents` elements.
    unsafe {
        if lpage < *sr.pagestart.add(lo as usize) || lpage >= *sr.pagestart.add((lo + 1) as usize) {
            let mut hi = sr.nextents - 1;
            lo = 0;
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                if *sr.pagestart.add(mid as usize) <= lpage {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            *hint = lo;
        }
        let ext = *sr.extents.add(lo as usize);
        ext.start + (lpage - *sr.pagestart.add(lo as usize))
    }
}

/// Replaces `sift_extents_block` lookup inside C read-stream callbacks.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_page_block(
    sr: *const CStreamReader,
    lpage: u32,
    hint: *mut i32,
) -> u32 {
    // SAFETY: `sr` and `hint` are valid.
    unsafe { page_block(&*sr, lpage, &mut *hint) }
}

/// Fallible Rust core of `sift_sr_init`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_init(
    sr_ptr: *mut CStreamReader,
    index: *mut c_void,
    extents: *const CExtent,
    nextents: i32,
    gen_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut mcxt: *mut c_void = core::ptr::null_mut();
    let mut bas: *mut c_void = core::ptr::null_mut();
    let mut pagestart: *mut u32 = core::ptr::null_mut();
    // SAFETY: allocates `pagestart` array and reads `CurrentMemoryContext` / `sift_maint_ring`.
    st_try!(unsafe {
        sift_r3_host_sr_init_env(nextents, &mut mcxt, &mut bas, &mut pagestart, err)
    });
    // SAFETY: zero-initializes `sr_ptr` and populates fields.
    unsafe {
        core::ptr::write_bytes(sr_ptr, 0, 1);
        let sr = &mut *sr_ptr;
        sr.index = index;
        sr.mcxt = mcxt;
        sr.extents = extents;
        sr.nextents = nextents;
        sr.gen_id = gen_id;
        sr.buf = 0; // InvalidBuffer
        sr.bas = bas;
        sr.blkno = INVALID_BLOCK_NUMBER;
        sr.miss_page = -9;
        sr.pagestart = pagestart;
    }
    let mut total = 0u64;
    for i in 0..(nextents.max(0) as usize) {
        // SAFETY: `extents[i]` is valid.
        let e = unsafe { *extents.add(i) };
        if e.nblocks == 0
            || e.start < FIRST_DATA_BLKNO
            || u64::from(e.start) + u64::from(e.nblocks) > u64::from(MAX_BLOCK_NUMBER)
        {
            let msg = format!(
                "Segment {gen_id} has an invalid extent {}+{}.",
                e.start, e.nblocks
            );
            // SAFETY: sets corrupt index error.
            return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
        }
        // SAFETY: `pagestart` has `nextents + 1` elements.
        unsafe { *pagestart.add(i) = total as u32 };
        total += u64::from(e.nblocks);
    }
    // SAFETY: writes sentinel `pagestart[nextents]`.
    unsafe { *pagestart.add(nextents.max(0) as usize) = total as u32 };
    if total > u64::from(u32::MAX) {
        let msg = format!("Segment {gen_id} spans {total} pages.");
        // SAFETY: sets corrupt index error.
        return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
    }
    // SAFETY: writes `npages`.
    unsafe { (*sr_ptr).npages = total as u32 };
    SiftStatus::Ok
}

fn sr_unlock(sr: &mut CStreamReader) {
    if sr.locked {
        // SAFETY: releases share lock on `sr.buf`.
        unsafe { sift_r3_host_sr_unlock_buf(sr.buf) };
    }
    sr.locked = false;
}

fn sr_unpin(sr: &mut CStreamReader) {
    sr_unlock(sr);
    sr.buf = 0;
    for i in 0..SIFT_SR_PINS {
        let b = sr.pin[i];
        if b == 0 {
            break;
        }
        sr.pin[i] = 0;
        // SAFETY: releases pinned buffer.
        unsafe { sift_r3_host_sr_release_buf(b) };
    }
    sr.pin = [0; SIFT_SR_PINS];
}

fn sr_fetch(
    sr: &mut CStreamReader,
    lpage: u32,
    blk: u32,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    if sr.stream.is_null() && sr.cold && sr.ahead.is_some() {
        // SAFETY: begins read stream inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_r3_host_sr_stream_begin(sr, 0, 0, false, err) })?;
    }
    while !sr.stream.is_null() && lpage < sr.pf_limit {
        if sr.pf_buf == 0 {
            let mut next_buf = 0i32;
            let mut next_page = 0u32;
            // SAFETY: pulls next buffer from read stream.
            check_status(unsafe {
                sift_r3_host_sr_stream_next(sr, &mut next_buf, &mut next_page, err)
            })?;
            if next_buf == 0 {
                sr.ahead = None;
                // SAFETY: closes exhausted stream.
                unsafe { sift_r3_host_sr_stream_end(sr) };
                break;
            }
            sr.pf_buf = next_buf;
            sr.pf_buf_page = next_page;
        }
        if sr.pf_buf_page > lpage {
            break;
        }
        // SAFETY: releases prefetched buffer now in shared buffers.
        unsafe { sift_r3_host_sr_release_buf(sr.pf_buf) };
        sr.pf_buf = 0;
        if sr.pf_buf_page == lpage {
            break;
        }
    }

    let timed = sr.ahead.is_some() && !sr.cold;
    // SAFETY: reads `pgBufferUsage.shared_blks_read` and `io_combine_limit`.
    let (reads, combine_lim) = unsafe {
        (
            sift_r3_host_sr_shared_blks_read(),
            sift_r3_host_sr_io_combine_limit(),
        )
    };
    let seq = i64::from(lpage) > sr.miss_page
        && i64::from(lpage) - sr.miss_page <= 2
        && sr.stream.is_null();
    let end = if seq {
        let step = (sr.ra * 2).min(combine_lim).max(4);
        lpage.saturating_add(step).min(sr.npages)
    } else {
        lpage.min(sr.npages)
    };
    if seq {
        // SAFETY: reads `[lpage, end)` ahead inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_r3_host_sr_read_range(sr, lpage, end, err) })?;
    }
    let mut buf = 0i32;
    let mut us = 0u64;
    // SAFETY: reads `blk` via `ReadBufferExtended` inside `SIFT_HOST_TRY`.
    check_status(unsafe {
        sift_r3_host_sr_read_buf(sr.index, blk, timed, &mut buf, &mut us, err)
    })?;
    // SAFETY: reads updated `shared_blks_read`.
    let reads_after = unsafe { sift_r3_host_sr_shared_blks_read() };
    if reads_after != reads {
        sr.miss_page = if seq {
            i64::from(end) - 1
        } else {
            i64::from(lpage)
        };
        sr.ra = if seq { end - lpage } else { 0 };
        if timed && us >= SR_SLOW_US {
            sr.slow += 1;
            if sr.slow >= SR_SLOW_READS {
                sr.cold = true;
                if sr.stream.is_null() {
                    // SAFETY: starts read stream now that cold storage was observed.
                    check_status(unsafe { sift_r3_host_sr_stream_begin(sr, 0, 0, false, err) })?;
                }
            }
        }
    }
    Ok(buf)
}

fn sr_pinned(
    sr: &mut CStreamReader,
    lpage: u32,
    blk: u32,
    err: *mut SiftErrBuf,
) -> Result<i32, SiftStatus> {
    let mut i = 0usize;
    while i < SIFT_SR_PINS && sr.pin[i] != 0 && sr.pin_blk[i] != blk {
        i += 1;
    }
    let buf = if i < SIFT_SR_PINS && sr.pin[i] != 0 {
        sr.pin[i]
    } else {
        let b = sr_fetch(sr, lpage, blk, err)?;
        if i == SIFT_SR_PINS {
            i -= 1;
            // SAFETY: evicts least recently used pin.
            unsafe { sift_r3_host_sr_release_buf(sr.pin[i]) };
        }
        b
    };
    if i > 0 {
        sr.pin.copy_within(0..i, 1);
        sr.pin_blk.copy_within(0..i, 1);
    }
    sr.pin[0] = buf;
    sr.pin_blk[0] = blk;
    Ok(buf)
}

fn sr_bytes(
    sr: &mut CStreamReader,
    lpage: u32,
    in_off: usize,
    len: usize,
    err: *mut SiftErrBuf,
) -> Result<*const u8, SiftStatus> {
    let mut cur = sr.cur;
    let blk = page_block(sr, lpage, &mut cur);
    sr.cur = cur;
    if sr.buf == 0 || sr.blkno != blk {
        sr_unlock(sr);
        sr.buf = sr_pinned(sr, lpage, blk, err)?;
        sr.blkno = blk;
    }
    let mut ptr: *const u8 = core::ptr::null();
    // SAFETY: share-locks buffer (if needed), validates page header/bounds, returns data ptr.
    check_status(unsafe { sift_r3_host_sr_lock_check_bytes(sr, in_off, len, &mut ptr, err) })?;
    Ok(ptr)
}

/// Replaces `sift_sr_point` from `src/core/reader.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_point(sr: *mut CStreamReader) {
    // SAFETY: `sr` is valid.
    unsafe { (*sr).miss_page = -9 };
}

/// Fallible Rust core of `sift_sr_get`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_get(
    sr_ptr: *mut CStreamReader,
    off: u64,
    mut len: usize,
    scratch: *mut c_void,
    out_ptr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = scratch };
        return SiftStatus::Ok;
    }
    sift_progress_requests(1);
    // SAFETY: `sr_ptr` is valid.
    let sr = unsafe { &mut *sr_ptr };
    let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
    if off > size || (len as u64) > size - off {
        let msg = format!(
            "Read of {len} bytes at offset {off} is past the end of segment {}.",
            sr.gen_id
        );
        // SAFETY: sets corrupt index error.
        return unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) };
    }
    let mut lpage = (off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
    let in_off = (off % (SIFT_PAGE_PAYLOAD as u64)) as usize;
    let last = ((off + len as u64 - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32 + 1;
    if in_off + len <= SIFT_PAGE_PAYLOAD {
        match sr_bytes(sr, lpage, in_off, len, err) {
            Ok(p) => {
                // SAFETY: `out_ptr` is writable.
                unsafe { *out_ptr = p.cast::<c_void>() };
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }

    // SAFETY: reads `shared_blks_read`.
    let reads = unsafe { sift_r3_host_sr_shared_blks_read() };
    let first_n = SIFT_PAGE_PAYLOAD - in_off;
    let p0 = match sr_bytes(sr, lpage, in_off, first_n, err) {
        Ok(p) => p,
        Err(st) => return st,
    };
    lpage += 1;
    let mut dst = scratch.cast::<u8>();
    // SAFETY: `scratch` has capacity `>= len`.
    unsafe {
        core::ptr::copy_nonoverlapping(p0, dst, first_n);
        dst = dst.add(first_n);
    }
    sr_unlock(sr);
    len -= first_n;

    // SAFETY: reads updated `shared_blks_read`.
    let reads_after = unsafe { sift_r3_host_sr_shared_blks_read() };
    if sr.stream.is_null() && (reads != reads_after || last - lpage >= 3) {
        // SAFETY: streams remaining pages directly into `dst`.
        st_try!(unsafe { sift_r3_host_sr_copy_stream(sr, lpage, last, 0, dst, len, err) });
        sr.miss_page = i64::from(last) - 1;
        sr.ra = 0;
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = scratch };
        return SiftStatus::Ok;
    }

    while len > 0 {
        let n = len.min(SIFT_PAGE_PAYLOAD);
        let p = match sr_bytes(sr, lpage, 0, n, err) {
            Ok(p) => p,
            Err(st) => return st,
        };
        lpage += 1;
        // SAFETY: copies `n` bytes into `dst`.
        unsafe {
            core::ptr::copy_nonoverlapping(p, dst, n);
            dst = dst.add(n);
        }
        sr_unlock(sr);
        // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_check_interrupts(err) });
        len -= n;
    }
    // SAFETY: `out_ptr` is writable.
    unsafe { *out_ptr = scratch };
    SiftStatus::Ok
}

unsafe extern "C" fn sr_no_more(_arg: *mut c_void, _off: *mut u64, _len: *mut u64) -> bool {
    false
}

/// Replaces `sift_sr_ahead` from `src/core/reader.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_ahead(
    sr_ptr: *mut CStreamReader,
    next: CSrAheadFn,
    arg: *mut c_void,
    upto: u64,
) {
    // SAFETY: `sr_ptr` is valid.
    let sr = unsafe { &mut *sr_ptr };
    // SAFETY: reads `sift_test_ahead_cold`.
    if unsafe { sift_r3_host_sr_test_ahead_cold() } {
        sr.cold = true;
    }
    let same_fn = match (next, sr.ahead) {
        (Some(a), Some(b)) => core::ptr::fn_addr_eq(a, b),
        _ => false,
    };
    if same_fn && arg == sr.ahead_arg {
        return;
    }
    // SAFETY: ends any existing read stream.
    unsafe { sift_r3_host_sr_stream_end(sr) };
    // SAFETY: reads `effective_io_concurrency`.
    sr.ahead = if unsafe { sift_r3_host_sr_eff_io_concurrency() } > 0 {
        next
    } else {
        None
    };
    sr.ahead_arg = arg;
    sr.pf_limit = (((upto / (SIFT_PAGE_PAYLOAD as u64)) as u32) + 1).min(sr.npages);
}

/// Fallible Rust core of `sift_sr_prefetch`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_prefetch(
    sr_ptr: *mut CStreamReader,
    off: u64,
    mut len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sr_ptr` is valid.
    unsafe { sift_sr_ahead(sr_ptr, None, core::ptr::null_mut(), 0) };
    // SAFETY: `sr_ptr` is valid.
    let sr = unsafe { &mut *sr_ptr };
    let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
    if len == 0 || off >= size {
        return SiftStatus::Ok;
    }
    len = len.min(size - off);
    let p_first = (off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
    let p_last = ((off + len - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32;
    if p_last == p_first {
        return SiftStatus::Ok;
    }
    sr.ahead = Some(sr_no_more);
    sr.pf_limit = sr.npages;
    // SAFETY: starts full read stream over `[p_first, p_last + 1)`.
    unsafe { sift_r3_host_sr_stream_begin(sr, p_first, p_last + 1, true, err) }
}

/// Replaces `sift_sr_unlock` from `src/core/reader.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_unlock(sr: *mut CStreamReader) {
    // SAFETY: `sr` is valid.
    sr_unlock(unsafe { &mut *sr });
}

/// Replaces `sift_sr_release` from `src/core/reader.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_release(sr_ptr: *mut CStreamReader) {
    // SAFETY: `sr_ptr` is valid.
    let sr = unsafe { &mut *sr_ptr };
    sr_unpin(sr);
    // SAFETY: stops read-ahead stream.
    unsafe { sift_sr_ahead(sr_ptr, None, core::ptr::null_mut(), 0) };
    sr.cold = false;
    sr.slow = 0;
}

/// Replaces `sift_sr_set_strategy` from `src/core/reader.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sr_set_strategy(sr: *mut CStreamReader, bas: *mut c_void) {
    // SAFETY: `sr` is valid.
    unsafe { (*sr).bas = bas };
}

/// Fallible Rust core of `sift_sr_read_ranges`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_read_ranges(
    sr: *const CStreamReader,
    r: *const CSrRange,
    n: i32,
    out_reads: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if n <= 0 {
        // SAFETY: `out_reads` is writable.
        unsafe { *out_reads = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: streams ranges inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_sr_read_ranges(sr, r, n, out_reads, err) }
}

/// Fallible Rust core of `sift_sr_prefetch_multi`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_sr_prefetch_multi(
    ranges: *const CMultiRange,
    n: i32,
    out_reads: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `shared_blks_read` and `sift_limit(prefetch_blocks, 512)`.
    let (reads0, max_blks) = unsafe {
        let cap = crate::c_host::sift_host_limit_get(
            c"prefetch_blocks".as_ptr(),
            SIFT_PREFETCH_MAX_BLKS as i64,
        )
        .clamp(1, SIFT_PREFETCH_MAX_BLKS as i64) as usize;
        (
            sift_r3_host_sr_shared_blks_read(),
            sift_r3_host_sr_prefetch_limit().clamp(1, cap),
        )
    };
    let mut blks: Vec<u32> = Vec::with_capacity(max_blks);
    let count = n.max(0) as usize;
    for i in 0..count {
        // SAFETY: `ranges[i]` and `ranges[i].sr` are valid.
        let mr = unsafe { *ranges.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sr = unsafe { &*mr.sr };
        let size = u64::from(sr.npages) * (SIFT_PAGE_PAYLOAD as u64);
        if mr.len == 0 || mr.off >= size {
            continue;
        }
        let len = mr.len.min(size - mr.off);
        let mut cur = sr.cur;
        let p0 = (mr.off / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        let p1 = ((mr.off + len - 1) / (SIFT_PAGE_PAYLOAD as u64)) as u32;
        for p in p0..=p1 {
            blks.push(page_block(sr, p, &mut cur));
            if blks.len() >= max_blks {
                blks.sort_unstable();
                blks.dedup();
                // SAFETY: issues wave prefetch inside `SIFT_HOST_TRY`.
                st_try!(unsafe {
                    sift_r3_host_sr_multi_wave(mr.sr, blks.as_ptr(), blks.len() as i32, err)
                });
                blks.clear();
            }
        }
    }
    if !blks.is_empty() && count > 0 {
        blks.sort_unstable();
        blks.dedup();
        // SAFETY: `ranges[0].sr` is valid.
        let sr0 = unsafe { (*ranges).sr };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        st_try!(unsafe { sift_r3_host_sr_multi_wave(sr0, blks.as_ptr(), blks.len() as i32, err) });
    }
    // SAFETY: reads final `shared_blks_read`.
    let reads1 = unsafe { sift_r3_host_sr_shared_blks_read() };
    // SAFETY: `out_reads` is writable.
    unsafe { *out_reads = reads1.wrapping_sub(reads0) };
    SiftStatus::Ok
}
