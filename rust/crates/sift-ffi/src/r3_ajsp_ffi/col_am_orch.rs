//! Thin C-ABI exports backing `src/col/am/{meta_pg*,router_pg*,pg_bridge,tbc_host}.c`
//! via `#![forbid(unsafe_code)]` `sift-col-am::am_orch`.

use core::ffi::{CStr, c_char, c_int};

use sift_col_am::am_orch::{
    RelAttLeafOutcome, att_array_lane_mode, bpchar_pad_spaces, bpchar_trimmed_len,
    chain_root_memo_hit, classify_parent_resolve_err, conn_cand_wants_service_major,
    conn_rk_is_auto_or_off, evaluate_rel_att_leaves, expand_key_order_offsets,
    is_scope_journal_opts, key_cut_is_auto, key_order_is_auto, key_order_is_auto_pending,
    paths_is_unresolved, rekey_hash_matches_any, resolve_sql_major, sqlstate_for_tag,
    track_ctid_for_row_key, track_is_xact_end_event,
};

use crate::guard::opt_slice;

#[inline]
unsafe fn cstr_or_empty<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_sqlstate_for_tag(tag: c_int) -> c_int {
    sqlstate_for_tag(tag)
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_paths_unresolved(opt: *const c_char) -> bool {
    // SAFETY: reads C string.
    paths_is_unresolved(unsafe { cstr_or_empty(opt) })
}

/// # Safety
/// `rk` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_track_ctid(tracks_addresses: bool, rk: *const c_char) -> bool {
    // SAFETY: reads C string.
    track_ctid_for_row_key(tracks_addresses, unsafe { cstr_or_empty(rk) })
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_order_auto(opt: *const c_char) -> bool {
    // SAFETY: reads C string.
    key_order_is_auto(unsafe { cstr_or_empty(opt) })
}

/// # Safety
/// `opt` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_order_auto_pending(opt: *const c_char) -> bool {
    // SAFETY: reads C string.
    key_order_is_auto_pending(unsafe { cstr_or_empty(opt) })
}

/// # Safety
/// `rk` and `conn` must be null or valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_is_scope_journal(
    rk: *const c_char,
    conn: *const c_char,
) -> bool {
    // SAFETY: reads C strings.
    is_scope_journal_opts(unsafe { cstr_or_empty(rk) }, unsafe { cstr_or_empty(conn) })
}

/// # Safety
/// `key_cut_str` may be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_key_cut_auto(
    key_cut_off: c_int,
    ko_key_off: c_int,
    key_cut_str: *const c_char,
) -> bool {
    let s = if key_cut_str.is_null() {
        None
    } else {
        // SAFETY: `key_cut_str` is non-null NUL-terminated string.
        Some(unsafe { cstr_or_empty(key_cut_str) })
    };
    key_cut_is_auto(key_cut_off, ko_key_off, s)
}

/// # Safety
/// `ko_names` holds `n` ints; output pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_expand_ko_offsets(
    ko_names: *const c_int,
    n: c_int,
    autochosen: bool,
    lead_out: *mut c_int,
    last_out: *mut c_int,
    group_out: *mut c_int,
    key_out: *mut c_int,
) {
    // SAFETY: `ko_names` holds `n` readable elements.
    let sl = unsafe { opt_slice(ko_names, n.max(0) as usize) };
    let (lead, last, grp, key) = expand_key_order_offsets(sl, autochosen);
    // SAFETY: output pointers are valid stack pointers from C caller.
    unsafe {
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_att_arr_mode(
    array_lengths_opt: c_int,
    kshred: c_int,
    keeps_image: bool,
) -> c_int {
    att_array_lane_mode(array_lengths_opt, kshred, keeps_image)
}

/// Evaluates attribute leaf count & limits: returns `0`=ok, `1`=need jsonb paths, `2`=too many cols.
///
/// # Safety
/// Output pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_col_eval_att_leaves(
    is_json: bool,
    k: c_int,
    infer_paths: bool,
    paths_unresolved: bool,
    cur_n: c_int,
    max_leaves: c_int,
    has_droppable_present: bool,
    final_k_out: *mut c_int,
    paths_pending_out: *mut bool,
    dropped_out: *mut bool,
) -> c_int {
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
            // SAFETY: writes outputs when non-null.
            unsafe {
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
            // SAFETY: writes total into `final_k_out`.
            if let Some(o) = unsafe { final_k_out.as_mut() } {
                *o = total;
            }
            2
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_rekey_matches_any(h0: u32, h1: u32, h2: u32, stored: u32) -> bool {
    rekey_hash_matches_any([h0, h1, h2], stored)
}

/// # Safety
/// `s` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_bpchar_trimmed_len(s: *const c_char, len: c_int) -> c_int {
    // SAFETY: `s` holds `len` bytes.
    let bytes = unsafe { opt_slice(s.cast::<u8>(), len.max(0) as usize) };
    bpchar_trimmed_len(bytes) as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_bpchar_pad_spaces(typmod: i32, mb_len: c_int) -> c_int {
    bpchar_pad_spaces(typmod, mb_len) as c_int
}

/// # Safety
/// `rk` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_conn_rk_auto_or_off(rk: *const c_char) -> bool {
    // SAFETY: reads C string.
    conn_rk_is_auto_or_off(unsafe { cstr_or_empty(rk) })
}

/// # Safety
/// `rk` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_conn_cand_wants_major(
    auto_or_off: bool,
    f2_uninspected_ok: bool,
    rk: *const c_char,
    covers_key_col: bool,
    tracks_key: bool,
) -> bool {
    // SAFETY: reads C string.
    conn_cand_wants_service_major(
        auto_or_off,
        f2_uninspected_ok,
        unsafe { cstr_or_empty(rk) },
        covers_key_col,
        tracks_key,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_conn_parent_err(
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

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_sql_resolve_major(
    is_derived: bool,
    index_major: u16,
    table_major: u16,
    f1_major: u16,
    f2_major: u16,
) -> u16 {
    resolve_sql_major(is_derived, index_major, table_major, f1_major, f2_major)
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn sift_rs_col_chain_root_hit(
    roots_read: bool,
    memo_rel: u32,
    rel: u32,
    memo_relnum: u32,
    relnum: u32,
    memo_blk: u32,
    blk: u32,
    memo_cid: u32,
    cid: u32,
) -> bool {
    chain_root_memo_hit(
        roots_read,
        memo_rel,
        rel,
        memo_relnum,
        relnum,
        memo_blk,
        blk,
        memo_cid,
        cid,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_col_track_is_xact_end(ev: c_int) -> bool {
    track_is_xact_end_event(ev)
}
