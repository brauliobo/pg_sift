use core::ffi::c_char;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
#[cfg(feature = "testing")]
use sift_pg_col::test::gucs::sift_test_member_hash_bits;
use sift_scope_plan::agg2_keys::{keymap_type, member_hash_bytes, scope_word_type};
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
