//! Thin FFI shim for `src/col/f2/cube/sdict.c` delegating hash-table probing,
//! rehashing, and dictionary offset validation to `#![forbid(unsafe_code)]`
//! `sift_f2_cube::read_mask`.

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_cube::read_mask::{
    DictProbeResult, sdict_find_empty_slot, sdict_probe_slots, sdict_rehash_into,
    sdict_validate_entry,
};

use crate::c_host::sift_host_hash_bytes;
use crate::f2a_cube_ffi::abi::{
    SiftScopeDictC, sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_meta_dict_info,
    sift_f2a_section_len,
};
use crate::f2a_cube_ffi::{palloc_in, pfree, regrow_in, set_err};

/// # Safety
/// `d` must be valid; `mcxt` must be a valid host `MemoryContext`.
pub unsafe extern "C" fn sift_sdict_init(d: *mut SiftScopeDictC, mcxt: *mut HostMemCtx) {
    if d.is_null() {
        return;
    }
    // SAFETY: `d` is valid and writable.
    unsafe {
        ptr::write_bytes(d, 0, 1);
        (*d).mcxt = mcxt;
    }
}

unsafe fn sdict_rehash(d: &mut SiftScopeDictC, nslot: u32) {
    let bytes = (nslot as usize) * size_of::<u32>();
    // SAFETY: allocates zeroed slot array in `d.mcxt`, rehashes existing entries, frees old table.
    unsafe {
        let slot = palloc_in(d.mcxt, bytes, true).cast::<u32>();
        let new_slots = slice::from_raw_parts_mut(slot, nslot as usize);
        let strs = if d.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(d.str_arr, d.n as usize)
        };
        let lens = if d.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(d.len, d.n as usize)
        };
        sdict_rehash_into(new_slots, d.n, |c| {
            sift_host_hash_bytes(strs[c as usize].cast::<u8>(), lens[c as usize] as usize)
        });
        if !d.slot.is_null() {
            pfree(d.slot.cast::<c_void>());
        }
        d.slot = slot;
        d.nslot = nslot;
    }
}

/// # Safety
/// `d` must be initialized; `s` must be readable for `len` bytes when `len > 0`.
pub unsafe extern "C" fn sift_sdict_intern(
    d: *mut SiftScopeDictC,
    s: *const c_char,
    len: u32,
) -> u32 {
    // SAFETY: `d` is valid and `s` is readable for `len` bytes.
    unsafe {
        let dr = &mut *d;
        if dr.nslot == 0 {
            sdict_rehash(dr, 64);
        }
        let hash = sift_host_hash_bytes(s.cast::<u8>(), len as usize);
        let s_bytes = if len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(s.cast::<u8>(), len as usize)
        };
        let slots = slice::from_raw_parts(dr.slot, dr.nslot as usize);
        let strs = if dr.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(dr.str_arr, dr.n as usize)
        };
        let lens = if dr.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(dr.len, dr.n as usize)
        };
        let mut slot_idx = match sdict_probe_slots(slots, hash, |c| {
            let cu = c as usize;
            if lens[cu] != len {
                return false;
            }
            if len == 0 {
                return true;
            }
            slice::from_raw_parts(strs[cu].cast::<u8>(), len as usize) == s_bytes
        }) {
            DictProbeResult::Found(code) => return code,
            DictProbeResult::EmptySlot(idx) => idx,
        };
        if dr.n == dr.cap {
            let cap = if dr.cap == 0 { 64 } else { dr.cap * 2 };
            dr.str_arr = regrow_in(
                dr.mcxt,
                dr.str_arr.cast::<c_void>(),
                (cap as usize) * size_of::<*mut c_char>(),
            )
            .cast::<*mut c_char>();
            dr.len = regrow_in(
                dr.mcxt,
                dr.len.cast::<c_void>(),
                (cap as usize) * size_of::<u32>(),
            )
            .cast::<u32>();
            dr.cap = cap;
        }
        if (dr.n + 1) * 2 > dr.nslot {
            sdict_rehash(dr, dr.nslot * 2);
            let slots_after = slice::from_raw_parts(dr.slot, dr.nslot as usize);
            slot_idx = sdict_find_empty_slot(slots_after, hash);
        }
        let dst = palloc_in(dr.mcxt, (len as usize) + 1, false).cast::<c_char>();
        if len > 0 && !dst.is_null() {
            ptr::copy_nonoverlapping(s, dst, len as usize);
        }
        let idx = dr.n as usize;
        *dr.str_arr.add(idx) = dst;
        *dr.len.add(idx) = len;
        dr.n += 1;
        *dr.slot.add(slot_idx) = dr.n;
        dr.n - 1
    }
}

