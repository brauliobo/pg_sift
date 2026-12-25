//! Live C-ABI exports for `src/agg/win/dict.h`, replacing `src/agg/win/dict.c` (228 LOC).
//!
//! Thin FFI boundary backed by `#![forbid(unsafe_code)]` `sift_agg_exec::win::carry`
//! (`win_dict_probe`, `win_dict_rehash`, `win_dict_insert_slot`, `pg_varlena_header`).

use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::pg::VARHDRSZ;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::win::carry::{
    pg_varlena_header, win_dict_insert_slot, win_dict_probe, win_dict_rehash,
};
use sift_ht::hash::hash_bytes;

use crate::c_host::{sift_host_buffile_write, sift_host_free};

use super::{alloc_pg_bytes, realloc_pg_bytes};

/// C-ABI mirror of `SiftWinDict` (`src/agg/win/dict.h`, size 72).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinDict {
    pub vals: *mut *mut u8,
    pub len: *mut u32,
    pub hashes: *mut u64,
    pub ht: *mut u32,
    pub n: u32,
    pub cap: u32,
    pub ht_cap: u32,
    pub _pad: u32,
    pub bytes: u64,
    pub hits: u64,
    pub entries: u64,
}

/// C-ABI mirror of `SiftWinVarLoc` (`src/agg/win/dict.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVarLoc {
    pub off: i64,
    pub len: u32,
    pub _pad: u32,
}

#[inline]
unsafe fn varlena_meta(t: *const u8) -> (usize, usize) {
    // SAFETY: PG varlena is at least 1 byte (or 4 bytes if 4-byte header).
    let b0 = unsafe { *t };
    if (b0 & 1) != 0 {
        pg_varlena_header([b0, 0, 0, 0])
    } else {
        // SAFETY: 4-byte varlena header is readable.
        let hdr = unsafe { *(t.cast::<[u8; 4]>()) };
        pg_varlena_header(hdr)
    }
}

/// Resets `SiftWinDict` metadata (`sift_win_dict_reset`).
///
/// # Safety
/// `d` must be a valid `CSiftWinDict *`.
pub unsafe extern "C" fn sift_win_dict_reset(d: *mut CSiftWinDict) {
    // SAFETY: `d` is valid.
    let dict = unsafe { &mut *d };
    dict.vals = ptr::null_mut();
    dict.len = ptr::null_mut();
    dict.hashes = ptr::null_mut();
    dict.ht = ptr::null_mut();
    dict.n = 0;
    dict.cap = 0;
    dict.ht_cap = 0;
    dict.bytes = 0;
}

unsafe fn dict_find(d: &CSiftWinDict, needle: &[u8], h: u64) -> Option<u32> {
    if d.ht_cap == 0 || d.ht.is_null() {
        return None;
    }
    // SAFETY: `d.ht`, `d.hashes`, `d.len`, and `d.vals` cover `ht_cap`/`n` entries.
    let (ht, hashes, lens, vals) = unsafe {
        let n = d.n as usize;
        (
            slice::from_raw_parts(d.ht, d.ht_cap as usize),
            slice::from_raw_parts(d.hashes, n),
            slice::from_raw_parts(d.len, n),
            slice::from_raw_parts(d.vals, n),
        )
    };
    win_dict_probe(ht, hashes, lens, h, needle.len() as u32, |c| {
        // SAFETY: `vals[c]` points to a valid PG `text` varlena.
        unsafe {
            let t = vals[c];
            let (hdr_len, total) = varlena_meta(t);
            slice::from_raw_parts(t.add(hdr_len), total.saturating_sub(hdr_len)) == needle
        }
    })
}

/// Estimates bytes added if `(p, len)` were interned (`sift_win_dict_extra_bytes`).
///
/// # Safety
/// `d` and `p` (when `len > 0`) must be valid pointers.
pub unsafe extern "C" fn sift_win_dict_extra_bytes(
    d: *const CSiftWinDict,
    p: *const u8,
    len: u32,
) -> u64 {
    let bytes = if len > 0 {
        // SAFETY: `p` covers `len`.
        unsafe { slice::from_raw_parts(p, len as usize) }
    } else {
        &[]
    };
    let h = hash_bytes(bytes);
    // SAFETY: `d` is valid.
    if unsafe { dict_find(&*d, bytes, h) }.is_some() {
        0
    } else {
        (VARHDRSZ as u64)
            + u64::from(len)
            + (size_of::<usize>() + size_of::<u32>() + size_of::<u64>()) as u64
    }
}

