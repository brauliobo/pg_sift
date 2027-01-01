use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use sift_col_am::am_orch::{
    bpchar_pad_spaces, classify_parent_resolve_err, expand_key_order_offsets, is_scope_journal_opts,
    rekey_hash_matches_any, sqlstate_for_tag, track_ctid_for_row_key, track_is_xact_end_event,
};
use sift_pg_base::guard::cstr_or_empty;
pub extern "C" fn sift_rs_col_sqlstate_for_tag(tag: c_int) -> c_int {
    sqlstate_for_tag(tag)
}
pub unsafe fn sift_rs_col_track_ctid(tracks_addresses: bool, rk: *const c_char) -> bool {
    track_ctid_for_row_key(tracks_addresses, unsafe { cstr_or_empty(rk) })
}
pub unsafe fn sift_rs_col_is_scope_journal(rk: *const c_char, conn: *const c_char) -> bool {
    unsafe { is_scope_journal_opts(cstr_or_empty(rk), cstr_or_empty(conn)) }
}
pub unsafe extern "C" fn sift_rs_col_expand_ko_offsets(
    ko_names: *const c_int,
    n: c_int,
    autochosen: bool,
    lead_out: *mut c_int,
    last_out: *mut c_int,
    group_out: *mut c_int,
    key_out: *mut c_int,
) {
    unsafe {
        let sl = opt_slice(ko_names, n.max(0) as usize);
        let (lead, last, grp, key) = expand_key_order_offsets(sl, autochosen);
        if let Some(o) = lead_out.as_mut() {
            *o = lead;
        }
        if let Some(o) = last_out.as_mut() {
            *o = last;
        }
        if let Some(o) = group_out.as_mut() {
            *o = grp;
        }
        if let Some(o) = key_out.as_mut() {
            *o = key;
        }
    }
}
pub fn sift_rs_col_rekey_matches_any(h0: u32, h1: u32, h2: u32, stored: u32) -> bool {
    rekey_hash_matches_any([h0, h1, h2], stored)
}
pub fn sift_rs_col_bpchar_pad_spaces(typmod: i32, mb_len: c_int) -> c_int {
    bpchar_pad_spaces(typmod, mb_len) as i32
}
pub fn sift_rs_col_conn_parent_err(
    fk_found_and_indexed: bool,
    fk_is_int: bool,
    is_self_ref: bool,
    parent_is_plain_heap: bool,
    parent_key_found: bool,
) -> c_int {
    classify_parent_resolve_err(fk_found_and_indexed, fk_is_int, is_self_ref, parent_is_plain_heap, parent_key_found)
}
pub extern "C" fn sift_rs_col_track_is_xact_end(ev: c_int) -> bool {
    track_is_xact_end_event(ev)
}
