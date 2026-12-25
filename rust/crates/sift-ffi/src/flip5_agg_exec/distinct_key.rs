//! Live C-ABI exports for `src/agg/distinct/key.c` and pure helpers from `src/agg/distinct/pg.c`.
//!
//! Backed by `sift_ht::hash::canon_f64_bits`. Byte-buffer growth uses `sift_host_alloc_huge` /
//! `sift_host_realloc_huge`, while PG varlena/numeric datum decoding stays in thin trampolines
//! in `src/host_pg/agg_exec_shells.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    NUMERICOID, OIDOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::canon_f64_bits;

use super::write_err_buf;
use crate::agg_exec_f2_ffi::{
    CSiftI128, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32,
    SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID,
};
use crate::c_host::sift_host_free;

use super::{CSiftBytes, CSiftGranuleDict, PG_MAX_ALLOC_SIZE, host_alloc_huge, host_realloc_huge};

// Standard PostgreSQL built-in type OIDs (`catalog/pg_type_d.h`).

#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct CSiftUuid16 {
    hi: u64,
    lo: u64,
}

/// Checks whether a PostgreSQL type OID is supported by exact `COUNT(DISTINCT)` (`sift_distinct_type_ok`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_distinct_type_ok(typid: u32) -> bool {
    matches!(
        typid,
        BOOLOID
            | INT2OID
            | INT4OID
            | INT8OID
            | OIDOID
            | DATEOID
            | TIMEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | FLOAT4OID
            | FLOAT8OID
            | TEXTOID
            | VARCHAROID
            | BPCHAROID
            | BYTEAOID
            | UUIDOID
            | NUMERICOID
    )
}

/// Checks whether a type OID is encoded via `sift_dkey_datum` (`sift_dkey_datum_type`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_dkey_datum_type(typid: u32) -> bool {
    matches!(typid, NUMERICOID | UUIDOID | BYTEAOID)
}

/// Canonicalizes `f64` bits (`-0.0 == +0.0`, all NaNs unified) (`sift_distinct_f64_bits`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_distinct_f64_bits(v: f64) -> u64 {
    canon_f64_bits(v)
}

/// Initializes a `SiftDistinctKey` (`sift_dkey_init`).
///
/// # Safety
/// `k` must be a valid writable `CSiftBytes` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_init(k: *mut CSiftBytes, cx: *mut sift_abi::HostMemCtx) {
    // SAFETY: `k` is valid and writable.
    unsafe {
        *k = CSiftBytes {
            cx,
            buf: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
    }
}

/// Resets `SiftDistinctKey` length to 0 (`sift_dkey_reset`).
///
/// # Safety
/// `k` must be a valid `CSiftBytes` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_reset(k: *mut CSiftBytes) {
    // SAFETY: `k` is valid.
    unsafe { (*k).len = 0 };
}

/// Frees `SiftDistinctKey` buffer (`sift_dkey_free`).
///
/// # Safety
/// `k` must be a valid `CSiftBytes` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_free(k: *mut CSiftBytes) {
    // SAFETY: `k` is valid.
    let kb = unsafe { &mut *k };
    if !kb.buf.is_null() {
        // SAFETY: frees buffer allocated in `kb.cx`.
        unsafe { sift_host_free(kb.buf.cast()) };
    }
    *kb = CSiftBytes {
        cx: ptr::null_mut(),
        buf: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}

pub(crate) unsafe fn bytes_append(
    k: &mut CSiftBytes,
    data: &[u8],
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let need = u64::from(k.len) + (data.len() as u64);
    if need > u64::from(k.cap) {
        if need > PG_MAX_ALLOC_SIZE as u64 {
            write_err_buf(
                err,
                SiftStatus::ErrLimit,
                "a key of over 1 GB exceeds PostgreSQL allocation limit",
                None,
                Some("Group by or count a shorter value."),
            );
            return Err(SiftStatus::ErrLimit);
        }
        let ncap = (u64::from(k.cap) * 2)
            .max(need)
            .max(64)
            .min(PG_MAX_ALLOC_SIZE as u64) as usize;
        let new_buf = if k.buf.is_null() {
            // SAFETY: allocates inside `k.cx`.
            unsafe { host_alloc_huge(k.cx, ncap, 8, false, err) }?
        } else {
            // SAFETY: reallocates existing buffer inside `k.cx`.
            unsafe { host_realloc_huge(k.buf.cast(), ncap, err) }?
        }
        .cast::<u8>();
        k.buf = new_buf;
        k.cap = ncap as u32;
    }
    if !data.is_empty() {
        // SAFETY: `k.buf` has room for `k.len + data.len()` bytes.
        unsafe {
            ptr::copy_nonoverlapping(data.as_ptr(), k.buf.add(k.len as usize), data.len());
        }
        k.len += data.len() as u32;
    }
    Ok(())
}

