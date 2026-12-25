//! Live C-ABI exports for `src/col/scope/keys.c` (517 LOC), backed by `sift_scope_plan::agg2_keys`.

use core::ffi::c_char;
use core::ptr;
use core::slice;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicI32, Ordering};

use sift_scope_plan::agg2_keys::{
    keymap_column_refusal, keymap_same_kind, keymap_type, member_hash_bytes, scope_word_type,
};

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_member_hash_bits: AtomicI32 = AtomicI32::new(0);

/// Checks if `typid` is a key-store-managed scope key type (`sift_keymap_type`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_keymap_type(typid: u32) -> bool {
    keymap_type(typid)
}

/// Checks if two scope key types have the same byte-equality kind (`sift_keymap_same_kind`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_keymap_same_kind(a: u32, b: u32) -> bool {
    keymap_same_kind(a, b)
}

/// Checks if `typid` values are their own 64-bit word codes (`sift_scope_word_type`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_scope_word_type(typid: u32) -> bool {
    scope_word_type(typid)
}

/// Computes the 64-bit FNV-1a member hash of raw bytes (`sift_member_hash_bytes`).
///
/// # Safety
/// `s` must point to at least `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_member_hash_bytes(s: *const c_char, len: u32) -> u64 {
    let bytes = if len == 0 || s.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `s` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) }
    };
    #[cfg(feature = "testing")]
    let bits = sift_test_member_hash_bits.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let bits = 0;
    member_hash_bytes(bytes, bits)
}

/// Evaluates scope column refusal message from catalog properties (`sift_rs_keymap_column_refusal`).
pub fn sift_rs_keymap_column_refusal(
    typid: u32,
    is_domain: bool,
    is_citext: bool,
    nondet_collation: bool,
) -> *const c_char {
    match keymap_column_refusal(typid, is_domain, is_citext, nondet_collation) {
        None => ptr::null(),
        Some(msg) => {
            // Return static NUL-terminated C strings matching `col/scope/keys.c` verbatim.
            if msg.starts_with("is a char(n)") {
                c"is a char(n) column, whose values are equal when they differ in blank padding: declare it text or varchar".as_ptr()
            } else if msg.starts_with("is a domain") {
                c"is a domain: declare the column with its base type, an integer, text, varchar or uuid".as_ptr()
            } else if msg.starts_with("is a citext") {
                c"is a citext column, whose values are equal when they differ in case: declare it text with a deterministic collation".as_ptr()
            } else if msg.starts_with("is not an integer") {
                c"is not an integer, text, varchar or uuid column".as_ptr()
            } else {
                c"has a nondeterministic collation, whose equal values may differ in their bytes: use a deterministic one (COLLATE \"C\")".as_ptr()
            }
        }
    }
}
