//! Thin C-ABI FFI shims for chunk, group-kernel, keylist-decode, and offmask
//! entrypoints (`src/bm25/bitmap/bitmap.c`), delegating codec logic to
//! `#![forbid(unsafe_code)]` `sift_bm25::bitmap`.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_OFFMASK_WORDS;

use sift_bm25::bitmap::{
    ContainerType, chunk_check_cstr, chunk_count, chunk_decode_array_into, chunk_encode_with_scan,
    chunk_offsets, chunk_pagemask, chunk_width, decode_keylist_cstr, pages_count,
};

use crate::bm25_simd::{SIFT_VOP_AND, SIFT_VOP_OR, SiftGrp};

use super::{
    SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, SIFT_GRP_BYTES, SIFT_MAX_W, active_kernels, ld32,
};

const SIFT_VOP_ANDNOT: c_int = 2;

#[inline]
pub(crate) const fn ctype_from_c(ctype: c_int) -> ContainerType {
    match ctype {
        SIFT_CT_AUTO => ContainerType::Auto,
        SIFT_CT_ARRAY => ContainerType::Array,
        SIFT_CT_PACKED => ContainerType::Packed,
        _ => ContainerType::Bitmap,
    }
}

/// Dispatches `sift_popcount` through the active SIMD kernel table `sift_k`.
///
/// # Safety
/// `p` must point to `n` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_popcount(p: *const u8, n: usize) -> u64 {
    // SAFETY: caller guarantees `p[..n]` is readable.
    unsafe { (active_kernels().popcount)(p, n) }
}

/// Dispatches `sift_grp_count` through `sift_k`.
///
/// # Safety
/// `g` must point to a valid `SiftGrp`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count(g: *const SiftGrp) -> u64 {
    // SAFETY: `g` is valid.
    let gr = unsafe { &*g };
    if gr.n != 0 {
        u64::from(gr.n)
    } else {
        // SAFETY: `g` is valid.
        unsafe { (active_kernels().count_mask)(g, ptr::null()) }
    }
}

/// Dispatches `sift_grp_count_mask` through `sift_k`.
///
/// # Safety
/// `g` and `mask` (4 `u64` words) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count_mask(g: *const SiftGrp, mask: *const u64) -> u64 {
    // SAFETY: caller guarantees `g` and `mask` are valid.
    unsafe { (active_kernels().count_mask)(g, mask) }
}

/// Dispatches `sift_grp_tids` through `sift_k`.
///
/// # Safety
/// `g`, optional `mask`, and `out` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_tids(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32 {
    // SAFETY: caller guarantees valid inputs and output buffer.
    unsafe { (active_kernels().tids)(g, mask, out) }
}

/// Dispatches `sift_grp_and_count` through `sift_k`.
///
/// # Safety
/// `a` and `b` must be valid `SiftGrp` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_and_count(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: caller guarantees valid groups.
    unsafe { (active_kernels().and_count)(a, b) }
}

/// Dispatches `sift_grp_ranks` through `sift_k`.
///
/// # Safety
/// `src`, `sub`, and `rank` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_ranks(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe { (active_kernels().ranks)(src, sub, rank) }
}

/// Dispatches `sift_offmask_and` through `sift_k`.
///
/// # Safety
/// `o`, `a`, `b` must cover `np * 8` `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_and(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    // SAFETY: caller guarantees valid slices of `np * 8` words.
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_AND) };
}

/// Dispatches `sift_offmask_or` through `sift_k`.
///
/// # Safety
/// `o`, `a`, `b` must cover `np * 8` `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_or(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    // SAFETY: caller guarantees valid slices of `np * 8` words.
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_OR) };
}

/// Dispatches `sift_offmask_andnot` through `sift_k`.
///
/// # Safety
/// `o`, `a`, `b` must cover `np * 8` `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_andnot(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    // SAFETY: caller guarantees valid slices of `np * 8` words.
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VOP_ANDNOT) };
}

/// Dispatches `sift_offmask_popcount` through `sift_k`.
///
/// # Safety
/// `a` must cover `np * 8` `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_popcount(a: *const u64, np: usize) -> u64 {
    // SAFETY: caller guarantees `a` covers `np * 64` bytes.
    unsafe { (active_kernels().popcount)(a.cast::<u8>(), np * SIFT_OFFMASK_WORDS * 8) }
}

/// Maximum byte size of a chunk with `npages` pages.
#[unsafe(no_mangle)]
pub extern "C" fn sift_chunk_bound(npages: u32) -> usize {
    4 + 32 + (npages as usize) * (SIFT_MAX_W as usize)
}