/// Appends NULL tag (0) to `SiftDistinctKey`.
///
/// # Safety
/// `k` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_null(k: *mut CSiftBytes, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `k` is valid.
    match unsafe { bytes_append(&mut *k, &[0u8], err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Appends `i64` tag (1) + 8 bytes to `SiftDistinctKey`.
///
/// # Safety
/// `k` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_i64(
    k: *mut CSiftBytes,
    v: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp = [0u8; 9];
    tmp[0] = 1;
    tmp[1..9].copy_from_slice(&v.to_ne_bytes());
    // SAFETY: `k` is valid.
    match unsafe { bytes_append(&mut *k, &tmp, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Appends canonicalized `f64` bits to `SiftDistinctKey`.
///
/// # Safety
/// `k` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_f64(
    k: *mut CSiftBytes,
    v: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to `sift_rs_dkey_i64` with canonicalized bits.
    unsafe { sift_rs_dkey_i64(k, canon_f64_bits(v) as i64, err) }
}

/// Appends byte-slice tag (2) + `len: u32` + `len` bytes to `SiftDistinctKey`.
///
/// # Safety
/// `k`, `p` (when `len > 0`), and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_bytes(
    k: *mut CSiftBytes,
    p: *const c_void,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `k` is valid.
    let kb = unsafe { &mut *k };
    let mut hdr = [0u8; 5];
    hdr[0] = 2;
    hdr[1..5].copy_from_slice(&len.to_ne_bytes());
    // SAFETY: appends header.
    if let Err(st) = unsafe { bytes_append(kb, &hdr, err) } {
        return st;
    }
    if len > 0 && !p.is_null() {
        // SAFETY: `p` has `len` readable bytes.
        let s = unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) };
        // SAFETY: appends payload.
        if let Err(st) = unsafe { bytes_append(kb, s, err) } {
            return st;
        }
    }
    SiftStatus::Ok
}

