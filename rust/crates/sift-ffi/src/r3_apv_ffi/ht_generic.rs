//! Live C-ABI exports for `src/agg/ht/generic.h`, backed by safe `sift_ht::distinct::genkey::GenKeyTable`.

use core::ffi::c_void;

use sift_ht::distinct::genkey::GenKeyTable;

#[inline]
pub(crate) unsafe fn genkey_ref_inner<'a>(k: *const c_void) -> &'a GenKeyTable {
    // SAFETY: offset 0 of `RsGenKey` is a live `*mut GenKeyTable`.
    unsafe { &**k.cast::<*const GenKeyTable>() }
}

#[inline]
unsafe fn genkey_mut<'a>(k: *mut c_void) -> &'a mut GenKeyTable {
    // SAFETY: offset 0 of `RsGenKey` is a live `*mut GenKeyTable`.
    unsafe { &mut **k.cast::<*mut GenKeyTable>() }
}

/// Presizes the interner table (`sift_genkey_presize`).
///
/// # Safety
/// `k` must be a valid `SiftGenKey` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_presize(k: *mut c_void, n: u32) {
    // SAFETY: caller passes a valid `SiftGenKey`.
    unsafe { genkey_mut(k) }.presize(n);
}

/// Returns the datum stored for `code` (`sift_genkey_datum`).
///
/// # Safety
/// `k` must be a valid `SiftGenKey` pointer and `1 <= code <= count`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_datum(k: *const c_void, code: u32) -> usize {
    // SAFETY: caller passes valid `SiftGenKey` and in-range 1-based code.
    unsafe { genkey_ref_inner(k) }.datum(code)
}

/// Returns the hash stored for `code` (`sift_genkey_code_hash`).
///
/// # Safety
/// `k` must be a valid `SiftGenKey` pointer and `1 <= code <= count`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_code_hash(k: *const c_void, code: u32) -> u32 {
    // SAFETY: caller passes valid `SiftGenKey` and in-range 1-based code.
    unsafe { genkey_ref_inner(k) }.code_hash(code)
}

/// Returns total bytes held by the interner (`sift_genkey_bytes`).
///
/// # Safety
/// `k` must be a valid `SiftGenKey` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_genkey_bytes(k: *const c_void) -> u64 {
    // SAFETY: caller passes valid `SiftGenKey`.
    unsafe { genkey_ref_inner(k) }.bytes()
}
