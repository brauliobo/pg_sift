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

use sift_ht::hash::canon_f64_bits;

use crate::abi::vec::{
    CSiftI128, CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW, SVEC_UUID,
};
use crate::c_host::sift_host_free;
use crate::shared::exec_abi_vec::CSiftVec;
use sift_host::SiftError;

use crate::abi::vec::{CSiftBytes, CSiftGranuleDict, PG_MAX_ALLOC_SIZE, allocate, resize};

// Standard PostgreSQL built-in type OIDs (`catalog/pg_type_d.h`).

use crate::abi::vec::CSiftUuid16;

/// Checks whether a PostgreSQL type OID is supported by exact `COUNT(DISTINCT)` (`sift_distinct_type_ok`).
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
pub extern "C" fn sift_dkey_datum_type(typid: u32) -> bool {
    matches!(typid, NUMERICOID | UUIDOID | BYTEAOID)
}

/// Canonicalizes `f64` bits (`-0.0 == +0.0`, all NaNs unified) (`sift_distinct_f64_bits`).
pub extern "C" fn sift_distinct_f64_bits(v: f64) -> u64 {
    canon_f64_bits(v)
}

/// Initializes a `SiftDistinctKey` (`sift_dkey_init`).
///
/// # Safety
/// `k` must be a valid writable `CSiftBytes` pointer.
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
pub unsafe extern "C" fn sift_dkey_reset(k: *mut CSiftBytes) {
    // SAFETY: `k` is valid.
    unsafe { (*k).len = 0 };
}

/// Frees `SiftDistinctKey` buffer (`sift_dkey_free`).
///
/// # Safety
/// `k` must be a valid `CSiftBytes` pointer.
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

pub(crate) unsafe fn append(k: &mut CSiftBytes, data: &[u8]) -> Result<(), SiftError> {
    let need = u64::from(k.len) + (data.len() as u64);
    if need > u64::from(k.cap) {
        if need > PG_MAX_ALLOC_SIZE as u64 {
            return Err(SiftError::Limit {
                msg: "a key of over 1 GB exceeds PostgreSQL allocation limit".into(),
                detail: String::new(),
                hint: "Group by or count a shorter value.".into(),
            });
        }
        let ncap = (u64::from(k.cap) * 2)
            .max(need)
            .max(64)
            .min(PG_MAX_ALLOC_SIZE as u64) as usize;
        let new_buf = if k.buf.is_null() {
            // SAFETY: allocates inside `k.cx`.
            unsafe { allocate(k.cx, ncap, 8, false) }?
        } else {
            // SAFETY: reallocates existing buffer inside `k.cx`.
            unsafe { resize(k.buf.cast(), ncap) }?
        }
        .cast::<u8>();
        k.buf = new_buf;
        k.cap = ncap as u32;
    }
    if !data.is_empty() {
        // SAFETY: `k.buf` has room for `k.len + data.len()` bytes.
        unsafe {
            sift_pg_base::guard::write_slice(k.buf.add(k.len as usize), data.as_ref());
        }
        k.len += data.len() as u32;
    }
    Ok(())
}

pub(crate) unsafe fn integer(k: &mut CSiftBytes, v: i64) -> Result<(), SiftError> {
    let mut tmp = [0u8; 9];
    tmp[0] = 1;
    tmp[1..].copy_from_slice(&v.to_ne_bytes());
    unsafe { append(k, &tmp) }
}
pub(crate) unsafe fn bytes(
    k: &mut CSiftBytes,
    p: *const c_void,
    len: u32,
) -> Result<(), SiftError> {
    let mut hdr = [0u8; 5];
    hdr[0] = 2;
    hdr[1..].copy_from_slice(&len.to_ne_bytes());
    unsafe {
        append(k, &hdr)?;
        if len > 0 && !p.is_null() {
            append(k, slice::from_raw_parts(p.cast(), len as usize))?;
        }
    }
    Ok(())
}
pub(crate) unsafe fn fixed16(k: &mut CSiftBytes, bytes: &[u8; 16]) -> Result<(), SiftError> {
    let mut tmp = [0u8; 17];
    tmp[0] = 1;
    tmp[1..].copy_from_slice(bytes);
    unsafe { append(k, &tmp) }
}

pub(crate) unsafe fn vector(
    k: &mut CSiftBytes,
    v: &CSiftVec,
    row: u32,
    slab: *const c_char,
) -> Result<bool, SiftError> {
    let r = row as usize;
    // SAFETY: the caller supplies a valid row and the vector tag determines its lane layout.
    unsafe {
        if !v.nan.is_null() && (*v.nan.add(r >> 6) >> (r & 63)) & 1 != 0 {
            append(k, &[3])?;
        } else if !v.valid_at(r) {
            append(k, &[0])?;
        } else {
            match v.r#type {
                SVEC_I32 => integer(k, i64::from(*v.data.cast::<i32>().add(r)))?,
                SVEC_BOOL => integer(k, i64::from(*v.data.cast::<u8>().add(r)))?,
                SVEC_I64 | SVEC_NUM64 => integer(k, *v.data.cast::<i64>().add(r))?,
                SVEC_F64 => integer(k, canon_f64_bits(*v.data.cast::<f64>().add(r)) as i64)?,
                SVEC_NUM128 => {
                    let val = *v.data.cast::<CSiftI128>().add(r);
                    let mut tmp = [0; 16];
                    tmp[..8].copy_from_slice(&val.lo.to_ne_bytes());
                    tmp[8..].copy_from_slice(&val.hi.to_ne_bytes());
                    fixed16(k, &tmp)?;
                }
                SVEC_UUID => {
                    let val = *v.data.cast::<CSiftUuid16>().add(r);
                    let mut tmp = [0; 16];
                    tmp[..8].copy_from_slice(&val.hi.to_be_bytes());
                    tmp[8..].copy_from_slice(&val.lo.to_be_bytes());
                    fixed16(k, &tmp)?;
                }
                SVEC_DICT32 => {
                    let dict = &*v.dict.cast::<CSiftGranuleDict>();
                    let code = *v.data.cast::<u32>().add(r) as usize;
                    let off = *dict.off.add(code);
                    bytes(
                        k,
                        dict.bytes.add(off as usize).cast(),
                        *dict.off.add(code + 1) - off,
                    )?;
                }
                SVEC_STRVIEW => {
                    let sv = &*v.data.cast::<CSiftStrView>().add(r);
                    let p = if sv.len <= 12 {
                        ptr::addr_of!(sv.prefix).cast()
                    } else if !slab.is_null() {
                        slab.add(sv.u.offset as usize).cast()
                    } else {
                        sv.u.ptr.cast()
                    };
                    bytes(k, p, sv.len)?;
                }
                SVEC_DATUM => return Ok(true),
                _ => {
                    return Err(SiftError::Invariant {
                        msg: "count distinct: unsupported vector type in sift_dkey_vec".into(),
                    });
                }
            }
        }
    }
    Ok(false)
}
