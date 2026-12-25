//! Thin C-ABI exports for `sift.arg_max` / `sift.arg_min` (`src/agg/argext/sql.h`),
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::argext`.

use core::ffi::{CStr, c_char, c_int};

use sift_agg_exec::argext::{
    ARGEXT_WIRE_HDR_BYTES, ArgextWireHdr, argext_aggref_dir, argext_is_better, argext_wire_decode,
    argext_wire_encode,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// Returns whether a new `cmp` value beats the current state under `dir`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_argext_is_better(dir: c_int, cmp_res: i32) -> bool {
    argext_is_better(dir, cmp_res)
}

/// Encodes the 16-byte `SiftArgWire` header into `dst[..16]`.
///
/// # Safety
/// `dst` must point to at least 16 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_argext_wire_encode(
    cmp_type: u32,
    val_type: u32,
    collation: u32,
    has: bool,
    val_null: bool,
    dst: *mut u8,
) {
    let bytes = argext_wire_encode(ArgextWireHdr {
        cmp_type,
        val_type,
        collation,
        has,
        val_null,
    });
    // SAFETY: caller provides at least `ARGEXT_WIRE_HDR_BYTES` writable bytes.
    let out = unsafe { opt_slice_mut(dst, ARGEXT_WIRE_HDR_BYTES) };
    if out.len() == ARGEXT_WIRE_HDR_BYTES {
        out.copy_from_slice(&bytes);
    }
}

/// Decodes the 16-byte `SiftArgWire` header from `src[..16]`.
///
/// # Safety
/// `src` must cover 16 bytes; output pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_argext_wire_decode(
    src: *const u8,
    cmp_type_out: *mut u32,
    val_type_out: *mut u32,
    collation_out: *mut u32,
    has_out: *mut bool,
    val_null_out: *mut bool,
) -> bool {
    // SAFETY: caller provides at least `ARGEXT_WIRE_HDR_BYTES` readable bytes.
    let sl = unsafe { opt_slice(src, ARGEXT_WIRE_HDR_BYTES) };
    let Some(h) = argext_wire_decode(sl) else {
        return false;
    };
    // SAFETY: caller provides writable output pointers.
    unsafe {
        if !cmp_type_out.is_null() {
            *cmp_type_out = h.cmp_type;
        }
        if !val_type_out.is_null() {
            *val_type_out = h.val_type;
        }
        if !collation_out.is_null() {
            *collation_out = h.collation;
        }
        if !has_out.is_null() {
            *has_out = h.has;
        }
        if !val_null_out.is_null() {
            *val_null_out = h.val_null;
        }
    }
    true
}

/// Classifies an `Aggref` function name into `SIFT_ARG_MAX`, `SIFT_ARG_MIN`, or `-1`.
///
/// # Safety
/// `name` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_argext_aggref_dir(
    name: *const c_char,
    in_sift_ns: bool,
    has_distinct: bool,
    has_order: bool,
    is_normal_kind: bool,
    is_variadic: bool,
) -> c_int {
    if name.is_null() {
        return -1;
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    argext_aggref_dir(
        bytes,
        in_sift_ns,
        has_distinct,
        has_order,
        is_normal_kind,
        is_variadic,
    )
}
