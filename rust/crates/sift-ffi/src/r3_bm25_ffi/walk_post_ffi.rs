//! Portable C-ABI shims for `src/bm25/bridge/walk.c` and `src/bm25/bridge/posting.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_bm25::{walk_verify,posting::tf_ops}`.

use core::ffi::c_int;

use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::posting::postw_logic::CGroupScore;
use sift_bm25::posting::tf_ops::{
    post_blob_len, post_bmw128_ub_params, post_bounds_span_plan, post_count_blkbound_rows,
    post_cursor_buf_size, post_stream_preferred, post_validate_inline,
};
use sift_bm25::walk_verify::{
    CPartStats, verify_group_bounds, verify_live_legacy, verify_pos_record_meta,
    walk_finalize_parts,
};

use crate::guard::opt_slice;

/* ---- bm25/bridge/walk.c ---- */

/// Validates legacy liveness bytes (`verify_live`); returns `0` = ok, `1..3` = corrupt reason.
///
/// # Safety
/// `dirty_bytes[..dirty_len]` and `live_bytes[..live_len]` readable; `live_out` writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_walk_verify_live_legacy(
    nsb: u32,
    live_npages: u32,
    ndocs: u64,
    lh_nsb: u32,
    lh_ndead: u32,
    dirty_bytes: *const u8,
    dirty_len: usize,
    live_bytes: *const u8,
    live_len: usize,
    dirty_flag: bool,
    live_out: *mut u64,
) -> c_int {
    // SAFETY: caller provides readable byte slices.
    let (db, lb) = unsafe {
        (
            opt_slice(dirty_bytes, dirty_len),
            opt_slice(live_bytes, live_len),
        )
    };
    let res = verify_live_legacy(
        nsb,
        live_npages,
        ndocs,
        lh_nsb,
        lh_ndead,
        db,
        lb,
        dirty_flag,
    );
    if live_bytes.is_null() {
        return match res {
            Err((1, _)) => 1,
            _ => 0,
        };
    }
    match res {
        Ok(()) => 0,
        Err((code, live)) => {
            if !live_out.is_null() {
                // SAFETY: `live_out` is verified non-null.
                unsafe { *live_out = live };
            }
            code
        }
    }
}

pub extern "C" fn sift_rs_walk_verify_pos_record(
    ckpt: bool,
    tf: u8,
    dl: u16,
    cnt: u32,
    last: u32,
    stops: bool,
) -> bool {
    verify_pos_record_meta(ckpt, tf, dl, cnt, last, stops)
}

/// Verifies every posting's upper bound in a non-field group (`walk_term`).
///
/// # Safety
/// `tids[..k]`, `tfs[..k]`, `dls[..k]`, `blk_bound[..16]` readable; out pointers writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_walk_verify_group_bounds(
    k1: f32,
    b: f32,
    avgdl: f32,
    tids: *const u64,
    tfs: *const u8,
    dls: *const u16,
    k: u32,
    max_bound: u8,
    grp_bound: u8,
    blk_bound: *const u8,
    bad_idx_out: *mut u32,
    bad_ub_out: *mut u8,
) -> bool {
    let ku = k as usize;
    let mut blks = [0u8; SIFT_BLKS_PER_SB];
    // SAFETY: caller provides `ku` readable elements and 16 `blk_bound` bytes.
    let res = unsafe {
        blks.copy_from_slice(opt_slice(blk_bound, SIFT_BLKS_PER_SB));
        verify_group_bounds(
            k1,
            b,
            avgdl,
            opt_slice(tids, ku),
            opt_slice(tfs, ku),
            opt_slice(dls, ku),
            max_bound,
            grp_bound,
            &blks,
        )
    };
    match res {
        Ok(()) => true,
        Err((idx, ub)) => {
            // SAFETY: out pointers are writable when non-null.
            unsafe {
                if !bad_idx_out.is_null() {
                    *bad_idx_out = idx as u32;
                }
                if !bad_ub_out.is_null() {
                    *bad_ub_out = ub;
                }
            }
            false
        }
    }
}

