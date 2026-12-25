//! Live C-ABI cutover for `src/col/scope/guard.c` (214 LOC) journal ranking & hop selection.

use core::ffi::c_int;

use sift_scope_plan::r3_runtime::{hop_journal_attrs, journal_rank_score};

/// Computes journal rank score (`2` = tagged by scope key, `1` = untagged, `0` = other tag).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_scope_journal_rank(tag_att: i16, scope_key_att: i16) -> c_int {
    journal_rank_score(tag_att, scope_key_att)
}

/// Resolves `(member_att, scope_key_att)` for a scope hop (`col/scope/guard.c::sift_scope_hop_journal`).
///
/// # Safety
/// `member_out` and `scope_key_out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_hop_attrs(
    hop: c_int,
    a: i16,
    b: i16,
    member_out: *mut i16,
    scope_key_out: *mut i16,
) {
    let (m, k) = hop_journal_attrs(hop, a, b);
    // SAFETY: out pointers are writable.
    unsafe {
        *member_out = m;
        *scope_key_out = k;
    }
}
