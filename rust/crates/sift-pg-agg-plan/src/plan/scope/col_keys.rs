use core::ffi::c_char;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs::sift_test_member_hash_bits;
use sift_scope_plan::agg2_keys::{keymap_column_refusal, keymap_type, member_hash_bytes, scope_word_type};
pub extern "C" fn sift_keymap_type(typid: u32) -> bool {
    keymap_type(typid)
}
pub extern "C" fn sift_scope_word_type(typid: u32) -> bool {
    scope_word_type(typid)
}
pub unsafe extern "C" fn sift_member_hash_bytes(s: *const c_char, len: u32) -> u64 {
    let bytes =
        if len == 0 || s.is_null() { &[] } else { unsafe { crate::guard::opt_slice(s.cast::<u8>(), len as usize) } };
    hash_member(bytes)
}
pub(super) fn hash_member(bytes: &[u8]) -> u64 {
    #[cfg(feature = "testing")]
    let bits = sift_test_member_hash_bits.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let bits = 0;
    member_hash_bytes(bytes, bits)
}
pub fn sift_rs_keymap_column_refusal(
    typid: u32,
    is_domain: bool,
    is_citext: bool,
    nondet_collation: bool,
) -> *const c_char {
    match keymap_column_refusal(typid, is_domain, is_citext, nondet_collation) {
        None => ptr::null(),
        Some(msg) => {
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