/// Finalizes `SiftPartStats` docmap/dict breakdowns (`sift_seg_walk`).
///
/// # Safety
/// `ps` must be valid and writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_walk_finalize_parts(
    ps: *mut CPartStats,
    docmap_off: u64,
    docmap_len: u64,
    dm_dir_off: u64,
    dm_recs_end: u64,
    dict_len: u64,
    dictidx_len: u64,
    dictroot_n: u64,
    fst_bytes: u64,
) {
    // SAFETY: caller guarantees valid `ps`.
    if let Some(p) = unsafe { ps.as_mut() } {
        walk_finalize_parts(
            p,
            docmap_off,
            docmap_len,
            dm_dir_off,
            dm_recs_end,
            dict_len,
            dictidx_len,
            dictroot_n,
            fst_bytes,
        );
    }
}

/* ---- bm25/bridge/posting.c ---- */

/// # Safety
/// `out` must be writable when returning `true`.
pub unsafe extern "C" fn sift_rs_post_blob_len(
    flags: u8,
    post_len: u64,
    pos_len: u64,
    out: *mut u64,
) -> bool {
    let Some(len) = post_blob_len(flags, post_len, pos_len) else {
        return false;
    };
    if !out.is_null() {
        // SAFETY: `out` is verified non-null.
        unsafe { *out = len };
    }
    true
}

pub extern "C" fn sift_rs_post_stream_preferred(
    flags: u8,
    df: u32,
    blob_len: usize,
    blob_keep_min: usize,
    can_keep: bool,
) -> bool {
    post_stream_preferred(flags, df, blob_len, blob_keep_min, can_keep)
}

pub extern "C" fn sift_rs_post_cursor_buf_size(flags: u8, df: u32) -> usize {
    post_cursor_buf_size(flags, df)
}

/// # Safety
/// `inline_keys[..df]` must be readable when `df <= 2`.
pub unsafe extern "C" fn sift_rs_post_validate_inline(
    flags: u8,
    df: u32,
    inline_keys: *const u64,
) -> bool {
    // SAFETY: caller provides at least `min(df, 2)` inline keys.
    let keys = unsafe { opt_slice(inline_keys, (df as usize).min(2)) };
    post_validate_inline(flags, df, keys)
}

/// # Safety
/// `gs[..ng]` must be readable when non-null.
pub unsafe extern "C" fn sift_rs_post_count_blkbound(gs: *const CGroupScore, ng: u32) -> u32 {
    // SAFETY: caller provides `ng` `SiftGroupScore` entries when non-null.
    let slice = unsafe { opt_slice(gs, ng as usize) };
    post_count_blkbound_rows(slice)
}

/// # Safety
/// Output pointers must be writable when returning `true`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_post_bmw128_ub_params(
    rank_lo: u32,
    rank_hi: u32,
    df: u32,
    nbmw: u32,
    k1: f32,
    b: f32,
    avgdl: f32,
    blo_out: *mut u32,
    cnt_out: *mut u32,
    k1_1mb_out: *mut f32,
    k1_b_inv_out: *mut f32,
) -> bool {
    let Some((blo, cnt, k1_1mb, k1_b_inv)) =
        post_bmw128_ub_params(rank_lo, rank_hi, df, nbmw, k1, b, avgdl)
    else {
        return false;
    };
    // SAFETY: output pointers are writable per caller contract.
    unsafe {
        if !blo_out.is_null() {
            *blo_out = blo;
        }
        if !cnt_out.is_null() {
            *cnt_out = cnt;
        }
        if !k1_1mb_out.is_null() {
            *k1_1mb_out = k1_1mb;
        }
        if !k1_b_inv_out.is_null() {
            *k1_b_inv_out = k1_b_inv;
        }
    }
    true
}

/// # Safety
/// `count_out` must be writable.
pub unsafe extern "C" fn sift_rs_post_bounds_span_plan(
    has_blob: bool,
    df: u32,
    lo: u32,
    hi: u32,
    count_out: *mut usize,
) -> c_int {
    let (mode, cnt) = post_bounds_span_plan(has_blob, df, lo, hi);
    if !count_out.is_null() {
        // SAFETY: `count_out` is verified non-null.
        unsafe { *count_out = cnt };
    }
    mode
}
