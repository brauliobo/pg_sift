//! Distinct sets backed by PostgreSQL memory contexts.

use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_agg_group::keytab_ops::{
    dist_cells_insert_u64, dist_cells_next_u64, dist_cells_next_wide,
};
use sift_ht::hash::hash1;

use crate::c_host::sift_host_free;

use sift_host::SiftError;

use crate::abi::vec::{CSiftDistSet, align_up, allocate, resize};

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

unsafe fn dist_resize(s: &mut CSiftDistSet, cap: u32) -> Result<(), SiftError> {
    let mask = cap - 1;
    let bytes = (cap as usize) * size_of::<u64>();
    // SAFETY: `s.cxt` is a valid PG `MemoryContext`.
    let new_cells = unsafe { allocate(s.cxt, bytes, 8, true) }?.cast::<u64>();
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

unsafe fn dist_grow(s: &mut CSiftDistSet) -> Result<(), SiftError> {
    if s.cap > u32::MAX / 2 {
        return Err(SiftError::limit(
            "a group of an aggregate has more distinct values than one set holds",
            "Run the statement with sift.enable_agg = off.",
        ));
    }
    // SAFETY: `s` is valid and `s.cap << 1` does not overflow.
    unsafe { dist_resize(s, s.cap << 1) }
}

#[inline]
unsafe fn dist_reserve(s: &mut CSiftDistSet) -> Result<(), SiftError> {
    if (u64::from(s.used) + 1) * 4 > u64::from(s.cap) * 3 {
        // SAFETY: `s` is valid.
        unsafe { dist_grow(s) }?;
    }
    Ok(())
}

unsafe fn arena_room(s: &mut CSiftDistSet, size: u64) -> Result<(), SiftError> {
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
        let new_p = unsafe { resize(old_p.cast(), cap as usize) }?.cast::<u8>();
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
            unsafe { allocate(s.cxt, new_bytes, 8, false) }?
        } else {
            // SAFETY: reallocates chunk pointer array.
            unsafe { resize(s.chunk.cast(), new_bytes) }?
        }
        .cast::<*mut u8>();
        s.chunk = new_arr;
        s.chunk_cap = new_cap;
    }
    // SAFETY: allocates new arena chunk in `s.cxt`.
    let chunk_p = unsafe { allocate(s.cxt, cap as usize, 8, false) }?.cast::<u8>();
    // SAFETY: `s.nchunk < s.chunk_cap`.
    unsafe { *s.chunk.add(s.nchunk as usize) = chunk_p };
    s.nchunk += 1;
    s.arena_used = 0;
    s.arena_cap = cap;
    s.arena_bytes += cap;
    Ok(())
}

unsafe fn arena_put(s: &mut CSiftDistSet, hash: u64, bytes: &[u8]) -> Result<u64, SiftError> {
    let hdr_sz = size_of::<DistEntryHdr>();
    let size = align_up(hdr_sz + bytes.len(), 8) as u64;
    // SAFETY: ensures arena space for `size` bytes.
    unsafe { arena_room(s, size) }?;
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
            sift_pg_base::guard::write_slice(base.add(hdr_sz), bytes.as_ref());
        }
        let pad_len = (size as usize) - hdr_sz - bytes.len();
        if pad_len > 0 {
            ptr::write_bytes(base.add(hdr_sz + bytes.len()), 0, pad_len);
        }
    }
    s.arena_used += size;
    Ok(at)
}

pub(crate) unsafe fn new_set(
    cxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftDistSet, SiftError> {
    unsafe {
        let set = allocate(cxt, size_of::<CSiftDistSet>(), 8, true)?.cast::<CSiftDistSet>();
        let bytes = DIST_MIN_CELLS as usize * size_of::<u64>();
        let cells = allocate(cxt, bytes, 8, true).inspect_err(|_| sift_host_free(set.cast()))?;
        (*set).cxt = cxt;
        (*set).cap = DIST_MIN_CELLS;
        (*set).cells = cells.cast();
        Ok(set)
    }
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

pub(crate) unsafe fn add(set: &mut CSiftDistSet, v: u64) -> Result<bool, SiftError> {
    if v == 0 {
        return Ok(!core::mem::replace(&mut set.has_zero, true));
    }
    // SAFETY: the reserved cell array covers the full hash table.
    unsafe {
        dist_reserve(set)?;
        let cells = slice::from_raw_parts_mut(set.cells, set.cap as usize);
        let inserted = dist_cells_insert_u64(cells, v);
        set.used += u32::from(inserted);
        Ok(inserted)
    }
}

pub(super) unsafe fn add_hashed(
    set: &mut CSiftDistSet,
    hash: u64,
    bytes: &[u8],
) -> Result<bool, SiftError> {
    set.wide = true;
    unsafe { dist_reserve(set)? };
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
        if unsafe { (*hdr).hash == hash && entry_bytes_at(hdr) == bytes } {
            return Ok(false);
        }
        i = (i + 1) & mask;
    }
    let at = unsafe { arena_put(set, hash, bytes)? };
    unsafe { *set.cells.add(i as usize) = at + 1 };
    set.used += 1;
    Ok(true)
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