/// FFI entrypoint for `sift_scope_dict_get`.
///
/// # Safety
/// `m`, `len_out`, `owned`, and `out_ptr` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_scope_dict_get(
    m: *const c_void,
    code: u32,
    len_out: *mut u32,
    owned: *mut *mut c_char,
    out_ptr: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sec: *const c_void = ptr::null();
    let mut wide = false;
    let mut n: u32 = 0;
    // SAFETY: queries dict metadata and reads 4-byte entry count via `SIFT_HOST_TRY`.
    let slen = unsafe {
        sift_f2a_meta_dict_info(m, &mut sec, &mut wide);
        let slen = sift_f2a_section_len(sec);
        crate::try_status!(sift_f2a_bytes_read(
            sec,
            0,
            4,
            ptr::from_mut(&mut n).cast::<c_void>(),
            err
        ));
        slen
    };
    let off_sz: u64 = if wide { 8 } else { 4 };
    if 4u64 + (u64::from(n) + 1) * off_sz > slen {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope object: invalid dictionary size",
        );
    }
    if code >= n {
        // SAFETY: `out_ptr` is valid.
        unsafe { *out_ptr = ptr::null() };
        return SiftStatus::Ok;
    }
    let (a, b) = if wide {
        // SAFETY: reads two contiguous 64-bit offsets via `SIFT_HOST_TRY`.
        let pair: [u64; 2] =
            match unsafe { crate::f2a_cube_ffi::read_pod(sec, 4 + u64::from(code) * 8, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        (pair[0], pair[1])
    } else {
        // SAFETY: reads two contiguous 32-bit offsets via `SIFT_HOST_TRY`.
        let pair: [u32; 2] =
            match unsafe { crate::f2a_cube_ffi::read_pod(sec, 4 + u64::from(code) * 4, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        (u64::from(pair[0]), u64::from(pair[1]))
    };
    let (byte_off, sl) = match sdict_validate_entry(slen, n, wide, a, b) {
        Ok(v) => v,
        Err(msg) => return set_err(err, SiftStatus::ErrInvariant, msg),
    };
    // SAFETY: sets `*len_out` and views dictionary bytes via `SIFT_HOST_TRY`.
    unsafe {
        *len_out = sl;
        sift_f2a_bytes_view(sec, byte_off, u64::from(sl), owned, out_ptr, err)
    }
}

/// FFI entrypoint for `sift_scope_dict_count`.
///
/// # Safety
/// `m` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_scope_dict_count(
    m: *const c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sec: *const c_void = ptr::null();
    let mut wide = false;
    // SAFETY: queries dict section and reads count via `SIFT_HOST_TRY`.
    unsafe {
        sift_f2a_meta_dict_info(m, &mut sec, &mut wide);
        let slen = sift_f2a_section_len(sec);
        if slen < 4 {
            *out = 0;
            return SiftStatus::Ok;
        }
        let mut n = 0u32;
        let st = sift_f2a_bytes_read(sec, 0, 4, ptr::from_mut(&mut n).cast::<c_void>(), err);
        if st.is_ok() {
            *out = n;
        }
        st
    }
}

/// FFI entrypoint for `sift_scope_dict_find`.
///
/// # Safety
/// `m`, `s` (for `len` bytes when `len > 0`), and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_scope_dict_find(
    m: *const c_void,
    s: *const c_char,
    len: u32,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    // SAFETY: gets dictionary entry count and borrows target slice.
    let target = unsafe {
        crate::try_status!(sift_rs_f2a_scope_dict_count(m, &mut n, err));
        if len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(s.cast::<u8>(), len as usize)
        }
    };
    for code in 0..n {
        let mut owned: *mut c_char = ptr::null_mut();
        let mut clen = 0u32;
        let mut p: *const c_char = ptr::null();
        // SAFETY: looks up entry `code` and compares bytes.
        let matched = unsafe {
            let st2 = sift_rs_f2a_scope_dict_get(m, code, &mut clen, &mut owned, &mut p, err);
            if !st2.is_ok() {
                pfree(owned.cast::<c_void>());
                return st2;
            }
            let eq = !p.is_null()
                && clen == len
                && (len == 0 || slice::from_raw_parts(p.cast::<u8>(), len as usize) == target);
            if !owned.is_null() {
                pfree(owned.cast::<c_void>());
            }
            eq
        };
        if matched {
            // SAFETY: `out` is valid.
            unsafe { *out = i64::from(code) };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `out` is valid.
    unsafe { *out = -1 };
    SiftStatus::Ok
}
