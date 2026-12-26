//! Live C-ABI exports for `src/agg/ht/dist.h`, replacing `src/agg/ht/dist.c`.
//!
//! Backed by `sift_ht::hash::{hash1, hash_bytes}` and PG MemoryContext huge allocations
//! via `sift_host_alloc_huge` / `sift_host_realloc_huge` (zero `siglongjmp` through Rust).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_group::keytab_ops::{
    dist_cells_insert_u64, dist_cells_next_u64, dist_cells_next_wide,
};
use sift_ht::hash::{hash_bytes, hash1};

use crate::agg::exec::abi::vec::write_err_buf;
use crate::c_host::sift_host_free;

use crate::agg::exec::abi::vec::{
    CSiftDistSet, align_up, host_alloc_huge, host_realloc_huge, sift_host_current_mcxt,
};

const DIST_MIN_CELLS: u32 = 16;
const DIST_MIN_ARENA: u64 = 128;
const DIST_CHUNK_BITS: u32 = 32;
const DIST_CHUNK_MAX: u64 = 512u64 << 20;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct DistEntryHdr {
    hash: u64,
    len: u32,
    pad: u32,
}

#[inline]
unsafe fn entry_hdr_at(s: &CSiftDistSet, cell: u64) -> *const DistEntryHdr {
    let at = cell - 1;
    let chunk_idx = (at >> DIST_CHUNK_BITS) as usize;
    let off = (at & ((1u64 << DIST_CHUNK_BITS) - 1)) as usize;
    // SAFETY: `chunk_idx < s.nchunk` and `off` points to an 8-byte aligned `DistEntryHdr`.
    let base = unsafe { *s.chunk.add(chunk_idx) };
    // SAFETY: `off` is within the allocated chunk bounds.
    unsafe { base.add(off) }.cast::<DistEntryHdr>()
}

#[inline]
unsafe fn entry_bytes_at<'a>(hdr: *const DistEntryHdr) -> &'a [u8] {
    // SAFETY: `hdr` points to a valid `DistEntryHdr` followed by `(*hdr).len` bytes.
    let len = unsafe { (*hdr).len } as usize;
    if len == 0 {
        return &[];
    }
    // SAFETY: payload bytes immediately follow `DistEntryHdr`.
    let p = unsafe { hdr.cast::<u8>().add(size_of::<DistEntryHdr>()) };
    // SAFETY: `p` is valid for `len` bytes.
    unsafe { slice::from_raw_parts(p, len) }
}

#[inline]
unsafe fn home_of(s: &CSiftDistSet, cell_value: u64, mask: u32) -> u32 {
    let h = if s.wide {
        // SAFETY: `cell_value` is an occupied wide entry cell.
        let hdr = unsafe { entry_hdr_at(s, cell_value) };
        // SAFETY: `hdr` is valid.
        unsafe { (*hdr).hash }
    } else {
        hash1(cell_value)
    };
    (h as u32) & mask
}

unsafe fn dist_resize(
    s: &mut CSiftDistSet,
    cap: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mask = cap - 1;
    let bytes = (cap as usize) * size_of::<u64>();
    // SAFETY: `s.cxt` is a valid PG `MemoryContext`.
    let new_cells = unsafe { host_alloc_huge(s.cxt, bytes, 8, true, err) }?.cast::<u64>();
    // SAFETY: `new_cells` has `cap` zeroed `u64`s.
    let dst = unsafe { slice::from_raw_parts_mut(new_cells, cap as usize) };
    // SAFETY: `s.cells` has `s.cap` readable `u64`s.
    let src = unsafe { slice::from_raw_parts(s.cells, s.cap as usize) };
    for &cv in src {
        if cv == 0 {
            continue;
        }
        // SAFETY: `cv` is a valid cell in `s`.
        let mut at = unsafe { home_of(s, cv, mask) };
        while dst[at as usize] != 0 {
            at = (at + 1) & mask;
        }
        dst[at as usize] = cv;
    }
    // SAFETY: frees old cell array in PG context.
    unsafe { sift_host_free(s.cells.cast()) };
    s.cells = new_cells;
    s.cap = cap;
    Ok(())
}

unsafe fn dist_grow(s: &mut CSiftDistSet, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    if s.cap > u32::MAX / 2 {
        write_err_buf(
            err,
            SiftStatus::ErrLimit,
            "a group of an aggregate has more distinct values than one set holds",
            None,
            Some("Run the statement with sift.enable_agg = off."),
        );
        return Err(SiftStatus::ErrLimit);
    }
    // SAFETY: `s` is valid and `s.cap << 1` does not overflow.
    unsafe { dist_resize(s, s.cap << 1, err) }
}

