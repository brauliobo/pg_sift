//! Thin C-ABI FFI shims for `src/bm25/blob.c` (term blob encoder, size bound,
//! exhaustive checker for LIST and GROUPED blobs, and basic blob/width/tf helpers),
//! backed by `#![forbid(unsafe_code)]` `sift_bm25::bitmap`.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;

use sift_bm25::bitmap::{
    BlobKind, EncodeOpts, check_blob_cstr, encode_blob, encode_blob_size, tf_quant, w_for,
};

use super::chunk::ctype_from_c;
use super::{SIFT_GROUPED, SIFT_LIST, SiftEncOpts, get_varint_padded, ld32};

#[inline]
const fn encode_opts_from_c(opts: SiftEncOpts) -> EncodeOpts {
    let kind = match opts.kind {
        SIFT_LIST => Some(BlobKind::List),
        SIFT_GROUPED => Some(BlobKind::Grouped),
        _ => None,
    };
    EncodeOpts {
        kind,
        ctype: ctype_from_c(opts.ctype),
        bias: opts.bias,
        store_tf: opts.tf != 0,
        poff64: opts.poff64 != 0,
    }
}

/// Computes the offset-bitmap width in bytes for `maxoff`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_w_for(maxoff: u32) -> u32 {
    w_for(maxoff) as u32
}

/// Saturating 4-bit TF quantization (`1..=15`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_tf_quant(tf: u32) -> u32 {
    u32::from(tf_quant(tf.min(255) as u8))
}

/// Returns the blob kind nibble (`SIFT_LIST` or `SIFT_GROUPED`).
///
/// # Safety
/// `blob` must point to at least 1 readable byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blob_kind(blob: *const u8) -> c_int {
    // SAFETY: caller guarantees `blob` is readable.
    c_int::from(unsafe { *blob } & 0x0f)
}

/// Returns the posting count stored in `blob`, writing a static error string to
/// `*err_out` if a LIST varint exceeds 56 bits.
///
/// # Safety
/// `blob` must point to a valid padded blob; `err_out` must be writable.
pub unsafe extern "C" fn sift_rs_blob_n(blob: *const u8, err_out: *mut *const c_char) -> u32 {
    // SAFETY: `err_out` is writable.
    unsafe { *err_out = ptr::null() };
    // SAFETY: caller guarantees `blob` is readable.
    if unsafe { sift_blob_kind(blob) } == SIFT_GROUPED {
        // SAFETY: GROUPED header has count at bytes 4..8.
        return unsafe { ld32(blob.add(4)) };
    }
    // SAFETY: LIST count varint starts at byte 2 and blob is padded with zeros.
    match unsafe { get_varint_padded(blob.add(2)) } {
        Ok((n, _)) => n as u32,
        Err(msg) => {
            // SAFETY: `err_out` is writable.
            unsafe { *err_out = msg };
            0
        }
    }
}

/// Conservative upper bound on the encoded byte size of `n` postings.
#[unsafe(no_mangle)]
pub extern "C" fn sift_encode_bound(n: u32) -> usize {
    40 + (n as usize) * 112
}

/// Exhaustively validates `blob[..len]`, returning NULL if valid or a static C error string.
///
/// # Safety
/// `blob` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_blob_check(blob: *const u8, len: usize) -> *const c_char {
    // SAFETY: caller guarantees `blob[..len]` is readable when non-null.
    let data = unsafe { crate::guard::opt_slice(blob, len) };
    check_blob_cstr(data).map_or(ptr::null(), |m| m.as_ptr())
}

/// Encodes `n` sorted unique tids (plus optional `tf` and `ub`) into `out` (or returns exact size if `out` is null).
///
/// # Safety
/// `t` must have `n` readable tids; `tf`/`ub`/`o`/`out` must be null or valid for `n` items / required size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_encode(
    t: *const u64,
    tf: *const u8,
    ub: *const u8,
    n: u32,
    o: *const SiftEncOpts,
    out: *mut u8,
) -> usize {
    let opts = if o.is_null() {
        SiftEncOpts::default()
    } else {
        // SAFETY: `o` is non-null and points to a valid `SiftEncOpts`.
        unsafe { *o }
    };
    let enc_opts = encode_opts_from_c(opts);
    let nu = n as usize;
    // SAFETY: caller guarantees `t[..nu]` is readable.
    let tids = unsafe { crate::guard::opt_slice(t, nu) };
    let tf_slice = if tf.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `tf[..nu]` is readable when non-null.
        Some(unsafe { slice::from_raw_parts(tf, nu) })
    };
    if out.is_null() {
        return encode_blob_size(tids, tf_slice, &enc_opts);
    }
    let ub_slice = if ub.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `ub[..nu]` is readable when non-null.
        Some(unsafe { slice::from_raw_parts(ub, nu) })
    };
    let encoded = encode_blob(tids, tf_slice, ub_slice, &enc_opts);
    // SAFETY: caller guarantees `out` has room for `encoded.len()` bytes.
    unsafe { slice::from_raw_parts_mut(out, encoded.len()) }.copy_from_slice(&encoded);
    encoded.len()
}

/// Encodes `t[..n]` as a LIST blob.
///
/// # Safety
/// `t` must have `n` readable tids; `out` must be null or have sufficient capacity.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keylist_encode(t: *const u64, n: u32, out: *mut u8) -> usize {
    let o = SiftEncOpts {
        kind: SIFT_LIST,
        ..SiftEncOpts::default()
    };
    // SAFETY: forwarded to `sift_encode` with valid arguments.
    unsafe { sift_encode(t, ptr::null(), ptr::null(), n, &o, out) }
}
