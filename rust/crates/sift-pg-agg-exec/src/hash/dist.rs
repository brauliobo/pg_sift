//! Distinct sets backed by PostgreSQL memory contexts.

use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_agg_group::keytab::dist_cells_insert_u64;
use sift_agg_group::keytab::dist_cells_next_u64;
use sift_agg_group::keytab::dist_cells_next_wide;
use sift_ht::hash::hash1;

use crate::c::sift_host_free;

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
fn entry_hdr_at(s: &CSiftDistSet, cell: u64) -> *const DistEntryHdr {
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let len = (*hdr).len as usize;
        if len == 0 {
            return &[];
        }
        let p = hdr.cast::<u8>().add(size_of::<DistEntryHdr>());
        slice::from_raw_parts(p, len)
    }
}

#[inline]
fn home_of(s: &CSiftDistSet, cell_value: u64, mask: u32) -> u32 {
    let h = if s.wide {
        let hdr = entry_hdr_at(s, cell_value);
        // SAFETY: `hdr` is valid.
        unsafe { (*hdr).hash }
    } else {
        hash1(cell_value)
    };
    (h as u32) & mask
}

fn dist_resize(s: &mut CSiftDistSet, cap: u32) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mask = cap - 1;
        let bytes = (cap as usize) * size_of::<u64>();
        let new_cells = allocate(s.cxt, bytes, 8, true)?.cast::<u64>();
        let (dst, src) = (
            slice::from_raw_parts_mut(new_cells, cap as usize),
            slice::from_raw_parts(s.cells, s.cap as usize),
        );
        for &cv in src {
            if cv == 0 {
                continue;
            }
            let mut at = home_of(s, cv, mask);
            while dst[at as usize] != 0 {
                at = (at + 1) & mask;
            }
            dst[at as usize] = cv;
        }
        sift_host_free(s.cells);
        s.cells = new_cells;
        s.cap = cap;
        Ok(())
    }
}

fn dist_grow(s: &mut CSiftDistSet) -> Result<(), SiftError> {
    if s.cap > u32::MAX / 2 {
        return Err(SiftError::limit(
            "a group of an aggregate has more distinct values than one set holds",
            "Run the statement with sift.enable_agg = off.",
        ));
    }
    dist_resize(s, s.cap << 1)
}

#[inline]
fn dist_reserve(s: &mut CSiftDistSet) -> Result<(), SiftError> {
    if (u64::from(s.used) + 1) * 4 > u64::from(s.cap) * 3 {
        dist_grow(s)?;
    }
    Ok(())
}

fn arena_room(s: &mut CSiftDistSet, size: u64) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
            let old_p = *s.chunk.add(last);
            let new_p = resize(old_p.cast(), cap as usize)?.cast::<u8>();
            *s.chunk.add(last) = new_p;
            s.arena_bytes += cap - s.arena_cap;
            s.arena_cap = cap;
            return Ok(());
        }
        let cap = size.max(DIST_MIN_ARENA);
        if s.nchunk == s.chunk_cap {
            let new_cap = if s.chunk_cap != 0 { s.chunk_cap * 2 } else { 8 };
            let new_bytes = (new_cap as usize) * size_of::<*mut u8>();
            let new_arr = if s.chunk.is_null() {
                allocate(s.cxt, new_bytes, 8, false)?
            } else {
                resize(s.chunk.cast(), new_bytes)?
            }
            .cast::<*mut u8>();
            s.chunk = new_arr;
            s.chunk_cap = new_cap;
        }
        let chunk_p = allocate(s.cxt, cap as usize, 8, false)?.cast::<u8>();
        *s.chunk.add(s.nchunk as usize) = chunk_p;
        s.nchunk += 1;
        s.arena_used = 0;
        s.arena_cap = cap;
        s.arena_bytes += cap;
        Ok(())
    }
}

fn arena_put(s: &mut CSiftDistSet, hash: u64, bytes: &[u8]) -> Result<u64, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let hdr_sz = size_of::<DistEntryHdr>();
        let size = align_up(hdr_sz + bytes.len(), 8) as u64;
        arena_room(s, size)?;
        let chunk_idx = (s.nchunk - 1) as u64;
        let at = (chunk_idx << DIST_CHUNK_BITS) + s.arena_used;
        let base = (*s.chunk.add(chunk_idx as usize)).add(s.arena_used as usize);
        let hdr = DistEntryHdr {
            hash,
            len: bytes.len() as u32,
            pad: 0,
        };

        ptr::write(base.cast::<DistEntryHdr>(), hdr);
        if !bytes.is_empty() {
            sift_pg_base::guard::write_slice(base.add(hdr_sz), bytes.as_ref());
        }
        let pad_len = (size as usize) - hdr_sz - bytes.len();
        if pad_len > 0 {
            ptr::write_bytes(base.add(hdr_sz + bytes.len()), 0, pad_len);
        }

        s.arena_used += size;
        Ok(at)
    }
}

pub(crate) unsafe fn new_set(
    cxt: *mut sift_abi::HostMemCtx,
) -> Result<*mut CSiftDistSet, SiftError> {
    unsafe {
        let set = allocate(cxt, size_of::<CSiftDistSet>(), 8, true)?.cast::<CSiftDistSet>();
        let bytes = DIST_MIN_CELLS as usize * size_of::<u64>();
        let cells = allocate(cxt, bytes, 8, true).inspect_err(|_| sift_host_free(set))?;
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() {
            return;
        }
        let set = &mut *s;
        if !set.chunk.is_null() {
            for i in 0..set.nchunk as usize {
                sift_host_free(*set.chunk.add(i));
            }
            sift_host_free(set.chunk);
        }
        if !set.cells.is_null() {
            sift_host_free(set.cells);
        }
        sift_host_free(s);
    }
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

pub(super) fn add_hashed(
    set: &mut CSiftDistSet,
    hash: u64,
    bytes: &[u8],
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        set.wide = true;
        dist_reserve(set)?;
        let mask = set.cap - 1;
        let mut i = (hash as u32) & mask;
        loop {
            let cell = *set.cells.add(i as usize);
            if cell == 0 {
                break;
            }
            let hdr = entry_hdr_at(set, cell);
            if (*hdr).hash == hash && entry_bytes_at(hdr) == bytes {
                return Ok(false);
            }
            i = (i + 1) & mask;
        }
        let at = arena_put(set, hash, bytes)?;
        *set.cells.add(i as usize) = at + 1;
        set.used += 1;
        Ok(true)
    }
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