#[inline]
unsafe fn dist_reserve(s: &mut CSiftDistSet, err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    if (u64::from(s.used) + 1) * 4 > u64::from(s.cap) * 3 {
        // SAFETY: `s` is valid.
        unsafe { dist_grow(s, err) }?;
    }
    Ok(())
}

unsafe fn arena_room(
    s: &mut CSiftDistSet,
    size: u64,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if s.nchunk > 0 && s.arena_used + size <= s.arena_cap {
        return Ok(());
    }
    if s.nchunk > 0 && s.arena_used + size <= DIST_CHUNK_MAX {
        let mut cap = s.arena_cap.max(DIST_MIN_ARENA);
        while cap < s.arena_used + size {
            cap <<= 1;
        }
        cap = cap.min(DIST_CHUNK_MAX.max(s.arena_used + size));
        let last = (s.nchunk - 1) as usize;
        // SAFETY: `s.chunk[last]` is a valid huge allocation.
        let old_p = unsafe { *s.chunk.add(last) };
        // SAFETY: reallocates last chunk with `MCXT_ALLOC_HUGE`.
        let new_p = unsafe { host_realloc_huge(old_p.cast(), cap as usize, err) }?.cast::<u8>();
        // SAFETY: `last < s.nchunk`.
        unsafe { *s.chunk.add(last) = new_p };
        s.arena_bytes += cap - s.arena_cap;
        s.arena_cap = cap;
        return Ok(());
    }
    let cap = size.max(DIST_MIN_ARENA);
    if s.nchunk == s.chunk_cap {
        let new_cap = if s.chunk_cap != 0 { s.chunk_cap * 2 } else { 8 };
        let new_bytes = (new_cap as usize) * size_of::<*mut u8>();
        let new_arr = if s.chunk.is_null() {
            // SAFETY: allocates chunk pointer array in `s.cxt`.
            unsafe { host_alloc_huge(s.cxt, new_bytes, 8, false, err) }?
        } else {
            // SAFETY: reallocates chunk pointer array.
            unsafe { host_realloc_huge(s.chunk.cast(), new_bytes, err) }?
        }
        .cast::<*mut u8>();
        s.chunk = new_arr;
        s.chunk_cap = new_cap;
    }
    // SAFETY: allocates new arena chunk in `s.cxt`.
    let chunk_p = unsafe { host_alloc_huge(s.cxt, cap as usize, 8, false, err) }?.cast::<u8>();
    // SAFETY: `s.nchunk < s.chunk_cap`.
    unsafe { *s.chunk.add(s.nchunk as usize) = chunk_p };
    s.nchunk += 1;
    s.arena_used = 0;
    s.arena_cap = cap;
    s.arena_bytes += cap;
    Ok(())
}

unsafe fn arena_put(
    s: &mut CSiftDistSet,
    hash: u64,
    bytes: &[u8],
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let hdr_sz = size_of::<DistEntryHdr>();
    let size = align_up(hdr_sz + bytes.len(), 8) as u64;
    // SAFETY: ensures arena space for `size` bytes.
    unsafe { arena_room(s, size, err) }?;
    let chunk_idx = (s.nchunk - 1) as u64;
    let at = (chunk_idx << DIST_CHUNK_BITS) + s.arena_used;
    // SAFETY: `chunk_idx < s.nchunk` and `s.arena_used + size <= s.arena_cap`.
    let base = unsafe { (*s.chunk.add(chunk_idx as usize)).add(s.arena_used as usize) };
    let hdr = DistEntryHdr {
        hash,
        len: bytes.len() as u32,
        pad: 0,
    };
    // SAFETY: `base` is 8-byte aligned and has `size` writable bytes.
    unsafe {
        ptr::write(base.cast::<DistEntryHdr>(), hdr);
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), base.add(hdr_sz), bytes.len());
        }
        let pad_len = (size as usize) - hdr_sz - bytes.len();
        if pad_len > 0 {
            ptr::write_bytes(base.add(hdr_sz + bytes.len()), 0, pad_len);
        }
    }
    s.arena_used += size;
    Ok(at)
}

/// Allocates a new `SiftDistSet` in `CurrentMemoryContext`.
///
/// # Safety
/// `out` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dist_new(
    out: *mut *mut CSiftDistSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries `CurrentMemoryContext`.
    let cxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: allocates zeroed `CSiftDistSet`.
    let s_ptr = match unsafe { host_alloc_huge(cxt, size_of::<CSiftDistSet>(), 8, true, err) } {
        Ok(p) => p.cast::<CSiftDistSet>(),
        Err(st) => return st,
    };
    let cells_bytes = (DIST_MIN_CELLS as usize) * size_of::<u64>();
    // SAFETY: allocates zeroed initial cells array.
    let cells = match unsafe { host_alloc_huge(cxt, cells_bytes, 8, true, err) } {
        Ok(p) => p.cast::<u64>(),
        Err(st) => {
            // SAFETY: frees partially initialized set.
            unsafe { sift_host_free(s_ptr.cast()) };
            return st;
        }
    };
    // SAFETY: `s_ptr` is newly allocated and valid.
    unsafe {
        (*s_ptr).cxt = cxt;
        (*s_ptr).cap = DIST_MIN_CELLS;
        (*s_ptr).cells = cells;
        *out = s_ptr;
    }
    SiftStatus::Ok
}