/// Returns the posting count of `chunk`.
///
/// # Safety
/// `chunk` must have at least 4 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_count(chunk: *const u8) -> u32 {
    // SAFETY: caller guarantees 4 readable bytes.
    chunk_count(unsafe { slice::from_raw_parts(chunk, 4) })
}

/// Returns the offset-bitmap width of `chunk`.
///
/// # Safety
/// `chunk` must have at least 4 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_width(chunk: *const u8) -> u32 {
    // SAFETY: caller guarantees 4 readable bytes.
    chunk_width(unsafe { slice::from_raw_parts(chunk, 4) }) as u32
}

/// Validates a chunk header and body, returning NULL if valid or a static C error string.
///
/// # Safety
/// `chunk` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_check(chunk: *const u8, len: u32) -> *const c_char {
    // SAFETY: caller guarantees `chunk[..len]` is readable when non-null.
    let data = unsafe { crate::guard::opt_slice(chunk, len as usize) };
    chunk_check_cstr(data).map_or(ptr::null(), |m| m.as_ptr())
}

/// Encodes canonical page/offset masks into a chunk (or measures size when `out` is null).
///
/// # Safety
/// `pm` must have 4 `u64` words; `om` must have `popcount(pm) * 8` `u64` words; `out` null or sized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_encode(
    pm: *const u64,
    om: *const u64,
    ctype: c_int,
    out: *mut u8,
) -> usize {
    // SAFETY: `pm` points to 4 `u64` words.
    let pm_arr: [u64; 4] = unsafe { [*pm, *pm.add(1), *pm.add(2), *pm.add(3)] };
    let np = pages_count(&pm_arr);
    let mut count = 0u32;
    let mut maxbit = 0u32;
    // SAFETY: `om` covers `np * 8` words.
    unsafe {
        (active_kernels().om_scan)(om, np * SIFT_OFFMASK_WORDS as u32, &mut count, &mut maxbit);
    }
    // SAFETY: `om` covers `np * 8` readable `u64` words.
    let om_slice = unsafe { crate::guard::opt_slice(om, (np as usize) * SIFT_OFFMASK_WORDS) };
    let ct = ctype_from_c(ctype);
    let size = chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, None);
    if out.is_null() {
        return size;
    }
    // SAFETY: caller guarantees `out` has `size` writable bytes.
    let dst = unsafe { slice::from_raw_parts_mut(out, size) };
    chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, Some(dst))
}

#[inline]
pub(crate) unsafe fn read_array_entry(p: *const u8, w: u32, k: u32) -> (u32, u32) {
    // SAFETY: caller guarantees `p` holds at least `(k + 1) * (2 or 4)` readable bytes.
    let e = unsafe {
        if w <= 32 {
            u32::from(*p.add(2 * k as usize)) | (u32::from(*p.add(2 * k as usize + 1)) << 8)
        } else {
            ld32(p.add(4 * k as usize))
        }
    };
    if w <= 32 {
        (e >> 8, e & 0xff)
    } else {
        (e >> 16, e & 0xffff)
    }
}

/// Computes the exact byte length of a previously checked standalone chunk from its header.
///
/// # Safety
/// `chunk` must point to a valid checked chunk.
#[inline]
unsafe fn checked_chunk_bytes(chunk: *const u8) -> usize {
    // SAFETY: checked chunk has at least 4 bytes.
    let h = unsafe { ld32(chunk) };
    let n = (h >> 8) as usize;
    let w = (h & 0x7f) as usize;
    if (h & 0x80) == 0 {
        // SAFETY: bitmap chunk has 32-byte page mask at bytes 4..36.
        let pm = chunk_pagemask(unsafe { slice::from_raw_parts(chunk, 36) });
        36 + (pages_count(&pm) as usize) * w
    } else {
        let es = if w <= 32 { 2usize } else { 4usize };
        4 + n * es
    }
}

