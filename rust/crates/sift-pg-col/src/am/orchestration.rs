use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int};
use sift_col_am::am_orch::{
    RelAttLeafOutcome, bpchar_pad_spaces, bpchar_trimmed_len, classify_parent_resolve_err,
    conn_cand_wants_service_major, conn_rk_is_auto_or_off, evaluate_rel_att_leaves,
    expand_key_order_offsets, is_scope_journal_opts, key_cut_is_auto, key_order_is_auto,
    key_order_is_auto_pending, paths_is_unresolved, rekey_hash_matches_any, sqlstate_for_tag,
    track_ctid_for_row_key, track_is_xact_end_event,
};
#[inline]
unsafe fn cstr_or_empty<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}
pub extern "C" fn sift_rs_col_sqlstate_for_tag(tag: c_int) -> c_int {
    sqlstate_for_tag(tag)
}
pub unsafe fn sift_rs_col_paths_unresolved(opt: *const c_char) -> bool {
    paths_is_unresolved(unsafe { cstr_or_empty(opt) })
}
pub unsafe fn sift_rs_col_track_ctid(tracks_addresses: bool, rk: *const c_char) -> bool {
    track_ctid_for_row_key(tracks_addresses, unsafe { cstr_or_empty(rk) })
}
pub unsafe fn sift_rs_col_key_order_auto(opt: *const c_char) -> bool {
    key_order_is_auto(unsafe { cstr_or_empty(opt) })
}
pub unsafe fn sift_rs_col_key_order_auto_pending(opt: *const c_char) -> bool {
    key_order_is_auto_pending(unsafe { cstr_or_empty(opt) })
}
pub unsafe fn sift_rs_col_is_scope_journal(rk: *const c_char, conn: *const c_char) -> bool {
    unsafe { is_scope_journal_opts(cstr_or_empty(rk), cstr_or_empty(conn)) }
}
pub unsafe fn sift_rs_col_key_cut_auto(
    key_cut_off: c_int,
    ko_key_off: c_int,
    key_cut_str: *const c_char,
) -> bool {
    let s = if key_cut_str.is_null() {
        None
    } else {
        Some(unsafe { cstr_or_empty(key_cut_str) })
    };
    key_cut_is_auto(key_cut_off, ko_key_off, s)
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
#[derive(Debug)]
pub struct SiftRsColEvalAttLeavesArgs {
    pub is_json: bool,
    pub k: c_int,
    pub infer_paths: bool,
    pub paths_unresolved: bool,
    pub cur_n: c_int,
    pub max_leaves: c_int,
    pub has_droppable_present: bool,
    pub final_k_out: *mut c_int,
    pub paths_pending_out: *mut bool,
    pub dropped_out: *mut bool,
}
pub unsafe fn sift_rs_col_eval_att_leaves(
    SiftRsColEvalAttLeavesArgs {
        is_json,
        k,
        infer_paths,
        paths_unresolved,
        cur_n,
        max_leaves,
        has_droppable_present,
        final_k_out,
        paths_pending_out,
        dropped_out,
    }: SiftRsColEvalAttLeavesArgs,
) -> c_int {
    unsafe {
        match evaluate_rel_att_leaves(
            is_json,
            k,
            infer_paths,
            paths_unresolved,
            cur_n,
            max_leaves,
            has_droppable_present,
        ) {
            RelAttLeafOutcome::Ok {
                final_k,
                paths_pending,
                dropped_present,
            } => {
                {
                    if let Some(o) = final_k_out.as_mut() {
                        *o = final_k;
                    }
                    if let Some(o) = paths_pending_out.as_mut() {
                        *o = paths_pending;
                    }
                    if let Some(o) = dropped_out.as_mut() {
                        *o = dropped_present;
                    }
                }
                0
            }
            RelAttLeafOutcome::NeedJsonbPaths => 1,
            RelAttLeafOutcome::TooManyCols { total } => {
                if let Some(o) = final_k_out.as_mut() {
                    *o = total;
                }
                2
            }
        }
    }
}
pub fn sift_rs_col_rekey_matches_any(h0: u32, h1: u32, h2: u32, stored: u32) -> bool {
    rekey_hash_matches_any([h0, h1, h2], stored)
}
pub unsafe fn sift_rs_col_bpchar_trimmed_len(s: *const c_char, len: c_int) -> c_int {
    let bytes = unsafe { opt_slice(s.cast::<u8>(), len.max(0) as usize) };
    bpchar_trimmed_len(bytes) as i32
}
pub fn sift_rs_col_bpchar_pad_spaces(typmod: i32, mb_len: c_int) -> c_int {
    bpchar_pad_spaces(typmod, mb_len) as i32
}
pub unsafe fn sift_rs_col_conn_rk_auto_or_off(rk: *const c_char) -> bool {
    conn_rk_is_auto_or_off(unsafe { cstr_or_empty(rk) })
}
pub unsafe fn sift_rs_col_conn_cand_wants_major(
    auto_or_off: bool,
    f2_uninspected_ok: bool,
    rk: *const c_char,
    covers_key_col: bool,
    tracks_key: bool,
) -> bool {
    conn_cand_wants_service_major(
        auto_or_off,
        f2_uninspected_ok,
        unsafe { cstr_or_empty(rk) },
        covers_key_col,
        tracks_key,
    )
}
pub fn sift_rs_col_conn_parent_err(
    fk_found_and_indexed: bool,
    fk_is_int: bool,
    is_self_ref: bool,
    parent_is_plain_heap: bool,
    parent_key_found: bool,
) -> c_int {
    classify_parent_resolve_err(
        fk_found_and_indexed,
        fk_is_int,
        is_self_ref,
        parent_is_plain_heap,
        parent_key_found,
    )
}
pub extern "C" fn sift_rs_col_track_is_xact_end(ev: c_int) -> bool {
    track_is_xact_end_event(ev)
}
