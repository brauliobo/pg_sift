//! C-ABI FFI exports for `.siftpart` ver 1/2 header/tail/root/idx-block parsers
//! and range cover (`src/col/f2/tier/obj.c`), part 2 of 2 (with `tier_obj.rs`).

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_f2_tier::obj::{
    ParsedV2IdxBlock, parse_base_tail, parse_header, parse_v2_idx_block, parse_v2_root,
    ranges_cover,
};
use sift_f2_tier::wire::{RemoteFooter, RemotePartHeader, RemoteRange};

use crate::f2_store::common::host_palloc_copy;
use crate::f2_store::common::host_palloc_slice;
use crate::f2_store::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::f2_store::tier::obj::{
    SiftRemoteIdxEntryC, SiftRemotePartHeaderC, SiftRemoteRangeC, SiftRemoteRootMetaC,
    SiftTierPartRefC,
};

unsafe fn publish_opt_converted<S, T: Copy + From<S>>(
    src: Vec<S>,
    dst: *mut *mut T,
    err: *mut SiftTierErrC,
) -> i32 {
    if src.is_empty() || dst.is_null() {
        return SIFT_TIER_OK;
    }
    let converted: Vec<T> = src.into_iter().map(T::from).collect();
    // SAFETY: allocates in `CurrentMemoryContext`.
    let out = unsafe { host_palloc_slice(&converted) };
    if out.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "out of memory") };
    }
    // SAFETY: `dst` is valid writable pointer.
    unsafe { *dst = out };
    SIFT_TIER_OK
}

/// # Safety
/// `buf` must hold at least 64 readable bytes; `hdr` must be writable; `err` may be null.
pub unsafe extern "C" fn sift_tier_obj_parse_header(
    buf: *const c_void,
    hdr: *mut SiftRemotePartHeaderC,
    err: *mut SiftTierErrC,
) -> i32 {
    if buf.is_null() || hdr.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null header buffer") };
    }
    // SAFETY: `buf` holds at least 64 readable bytes.
    let raw = unsafe { slice::from_raw_parts(buf.cast::<u8>(), RemotePartHeader::WIRE_SIZE) };
    // Always populate `hdr` with raw fields just like C `memcpy(hdr, buf, sizeof(*hdr))`.
    // SAFETY: `hdr` is valid writable storage.
    unsafe {
        ptr::copy_nonoverlapping(raw.as_ptr(), hdr.cast::<u8>(), RemotePartHeader::WIRE_SIZE);
    }
    match parse_header(raw) {
        Ok(parsed) => {
            // SAFETY: `hdr` is valid writable storage.
            unsafe { ptr::write(hdr, SiftRemotePartHeaderC::from(parsed)) };
            SIFT_TIER_OK
        }
        Err(e) => {
            // SAFETY: `err` is null or valid.
            unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) }
        }
    }
}

/// # Safety
/// `hdr` must be valid; `tail` must hold `hdr.total_len - hdr.footer_off` bytes; `ranges` writable.
pub unsafe extern "C" fn sift_tier_obj_parse_tail(
    hdr: *const SiftRemotePartHeaderC,
    tail: *const c_void,
    ranges: *mut *mut SiftRemoteRangeC,
    err: *mut SiftTierErrC,
) -> i32 {
    if hdr.is_null() || tail.is_null() || ranges.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null tail argument") };
    }
    // SAFETY: `hdr` is valid.
    let h = RemotePartHeader::from(unsafe { &*hdr });
    let tail_len = (h.nranges as usize) * RemoteRange::WIRE_SIZE + RemoteFooter::WIRE_SIZE;
    // SAFETY: `tail` is readable for `tail_len` bytes.
    let tail_bytes = unsafe { slice::from_raw_parts(tail.cast::<u8>(), tail_len) };
    // SAFETY: initializes `*ranges = NULL`.
    unsafe { *ranges = ptr::null_mut() };
    match parse_base_tail(&h, tail_bytes) {
        Ok(parsed) => {
            if parsed.is_empty() {
                return SIFT_TIER_OK;
            }
            let converted: Vec<SiftRemoteRangeC> =
                parsed.into_iter().map(SiftRemoteRangeC::from).collect();
            // SAFETY: allocates output ranges in `CurrentMemoryContext`.
            let out = unsafe { host_palloc_slice(&converted) };
            if out.is_null() {
                // SAFETY: `err` is null or valid.
                return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "out of memory") };
            }
            // SAFETY: `ranges` is valid writable pointer.
            unsafe { *ranges = out };
            SIFT_TIER_OK
        }
        Err(e) => {
            // SAFETY: `err` is null or valid.
            unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) }
        }
    }
}