/// Appends fixed-width 16-byte UUID (tag 1 + 16 bytes) to `SiftDistinctKey`.
///
/// # Safety
/// `k`, `bytes`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_uuid16(
    k: *mut CSiftBytes,
    bytes: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp = [0u8; 17];
    tmp[0] = 1;
    // SAFETY: `bytes` has 16 readable bytes.
    unsafe { ptr::copy_nonoverlapping(bytes, tmp.as_mut_ptr().add(1), 16) };
    // SAFETY: `k` is valid.
    match unsafe { bytes_append(&mut *k, &tmp, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Encodes one vector row into `SiftDistinctKey`; sets `*need_datum_out = true` when `v->type == SVEC_DATUM`
/// so C calls `sift_dkey_datum` without crossing back through Rust.
///
/// # Safety
/// `k`, `v`, `need_datum_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_dkey_vec(
    k: *mut CSiftBytes,
    v: *const CSiftVec,
    row: u32,
    slab: *const c_char,
    need_datum_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `need_datum_out` is writable.
    unsafe { *need_datum_out = false };
    // SAFETY: `k` is valid.
    let kb = unsafe { &mut *k };
    // SAFETY: `v` is valid.
    let vec = unsafe { &*v };
    let r = row as usize;

    // Check `sift_vec_state_at`: NaN first (only valid when `nan` bitmap is set), else NULL if !valid.
    if !vec.nan.is_null() {
        // SAFETY: `vec.nan` covers `r >> 6`.
        let is_nan = ((unsafe { *vec.nan.add(r >> 6) } >> (r & 63)) & 1) != 0;
        if is_nan {
            // SAFETY: appends NaN tag (3).
            return match unsafe { bytes_append(kb, &[3u8], err) } {
                Ok(()) => SiftStatus::Ok,
                Err(st) => st,
            };
        }
    }
    // SAFETY: `r` is a valid row of `vec`.
    if !unsafe { vec.valid_at(r) } {
        // SAFETY: appends NULL tag (0).
        return unsafe { sift_rs_dkey_null(k, err) };
    }

    match vec.r#type {
        SVEC_I32 => {
            // SAFETY: `vec.data` holds `i32` lanes.
            let val = unsafe { *vec.data.cast::<i32>().add(r) };
            // SAFETY: appends `i64`.
            unsafe { sift_rs_dkey_i64(k, i64::from(val), err) }
        }
        SVEC_BOOL => {
            // SAFETY: `vec.data` holds `u8` lanes.
            let val = unsafe { *vec.data.cast::<u8>().add(r) };
            // SAFETY: appends `i64`.
            unsafe { sift_rs_dkey_i64(k, i64::from(val), err) }
        }
        SVEC_I64 | SVEC_NUM64 => {
            // SAFETY: `vec.data` holds `i64` lanes.
            let val = unsafe { *vec.data.cast::<i64>().add(r) };
            // SAFETY: appends `i64`.
            unsafe { sift_rs_dkey_i64(k, val, err) }
        }
        SVEC_NUM128 => {
            // SAFETY: `vec.data` holds `CSiftI128` lanes.
            let val = unsafe { *vec.data.cast::<CSiftI128>().add(r) };
            let mut tmp = [0u8; 17];
            tmp[0] = 1;
            tmp[1..9].copy_from_slice(&val.lo.to_ne_bytes());
            tmp[9..17].copy_from_slice(&val.hi.to_ne_bytes());
            // SAFETY: appends 17-byte `i128` key.
            match unsafe { bytes_append(kb, &tmp, err) } {
                Ok(()) => SiftStatus::Ok,
                Err(st) => st,
            }
        }
        SVEC_F64 => {
            // SAFETY: `vec.data` holds `f64` lanes.
            let val = unsafe { *vec.data.cast::<f64>().add(r) };
            // SAFETY: appends canonical `f64`.
            unsafe { sift_rs_dkey_f64(k, val, err) }
        }
        SVEC_UUID => {
            // SAFETY: `vec.data` holds `CSiftUuid16` lanes.
            let u = unsafe { *vec.data.cast::<CSiftUuid16>().add(r) };
            let mut bytes = [0u8; 16];
            bytes[0..8].copy_from_slice(&u.hi.to_be_bytes());
            bytes[8..16].copy_from_slice(&u.lo.to_be_bytes());
            // SAFETY: appends 16-byte UUID.
            unsafe { sift_rs_dkey_uuid16(k, bytes.as_ptr(), err) }
        }
        SVEC_DICT32 => {
            // SAFETY: `vec.dict` is a valid `CSiftGranuleDict` and `vec.data` holds `u32` codes.
            let (p, len) = unsafe {
                let dict = &*vec.dict.cast::<CSiftGranuleDict>();
                let c = *vec.data.cast::<u32>().add(r) as usize;
                let off = *dict.off.add(c) as usize;
                let next_off = *dict.off.add(c + 1) as usize;
                (
                    dict.bytes.add(off).cast::<c_void>(),
                    (next_off - off) as u32,
                )
            };
            // SAFETY: appends dictionary string bytes.
            unsafe { sift_rs_dkey_bytes(k, p, len, err) }
        }
        SVEC_STRVIEW => {
            // SAFETY: `vec.data` holds `CSiftStrView` lanes.
            let sv = unsafe { &*vec.data.cast::<CSiftStrView>().add(r) };
            let len = sv.len;
            let p: *const c_void = if len <= 12 {
                ptr::addr_of!(sv.prefix).cast()
            } else if !slab.is_null() {
                // SAFETY: `slab` base + `u.offset` when `slab != NULL`.
                unsafe { slab.add(sv.u.offset as usize) }.cast()
            } else {
                // SAFETY: `u.ptr` when `slab == NULL` and `len > 12`.
                unsafe { sv.u.ptr }.cast()
            };
            // SAFETY: appends string view bytes.
            unsafe { sift_rs_dkey_bytes(k, p, len, err) }
        }
        SVEC_DATUM => {
            // SAFETY: signal C shell to call `sift_dkey_datum`.
            unsafe { *need_datum_out = true };
            SiftStatus::Ok
        }
        _ => {
            write_err_buf(
                err,
                SiftStatus::ErrInvariant,
                "count distinct: unsupported vector type in sift_dkey_vec",
                None,
                None,
            );
            SiftStatus::ErrInvariant
        }
    }
}
