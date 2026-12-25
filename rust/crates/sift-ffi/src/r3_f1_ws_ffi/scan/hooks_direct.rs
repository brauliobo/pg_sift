//! Direct Rust forwarding replacing former `scan/pg.c` 2-hop C↔Rust bounces.

use super::*;
use crate::r3_f1_bm_ffi::seg::hooks::seg_direct_status;

/// # Safety
/// Caller upholds `sift_rs_cseg_point_stream_next` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_stream_next_try(
    ps: *mut c_void,
    buf: *mut u64,
    max: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_point_stream_next`.
    unsafe {
        crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_stream_next(
            ps, buf, max, out, err,
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_stream_open` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_stream_open_try(
    seg: *mut c_void,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_point_stream_open`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_stream_open(
                seg.cast(),
                col,
                keys,
                nkeys,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_stream_open_places` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_stream_open_places_try(
    seg: *mut c_void,
    col: c_int,
    from: u32,
    to: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_point_stream_open_places`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_point_stream_open_places(
                seg.cast(),
                col,
                from,
                to,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_tids` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_tids_try(
    seg: *mut c_void,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    keep: *const u64,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_point_tids`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::points::sift_rs_cseg_point_tids(
                seg.cast(),
                col,
                keys,
                nkeys,
                keep,
                tids,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_point_rows` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_point_rows_try(
    seg: *mut c_void,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows: *mut *mut u32,
    nrows: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_point_rows`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::points::sift_rs_cseg_point_rows(
                seg.cast(),
                col,
                keys,
                nkeys,
                rows,
                nrows,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_places` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_places_try(
    seg: *mut c_void,
    col: c_int,
    op: c_int,
    val: *const SiftColValueC,
    from: *mut u32,
    to: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_places`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_cseg_dict_places(
                seg.cast(),
                col,
                op,
                val,
                from,
                to,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_codes` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_codes_try(
    seg: *mut c_void,
    col: c_int,
    from: u32,
    to: u32,
    keys: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_codes`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::points_stream::sift_rs_cseg_dict_codes(
                seg.cast(),
                col,
                from,
                to,
                keys,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_tids_group_range` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_tids_group_range_try(
    seg: *mut c_void,
    col: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_tids_group_range`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_tids_group_range(
                seg.cast(),
                col,
                lo,
                hi,
                limit,
                tids,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_tids_group` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_tids_group_try(
    seg: *mut c_void,
    col: c_int,
    gcol: c_int,
    group: i64,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_tids_group`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_tids_group(
                seg.cast(),
                col,
                gcol,
                group,
                lo,
                hi,
                limit,
                tids,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_tids_keys` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_tids_keys_try(
    seg: *mut c_void,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_tids_keys`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_scan::sift_rs_cseg_gorder_tids_keys(
                seg.cast(),
                col,
                set,
                nset,
                limit,
                tids,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_gorder_tids_groups` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_gorder_tids_groups_try(
    seg: *mut c_void,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_gorder_tids_groups`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::gorder_ffi::sift_rs_cseg_gorder_tids_groups(
                seg.cast(),
                col,
                set,
                nset,
                limit,
                tids,
                n,
                out,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_prune` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_prune_full_try(
    seg: *mut c_void,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    sets: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_prune`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::prune::sift_rs_cseg_prune(
                seg.cast(),
                col,
                t,
                keep,
                ulo,
                uhi,
                setcut,
                sets,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_prune_sets` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_prune_sets_try(
    seg: *mut c_void,
    col: c_int,
    t: *const SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_prune_sets`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::sets_ffi::sift_rs_cseg_prune_sets(
                seg.cast(),
                col,
                t,
                keep,
                ulo,
                uhi,
                setcut,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_unit_fill` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_unit_fill_try(
    seg: *mut c_void,
    u: u32,
    off: u32,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_unit_fill`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::seg_core_ffi::sift_rs_cseg_unit_fill(
                seg.cast(),
                u,
                off,
                len,
                err,
            ),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_try(
    seg: *mut c_void,
    col: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_ffi::sift_rs_cseg_dict(seg.cast(), col, out, err),
        )
    }
}
/// # Safety
/// Caller upholds `sift_rs_cseg_dict_search` pointer contracts.
#[inline]
pub unsafe fn r3_c_cseg_dict_search_try(
    seg: *mut c_void,
    col: c_int,
    op: c_int,
    out: *mut *mut SiftCDictC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards caller-validated pointers directly to Rust `sift_rs_cseg_dict_search`.
    unsafe {
        seg_direct_status(
            seg.cast(),
            crate::r3_f1_bm_ffi::seg::dict_search_ffi::sift_rs_cseg_dict_search(
                seg.cast(),
                col,
                op,
                out,
                err,
            ),
        )
    }
}
