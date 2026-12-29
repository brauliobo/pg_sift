use super::*;
use crate::seg::hooks::{seg_direct_result, seg_direct_status};
use sift_host::SiftError;

#[inline]
pub unsafe fn cseg_point_stream_open_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut out = core::ptr::null_mut();
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::points_stream::sift_rs_cseg_point_stream_open(
                seg, col, keys, nkeys, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_point_stream_open_places_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
) -> Result<*mut c_void, SiftError> {
    let mut out = core::ptr::null_mut();
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::points_stream::sift_rs_cseg_point_stream_open_places(
                seg, col, from, to, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_point_tids_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    keep: *const u64,
    tids: &mut *mut u64,
    n: &mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::points::sift_rs_cseg_point_tids(
                seg, col, keys, nkeys, keep, tids, n, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_point_rows_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows: &mut *mut u32,
    nrows: &mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::points::sift_rs_cseg_point_rows(
                seg, col, keys, nkeys, rows, nrows, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_dict_places_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    val: *const SiftColValueC,
    from: &mut u32,
    to: &mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::dict_search_exports::sift_rs_cseg_dict_places(
                seg, col, op, val, from, to, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_dict_codes_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    keys: *mut i64,
) -> Result<(), SiftError> {
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::points_stream::sift_rs_cseg_dict_codes(seg, col, from, to, keys),
        )
    }
}

#[inline]
pub unsafe fn cseg_gorder_tids_group_range_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group_range(
                seg, col, lo, hi, limit, tids, n, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn cseg_gorder_tids_group_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    gcol: c_int,
    group: i64,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: &mut *mut u64,
    n: &mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group(
                seg, col, gcol, group, lo, hi, limit, tids, n, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_gorder_tids_keys_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::gorder::scan::sift_rs_cseg_gorder_tids_keys(
                seg, col, set, nset, limit, tids, n, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
pub unsafe fn cseg_gorder_tids_groups_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_groups(
                seg, col, set, nset, limit, tids, n, &mut out,
            ),
        )?;
    }
    Ok(out)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn cseg_prune_full_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    sets: bool,
) -> Result<(), SiftError> {
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::prune::sift_rs_cseg_prune(seg, col, t, keep, ulo, uhi, setcut, sets),
        )
    }
}

#[inline]
pub unsafe fn cseg_prune_sets_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        seg_direct_result(
            seg,
            crate::seg::sets_exports::sift_rs_cseg_prune_sets(seg, col, t, keep, ulo, uhi, setcut),
        )
    }
}

#[inline]
pub unsafe fn cseg_unit_fill_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::core_exports::sift_rs_cseg_unit_fill(seg, u, off, len, err),
        )
    }
}

#[inline]
pub unsafe fn cseg_dict_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    out: &mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::seg::dict_exports::sift_rs_cseg_dict(seg, col, out, err),
        )
    }
}

#[inline]
pub unsafe fn cseg_dict_search_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    out: &mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || {
                crate::seg::dict_search_exports::sift_rs_cseg_dict_search(seg, col, op, out)
            }),
        )
    }
}