/// Frees a `SiftDistSet` (`sift_dist_free`).
///
/// # Safety
/// `s` must be a valid `CSiftDistSet` pointer.
pub unsafe extern "C" fn sift_dist_free(s: *mut CSiftDistSet) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is valid and owned by caller.
    let set = unsafe { &mut *s };
    if !set.chunk.is_null() {
        for i in 0..set.nchunk as usize {
            // SAFETY: each chunk was allocated by PG context.
            unsafe { sift_host_free((*set.chunk.add(i)).cast()) };
        }
        // SAFETY: frees chunk pointer array.
        unsafe { sift_host_free(set.chunk.cast()) };
    }
    if !set.cells.is_null() {
        // SAFETY: frees cells array.
        unsafe { sift_host_free(set.cells.cast()) };
    }
    // SAFETY: frees `SiftDistSet` struct itself.
    unsafe { sift_host_free(s.cast()) };
}

/// Resident memory bytes of `SiftDistSet` (`sift_dist_bytes`).
///
/// # Safety
/// `s` must be a valid `CSiftDistSet` pointer.
pub unsafe extern "C" fn sift_dist_bytes(s: *const CSiftDistSet) -> u64 {
    // SAFETY: `s` is a valid `CSiftDistSet` pointer.
    let Some(set) = (unsafe { s.as_ref() }) else {
        return 0;
    };
    (size_of::<CSiftDistSet>() as u64)
        + u64::from(set.cap) * (size_of::<u64>() as u64)
        + set.arena_bytes
}

/// Adds a `u64` value to `SiftDistSet`.
///
/// # Safety
/// `s`, `added`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dist_add(
    s: *mut CSiftDistSet,
    v: u64,
    added: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is a valid `CSiftDistSet`.
    let set = unsafe { &mut *s };
    if v == 0 {
        let fresh = !set.has_zero;
        set.has_zero = true;
        // SAFETY: `added` is writable.
        unsafe { *added = fresh };
        return SiftStatus::Ok;
    }
    // SAFETY: ensures load factor headroom and probes `set.cells`.
    let inserted = unsafe {
        if let Err(st) = dist_reserve(set, err) {
            return st;
        }
        let cells = slice::from_raw_parts_mut(set.cells, set.cap as usize);
        dist_cells_insert_u64(cells, v)
    };
    if inserted {
        set.used += 1;
    }
    // SAFETY: `added` is writable.
    unsafe { *added = inserted };
    SiftStatus::Ok
}

/// Adds a pre-hashed byte slice to `SiftDistSet`.
///
/// # Safety
/// `s`, `bytes` (when `len > 0`), `added`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dist_add_hashed(
    s: *mut CSiftDistSet,
    hash: u64,
    bytes: *const c_void,
    len: u32,
    added: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is a valid `CSiftDistSet`.
    let set = unsafe { &mut *s };
    set.wide = true;
    // SAFETY: ensures load factor headroom.
    if let Err(st) = unsafe { dist_reserve(set, err) } {
        return st;
    }
    let slice_b = if len == 0 || bytes.is_null() {
        &[]
    } else {
        // SAFETY: `bytes` has `len` readable bytes.
        unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) }
    };
    let mask = set.cap - 1;
    let mut i = (hash as u32) & mask;
    loop {
        // SAFETY: `i < set.cap`.
        let cell = unsafe { *set.cells.add(i as usize) };
        if cell == 0 {
            break;
        }
        // SAFETY: `cell` is an occupied wide entry.
        let hdr = unsafe { entry_hdr_at(set, cell) };
        // SAFETY: `hdr` and its payload bytes are valid.
        if unsafe { (*hdr).hash == hash && (*hdr).len == len && entry_bytes_at(hdr) == slice_b } {
            // SAFETY: `added` is writable.
            unsafe { *added = false };
            return SiftStatus::Ok;
        }
        i = (i + 1) & mask;
    }
    // SAFETY: appends entry to wide arena.
    let at = match unsafe { arena_put(set, hash, slice_b, err) } {
        Ok(pos) => pos,
        Err(st) => return st,
    };
    // SAFETY: `i < set.cap`.
    unsafe { *set.cells.add(i as usize) = at + 1 };
    set.used += 1;
    // SAFETY: `added` is writable.
    unsafe { *added = true };
    SiftStatus::Ok
}

