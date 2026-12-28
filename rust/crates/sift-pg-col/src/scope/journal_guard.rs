use core::ffi::c_int;
use sift_scope_plan::scan_routing::hop_journal_attrs;
pub fn sift_rs_scope_hop_attrs(
    hop: c_int,
    a: i16,
    b: i16,
    member_out: &mut i16,
    scope_key_out: &mut i16,
) {
    let (m, k) = hop_journal_attrs(hop, a, b);
    *member_out = m;
    *scope_key_out = k;
}
