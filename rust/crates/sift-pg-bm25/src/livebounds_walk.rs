//! Thin C-ABI FFI shims for `src/bm25/bridge/{walk.c,livebounds_fielddl.c}`,
//! delegating all algorithms to `#![forbid(unsafe_code)]` `sift_bm25::walk_verify`.

use core::ffi::c_int;
use core::slice;

use sift_bm25::walk_verify::{
    CDfClassStats, CLive2BoundEntry, CPartStats, account_df_class, df_class, doc_rank,
    sb_dirty_blocks, verify_live2_bounds, verify_live2_page, walk_account_term, walk_check_dl_row,
    walk_check_tids, walk_term_prefix,
};

use super::SiftTermInfo;
use crate::guard::opt_slice;

/// C-ABI aliases matching C struct names.
pub type SiftLive2BoundEntry = CLive2BoundEntry;
pub type SiftPartStats = CPartStats;
pub type SiftDfClassStats = CDfClassStats;

/// # Safety
/// `om` must point to 8 readable `u64` words; `0 <= off < 512`.
pub unsafe extern "C" fn sift_rs_doc_rank(
    rank_base: u64,
    before_page: u32,
    om: *const u64,
    off: c_int,
) -> u64 {
    // SAFETY: `om` points to 8 readable `u64` words.
    let om_ref = unsafe { &*(om.cast::<[u64; 8]>()) };
    doc_rank(rank_base, before_page, om_ref, off as usize)
}

/// Returns the DF bucket index (`0..9`) for `df`.
pub extern "C" fn sift_rs_df_class(df: u32) -> c_int {
    df_class(df)
}

/// # Safety
/// `ps` and `info` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_walk_account_term(
    ps: *mut SiftPartStats,
    packed: bool,
    fmt64: bool,
    shared: c_int,
    len: c_int,
    info: *const SiftTermInfo,
    ng: u32,
    nrows: u32,
    fmt11_bytes: u64,
) {
    // SAFETY: `ps` and `info` are valid.
    let (ps_ref, inf) = unsafe { (&mut *ps, &*info) };
    walk_account_term(
        ps_ref,
        packed,
        fmt64,
        shared as usize,
        len as usize,
        inf.flags,
        inf.df,
        inf.nnib,
        inf.post_len,
        inf.codec_len,
        inf.pos_len,
        inf.inline_keys[0],
        inf.inline_keys[1],
        ng,
        nrows,
        fmt11_bytes,
    );
}

/// # Safety
/// `cls` and `info` must be valid.
pub unsafe extern "C" fn sift_rs_walk_account_df_class(
    cls: *mut SiftDfClassStats,
    n: u32,
    info: *const SiftTermInfo,
) {
    // SAFETY: `cls` and `info` are valid.
    let (c_ref, inf) = unsafe { (&mut *cls, &*info) };
    account_df_class(
        c_ref,
        n,
        inf.flags,
        inf.codec_len,
        inf.post_len,
        inf.pos_len,
    );
}

/// # Safety
/// `entries[..n]` must be readable; `out_reason` writable.
pub unsafe extern "C" fn sift_rs_verify_live2_bounds(
    entries: *const SiftLive2BoundEntry,
    n: u32,
    sb_lo: u32,
    sb_hi: u32,
    out_reason: *mut c_int,
) -> i64 {
    // SAFETY: `entries[..n]` is readable when non-null.
    let es = unsafe { opt_slice(entries, n as usize) };
    let (bad, reason) = verify_live2_bounds(es, sb_lo, sb_hi);
    if bad >= 0 && !out_reason.is_null() {
        // SAFETY: `out_reason` is writable.
        unsafe { *out_reason = reason };
    }
    bad
}