/// Looks up `(p, len)` in `d`, or prepares a new code slot (growing arrays + rehashing)
/// (`sift_rs_win_dict_intern_prep`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_win_dict_intern_prep(
    d_ptr: *mut CSiftWinDict,
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
    code_out: *mut u32,
    added_out: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d_ptr` and `p[..len]` are valid per caller contract.
    let (d, bytes) = unsafe {
        let bytes = if len > 0 {
            slice::from_raw_parts(p, len as usize)
        } else {
            &[]
        };
        (&mut *d_ptr, bytes)
    };
    let h = hash_bytes(bytes);
    // SAFETY: searches existing dictionary entries.
    if let Some(code) = unsafe { dict_find(d, bytes, h) } {
        d.hits += 1;
        // SAFETY: outputs are writable.
        unsafe {
            *code_out = code;
            *added_out = 0;
            *found_out = true;
        }
        return SiftStatus::Ok;
    }

    let mut inc = 0u64;
    if d.n == d.cap {
        let ncap = if d.cap != 0 { d.cap * 2 } else { 32 };
        let elem = (size_of::<*mut u8>() + size_of::<u32>() + size_of::<u64>()) as u64;
        let ncap_u = ncap as usize;
        // SAFETY: allocates or grows `vals`, `len`, and `hashes` in `cx`.
        let ok = unsafe {
            let new_vals = if d.vals.is_null() {
                alloc_pg_bytes(cx, ncap_u * size_of::<*mut u8>(), 8, false, err)
            } else {
                realloc_pg_bytes(d.vals.cast(), ncap_u * size_of::<*mut u8>(), err)
            };
            let new_len = if d.len.is_null() {
                alloc_pg_bytes(cx, ncap_u * size_of::<u32>(), 8, false, err)
            } else {
                realloc_pg_bytes(d.len.cast(), ncap_u * size_of::<u32>(), err)
            };
            let new_hashes = if d.hashes.is_null() {
                alloc_pg_bytes(cx, ncap_u * size_of::<u64>(), 8, false, err)
            } else {
                realloc_pg_bytes(d.hashes.cast(), ncap_u * size_of::<u64>(), err)
            };
            if new_vals.is_null() || new_len.is_null() || new_hashes.is_null() {
                false
            } else {
                d.vals = new_vals.cast();
                d.len = new_len.cast();
                d.hashes = new_hashes.cast();
                true
            }
        };
        if !ok {
            return SiftStatus::ErrOom;
        }
        inc += (u64::from(ncap) - u64::from(d.cap)) * elem;
        d.cap = ncap;
    }

    if u64::from(d.n + 1) * 10 >= u64::from(d.ht_cap) * 7 {
        let nht_cap = if d.ht_cap != 0 { d.ht_cap * 2 } else { 64 };
        // SAFETY: allocates zeroed hash table, rehashes existing hashes, and frees old table.
        let ok = unsafe {
            let nht = alloc_pg_bytes(cx, (nht_cap as usize) * 4, 8, true, err).cast::<u32>();
            if nht.is_null() {
                false
            } else {
                let hashes = if d.n == 0 {
                    &[]
                } else {
                    slice::from_raw_parts(d.hashes, d.n as usize)
                };
                win_dict_rehash(hashes, slice::from_raw_parts_mut(nht, nht_cap as usize));
                if !d.ht.is_null() {
                    sift_host_free(d.ht.cast());
                }
                d.ht = nht;
                true
            }
        };
        if !ok {
            return SiftStatus::ErrOom;
        }
        inc += u64::from(nht_cap - d.ht_cap) * 4;
        d.ht_cap = nht_cap;
    }

    let code = d.n;
    d.n += 1;
    // SAFETY: writes metadata and inserts `code + 1` into `d.ht`, then writes outputs.
    unsafe {
        *d.len.add(code as usize) = len;
        *d.hashes.add(code as usize) = h;
        win_dict_insert_slot(slice::from_raw_parts_mut(d.ht, d.ht_cap as usize), h, code);
        inc += (VARHDRSZ as u64) + u64::from(len);
        d.bytes += inc;
        d.entries += 1;
        *code_out = code;
        *added_out = inc;
        *found_out = false;
    }
    SiftStatus::Ok
}

/// Spills all dictionary `text *` values to `var_spill` (`sift_rs_win_dict_spill`).
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_win_dict_spill(
    d_ptr: *const CSiftWinDict,
    cx: *mut HostMemCtx,
    var_spill: *mut HostBufFile,
    var_off: *mut i64,
    locs_out: *mut *mut CSiftWinVarLoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `d_ptr` is valid; allocates `locs` array in `cx` and reads `d.vals`.
    let (n, vals, locs_ptr, locs, mut off) = unsafe {
        let d = &*d_ptr;
        let n = d.n as usize;
        let locs_ptr = alloc_pg_bytes(cx, n * size_of::<CSiftWinVarLoc>(), 8, false, err)
            .cast::<CSiftWinVarLoc>();
        if locs_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let vals = if n == 0 {
            &[]
        } else {
            slice::from_raw_parts(d.vals, n)
        };
        (
            n,
            vals,
            locs_ptr,
            slice::from_raw_parts_mut(locs_ptr, n),
            *var_off,
        )
    };
    for c in 0..n {
        let t = vals[c];
        // SAFETY: reads total varlena byte length and writes to `var_spill`.
        let (sz, st) = unsafe {
            let (_, sz) = varlena_meta(t);
            let st = sift_host_buffile_write(var_spill, t, sz, err);
            (sz, st)
        };
        if !st.is_ok() {
            return st;
        }
        locs[c] = CSiftWinVarLoc {
            off,
            len: sz as u32,
            _pad: 0,
        };
        off += sz as i64;
    }
    // SAFETY: writes updated offset and `locs_out`.
    unsafe {
        *var_off = off;
        *locs_out = locs_ptr;
    }
    SiftStatus::Ok
}