/// Decodes a chunk into a `SiftGrp` view (zero-copy for bitmap chunks, decoded into `buf` for array chunks).
///
/// # Safety
/// `chunk` must be a valid checked chunk; `g` and `buf` must be writable.
pub unsafe fn sift_rs_chunk_grp(
    chunk: *const u8,
    gid: u32,
    g: *mut SiftGrp,
    buf: *mut u8,
    err_out: *mut *const c_char,
) {
    // SAFETY: `err_out` is writable.
    unsafe { *err_out = ptr::null() };
    // SAFETY: `chunk` has at least 4 bytes.
    let h = unsafe { ld32(chunk) };
    let w = h & 0x7f;
    let n = h >> 8;
    if (h & 0x80) == 0 {
        // SAFETY: bitmap chunk has 32-byte page mask followed by offsets at `chunk + 36`.
        let pages = chunk_pagemask(unsafe { slice::from_raw_parts(chunk, 36) });
        // SAFETY: `g` is writable and `chunk + 36` points to the offset rows.
        unsafe {
            *g = SiftGrp {
                gid,
                w,
                base: 0,
                n,
                pages,
                off: chunk.add(36),
            };
        }
        return;
    }
    let es = if w <= 32 { 2usize } else { 4usize };
    // SAFETY: checked array chunk has `4 + n * es` bytes; `buf` has `SIFT_GRP_BYTES`.
    let (entries, dst_buf) = unsafe {
        (
            slice::from_raw_parts(chunk.add(4), (n as usize) * es),
            slice::from_raw_parts_mut(buf, SIFT_GRP_BYTES),
        )
    };
    let mut pages = [0u64; 4];
    if let Err(msg) = chunk_decode_array_into(entries, n, w as usize, &mut pages, dst_buf) {
        // SAFETY: `err_out` is writable.
        unsafe { *err_out = msg.as_ptr() };
        return;
    }
    // SAFETY: `g` is writable.
    unsafe {
        *g = SiftGrp {
            gid,
            w,
            base: 0,
            n,
            pages,
            off: buf,
        };
    }
}

/// Extracts the 256-bit page mask of `chunk` into `pm[0..4]`.
///
/// # Safety
/// `chunk` must be a valid checked chunk; `pm` must have 4 writable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_pagemask(chunk: *const u8, pm: *mut u64) {
    // SAFETY: checked chunk has `checked_chunk_bytes` readable bytes.
    let data = unsafe { slice::from_raw_parts(chunk, checked_chunk_bytes(chunk)) };
    let out = chunk_pagemask(data);
    // SAFETY: `pm` has 4 writable `u64` words.
    unsafe { slice::from_raw_parts_mut(pm, 4) }.copy_from_slice(&out);
}

/// Extracts canonical 512-bit offset masks for pages selected by `sel[0..4]`.
///
/// # Safety
/// `chunk` must be checked; `sel` must have 4 `u64` words; `om` must have space for selected pages.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_offsets(
    chunk: *const u8,
    sel: *const u64,
    om: *mut u64,
) -> u32 {
    // SAFETY: checked chunk is readable; `sel` has 4 `u64` words.
    let (data, sel_arr) = unsafe {
        (
            slice::from_raw_parts(chunk, checked_chunk_bytes(chunk)),
            [*sel, *sel.add(1), *sel.add(2), *sel.add(3)],
        )
    };
    let pm = chunk_pagemask(data);
    let max_np: usize = (0..4)
        .map(|j| (pm[j] & sel_arr[j]).count_ones() as usize)
        .sum();
    if max_np == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `om` holds at least `max_np * 8` writable `u64` words.
    let om_slice = unsafe { slice::from_raw_parts_mut(om, max_np * SIFT_OFFMASK_WORDS) };
    chunk_offsets(data, &sel_arr, om_slice) as u32
}

/// Decodes a LIST blob into `out[..n]`, writing a static C error string to `*err_out` on corruption.
///
/// # Safety
/// `blob[..len]` must be readable, `out` must have space for the blob's tids, `err_out` writable.
pub unsafe extern "C" fn sift_rs_keylist_decode(
    blob: *const u8,
    len: usize,
    out: *mut u64,
    err_out: *mut *const c_char,
) -> u32 {
    // SAFETY: `err_out` is writable.
    unsafe { *err_out = ptr::null() };
    // SAFETY: `blob[..len]` is readable when non-null.
    let data = unsafe { crate::guard::opt_slice(blob, len) };
    let tids = match decode_keylist_cstr(data) {
        Ok(v) => v,
        Err(msg) => {
            // SAFETY: `err_out` is writable.
            unsafe { *err_out = msg.as_ptr() };
            return 0;
        }
    };
    if !tids.is_empty() && !out.is_null() {
        // SAFETY: caller guarantees `out` has capacity for `tids.len()` tids.
        unsafe { slice::from_raw_parts_mut(out, tids.len()) }.copy_from_slice(&tids);
    }
    tids.len() as u32
}