/// # Safety
/// `om[8]`, `row[..rowlen]`, and inout/out pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_walk_check_dl_row(
    om: *const u64,
    row: *const u16,
    rowlen: c_int,
    verify: bool,
    ndocs_io: *mut u64,
    sum_io: *mut u64,
    bad_off_out: *mut c_int,
    bad_dl_out: *mut u16,
) -> bool {
    // SAFETY: caller guarantees valid slices and pointers.
    let (om_ref, rs, nd, sm) = unsafe {
        (
            &*(om.cast::<[u64; 8]>()),
            opt_slice(row, rowlen.max(0) as usize),
            &mut *ndocs_io,
            &mut *sum_io,
        )
    };
    match walk_check_dl_row(om_ref, rs, verify, nd, sm) {
        Ok(()) => true,
        Err((o, dl)) => {
            // SAFETY: output pointers valid on error.
            unsafe {
                *bad_off_out = o as c_int;
                *bad_dl_out = dl;
            }
            false
        }
    }
}

/// # Safety
/// `om[8]`, `live_bytes[..rows_w]`, `dl[512]`, and inout/out pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_verify_live2_page(
    om: *const u64,
    live_bytes: *const u8,
    rows_w: usize,
    dl: *const u16,
    sbdead_io: *mut u64,
    dead_dl_io: *mut u64,
    bad_wd_out: *mut c_int,
) -> bool {
    // SAFETY: caller guarantees valid slices and pointers.
    let (om_ref, lb, dls, sd, ddl) = unsafe {
        (
            &*(om.cast::<[u64; 8]>()),
            opt_slice(live_bytes, rows_w),
            slice::from_raw_parts(dl, 512),
            &mut *sbdead_io,
            &mut *dead_dl_io,
        )
    };
    match verify_live2_page(om_ref, lb, dls, sd, ddl) {
        Ok(()) => true,
        Err(wd) => {
            // SAFETY: `bad_wd_out` is writable.
            unsafe { *bad_wd_out = wd as c_int };
            false
        }
    }
}

/// # Safety
/// `has_row[256]`, `maskidx[256]`, `om_all`, and `rows_off` must be valid.
pub unsafe extern "C" fn sift_rs_sb_dirty_blocks(
    has_row: *const bool,
    maskidx: *const u8,
    om_all: *const u64,
    om_words: usize,
    rows_off: *const u8,
    rows_bytes: usize,
    rows_w: usize,
) -> u32 {
    // SAFETY: caller guarantees valid slices of stated sizes.
    let (hr, mi, om, ro) = unsafe {
        (
            &*(has_row.cast::<[bool; 256]>()),
            &*(maskidx.cast::<[u8; 256]>()),
            opt_slice(om_all, om_words),
            opt_slice(rows_off, rows_bytes),
        )
    };
    sb_dirty_blocks(hr, mi, om, ro, rows_w)
}

/// # Safety
/// `prev` (when `prevlen >= 0`), `term[..len]`, and `shared_out` must be valid.
pub unsafe extern "C" fn sift_rs_walk_term_prefix(
    prev: *const u8,
    prevlen: c_int,
    term: *const u8,
    len: c_int,
    verify: bool,
    block_start: bool,
    shared_out: *mut c_int,
) -> bool {
    // SAFETY: `prev` covers `prevlen` bytes when `prevlen >= 0`; `term` covers `len` bytes.
    let (p_opt, t_slice) = unsafe {
        (
            if prevlen >= 0 {
                Some(opt_slice(prev, prevlen as usize))
            } else {
                None
            },
            opt_slice(term, len.max(0) as usize),
        )
    };
    match walk_term_prefix(p_opt, t_slice, verify, block_start) {
        Some(sh) => {
            // SAFETY: `shared_out` is writable.
            unsafe { *shared_out = sh as c_int };
            true
        }
        None => false,
    }
}

/// # Safety
/// `tids[..k]` and output pointers must be valid.
pub unsafe extern "C" fn sift_rs_walk_check_tids(
    tids: *const u64,
    k: u32,
    gid: u32,
    n_before: u32,
    prev: u64,
    bad_idx_out: *mut u32,
) -> c_int {
    // SAFETY: `tids[..k]` is readable.
    let ts = unsafe { opt_slice(tids, k as usize) };
    match walk_check_tids(ts, gid, n_before, prev) {
        Ok(()) => 0,
        Err((idx, reason)) => {
            // SAFETY: `bad_idx_out` is writable.
            unsafe { *bad_idx_out = idx as u32 };
            reason
        }
    }
}