/// # Safety
/// `buf` readable for `len` bytes; output pointers must be valid; `err` may be null.
pub unsafe extern "C" fn sift_tier_obj_parse_v2_root(
    buf: *const c_void,
    len: u32,
    ref_p: *const SiftTierPartRefC,
    hdr: *mut SiftRemotePartHeaderC,
    image: *mut *mut u8,
    rmeta: *mut SiftRemoteRootMetaC,
    inline_ranges: *mut *mut SiftRemoteRangeC,
    root_entries: *mut *mut SiftRemoteIdxEntryC,
    err: *mut SiftTierErrC,
) -> i32 {
    // SAFETY: zero output pointers when non-null.
    unsafe {
        if !image.is_null() {
            *image = ptr::null_mut();
        }
        if !inline_ranges.is_null() {
            *inline_ranges = ptr::null_mut();
        }
        if !root_entries.is_null() {
            *root_entries = ptr::null_mut();
        }
    }
    if buf.is_null() || ref_p.is_null() || hdr.is_null() || image.is_null() || rmeta.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null v2 root argument") };
    }
    // SAFETY: `buf` is readable for `len` bytes; `ref_p` is valid.
    let (raw, wire_ref) = unsafe {
        (
            slice::from_raw_parts(buf.cast::<u8>(), len as usize),
            (*ref_p).to_wire(),
        )
    };
    let parsed = match parse_v2_root(raw, &wire_ref) {
        Ok(r) => r,
        Err(e) => {
            // SAFETY: `err` is null or valid.
            return unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) };
        }
    };
    // SAFETY: `hdr` and `rmeta` are valid writable storage.
    unsafe {
        ptr::write(hdr, SiftRemotePartHeaderC::from(parsed.header));
        ptr::write(rmeta, SiftRemoteRootMetaC::from(parsed.root_meta));
    }
    // SAFETY: publishes inline ranges and root entries into caller outputs.
    unsafe {
        let st = publish_opt_converted(parsed.inline_ranges, inline_ranges, err);
        if st != SIFT_TIER_OK {
            return st;
        }
        let st = publish_opt_converted(parsed.root_entries, root_entries, err);
        if st != SIFT_TIER_OK {
            return st;
        }
    }
    // SAFETY: allocates `image` copy in `CurrentMemoryContext`.
    let img_ptr = unsafe { host_palloc_copy(&parsed.image) };
    if img_ptr.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "out of memory") };
    }
    // SAFETY: `image` is valid writable pointer.
    unsafe { *image = img_ptr };
    SIFT_TIER_OK
}

unsafe fn publish_idx_items<S, T: Copy + From<S>>(
    src: Vec<S>,
    nentries: *mut u32,
    items_out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> i32 {
    let count = src.len() as u32;
    let mut out: *mut T = ptr::null_mut();
    // SAFETY: allocates converted items in `CurrentMemoryContext`.
    let st = unsafe { publish_opt_converted(src, &mut out, err) };
    if st == SIFT_TIER_OK {
        // SAFETY: `nentries` and `items_out` are valid writable pointers.
        unsafe {
            *nentries = count;
            *items_out = out.cast();
        }
    }
    st
}

/// # Safety
/// `buf` readable for `len` bytes; `nentries` and `items_out` must be valid; `err` may be null.
pub unsafe extern "C" fn sift_tier_obj_parse_v2_idx_block(
    buf: *const c_void,
    len: u32,
    expected_level: u16,
    expected_crc: u32,
    stream_len: u64,
    nentries: *mut u32,
    items_out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> i32 {
    // SAFETY: initialize output pointers when non-null.
    unsafe {
        if !nentries.is_null() {
            *nentries = 0;
        }
        if !items_out.is_null() {
            *items_out = ptr::null_mut();
        }
    }
    if buf.is_null() || nentries.is_null() || items_out.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null v2 idx block argument") };
    }
    // SAFETY: `buf` is readable for `len` bytes.
    let raw = unsafe { slice::from_raw_parts(buf.cast::<u8>(), len as usize) };
    match parse_v2_idx_block(raw, expected_level, expected_crc, stream_len) {
        Ok(ParsedV2IdxBlock::Leaf(ranges)) => {
            // SAFETY: allocates converted leaf ranges in `CurrentMemoryContext`.
            unsafe { publish_idx_items::<_, SiftRemoteRangeC>(ranges, nentries, items_out, err) }
        }
        Ok(ParsedV2IdxBlock::Interior(entries)) => {
            // SAFETY: allocates converted interior entries in `CurrentMemoryContext`.
            unsafe {
                publish_idx_items::<_, SiftRemoteIdxEntryC>(entries, nentries, items_out, err)
            }
        }
        Err(e) => {
            // SAFETY: `err` is null or valid.
            unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) }
        }
    }
}

/// # Safety
/// `ranges` must hold `n` valid entries when `n > 0`; `first` must be valid writable storage.
pub unsafe extern "C" fn sift_tier_ranges_cover(
    ranges: *const SiftRemoteRangeC,
    n: u32,
    off: u64,
    len: u64,
    first: *mut u32,
) -> u32 {
    if first.is_null() {
        return 0;
    }
    if n == 0 || ranges.is_null() {
        // SAFETY: `first` is valid writable u32.
        unsafe { *first = 0 };
        return 0;
    }
    // SAFETY: `ranges` holds `n` readable entries.
    let raw = unsafe { slice::from_raw_parts(ranges, n as usize) };
    let wire: Vec<RemoteRange> = raw
        .iter()
        .map(|r| RemoteRange {
            col: r.col,
            granule: r.granule,
            off: r.off,
            len: r.len,
            crc32c: r.crc32c,
        })
        .collect();
    let (start, count) = ranges_cover(&wire, off, len);
    // SAFETY: `first` is valid writable u32.
    unsafe { *first = start as u32 };
    count as u32
}