/// Adds a byte slice to `SiftDistSet`, hashing it with `sift_ht::hash::hash_bytes`.
///
/// # Safety
/// `s`, `bytes` (when `len > 0`), `added`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dist_add_bytes(
    s: *mut CSiftDistSet,
    bytes: *const c_void,
    len: u32,
    added: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let slice_b = if len == 0 || bytes.is_null() {
        &[]
    } else {
        // SAFETY: `bytes` has `len` readable bytes.
        unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) }
    };
    let h = hash_bytes(slice_b);
    // SAFETY: delegates to `sift_rs_dist_add_hashed`.
    unsafe { sift_rs_dist_add_hashed(s, h, bytes, len, added, err) }
}

/// Returns total distinct count (`sift_dist_count`).
///
/// # Safety
/// `s` must be a valid `CSiftDistSet` pointer.
pub unsafe extern "C" fn sift_dist_count(s: *const CSiftDistSet) -> u64 {
    // SAFETY: `s` is valid.
    let Some(set) = (unsafe { s.as_ref() }) else {
        return 0;
    };
    set.final_count + u64::from(set.used) + u64::from(set.has_zero)
}

/// Iterates next `u64` value (`sift_dist_next`).
///
/// # Safety
/// `s`, `pos`, and `v` must be valid pointers.
pub unsafe extern "C" fn sift_dist_next(
    s: *const CSiftDistSet,
    pos: *mut u32,
    v: *mut u64,
) -> bool {
    // SAFETY: `s`, `pos`, `v`, and `set.cells[..set.cap]` are valid per caller contract.
    unsafe {
        let set = &*s;
        let cells = slice::from_raw_parts(set.cells, set.cap as usize);
        if let Some(val) = dist_cells_next_u64(cells, set.has_zero, &mut *pos) {
            *v = val;
            true
        } else {
            false
        }
    }
}

/// Iterates next byte-slice value (`sift_dist_next_bytes`).
///
/// # Safety
/// `s`, `pos`, `bytes`, and `len` must be valid pointers.
pub unsafe extern "C" fn sift_dist_next_bytes(
    s: *const CSiftDistSet,
    pos: *mut u32,
    bytes: *mut *const u8,
    len: *mut u32,
) -> bool {
    // SAFETY: `s`, `pos`, `bytes`, `len`, and `set.cells[..set.cap]` are valid per caller contract.
    unsafe {
        let set = &*s;
        let cells = slice::from_raw_parts(set.cells, set.cap as usize);
        let Some(cv) = dist_cells_next_wide(cells, &mut *pos) else {
            return false;
        };
        let hdr = entry_hdr_at(set, cv);
        *bytes = hdr.cast::<u8>().add(size_of::<DistEntryHdr>());
        *len = (*hdr).len;
        true
    }
}

/// Merges `src` into `dst`.
///
/// # Safety
/// `dst`, `src`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dist_merge(
    dst: *mut CSiftDistSet,
    src: *const CSiftDistSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `dst` is a valid `CSiftDistSet`.
    let d = unsafe { &mut *dst };
    // SAFETY: `src` is a valid `CSiftDistSet`.
    let s = unsafe { &*src };
    let want = (u64::from(d.used) + u64::from(s.used)) * 4 / 3 + 1;
    if want > u64::from(d.cap) && want <= u64::from(u32::MAX / 2) {
        let next_p2 = (want as u32).next_power_of_two();
        // SAFETY: resizes `dst` before bulk insert.
        if let Err(st) = unsafe { dist_resize(d, next_p2, err) } {
            return st;
        }
    }
    let mut added = false;
    if s.wide {
        // SAFETY: `s.cells` has `s.cap` elements.
        let cells = unsafe { slice::from_raw_parts(s.cells, s.cap as usize) };
        for &cv in cells {
            if cv == 0 {
                continue;
            }
            // SAFETY: `cv` is a valid wide entry cell in `s`.
            let hdr = unsafe { entry_hdr_at(s, cv) };
            // SAFETY: reads entry hash/len/payload and inserts into `dst`.
            let st = unsafe {
                sift_rs_dist_add_hashed(
                    dst,
                    (*hdr).hash,
                    hdr.cast::<u8>().add(size_of::<DistEntryHdr>()).cast(),
                    (*hdr).len,
                    &mut added,
                    err,
                )
            };
            if !st.is_ok() {
                return st;
            }
        }
    } else {
        let mut pos = 0u32;
        let mut v = 0u64;
        // SAFETY: iterates all u64 values in `s`.
        while unsafe { sift_dist_next(src, &mut pos, &mut v) } {
            // SAFETY: inserts `v` into `dst`.
            let st = unsafe { sift_rs_dist_add(dst, v, &mut added, err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}
