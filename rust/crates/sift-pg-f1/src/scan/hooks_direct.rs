use super::*;
use crate::seg::hooks::{seg_direct_result, seg_direct_status};
use crate::seg::segment::Segment;
use crate::seg::sets::prune_sets;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;

macro_rules! seg_direct_out_fns {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty = $init:expr => $target:path;)*) => {
        $(
            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub unsafe fn $name(
                seg: *mut sift_pg_col::host::types::SiftColSegmentC,
                $($arg: $ty),*
            ) -> Result<$ret, SiftError> {
                let mut out: $ret = $init;
                unsafe { seg_direct_result(seg, $target(seg, $($arg,)* &mut out))?; }
                Ok(out)
            }
        )*
    };
}

macro_rules! seg_direct_void_fns {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) => $target:path;)*) => {
        $(
            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub unsafe fn $name(
                seg: *mut sift_pg_col::host::types::SiftColSegmentC,
                $($arg: $ty),*
            ) -> Result<(), SiftError> {
                unsafe { seg_direct_result(seg, $target(seg, $($arg),*)) }
            }
        )*
    };
}

seg_direct_out_fns! {
    cseg_point_stream_open_try(col: c_int, keys: *const i64, nkeys: c_int) -> *mut c_void = core::ptr::null_mut()
        => crate::seg::points_stream::sift_rs_cseg_point_stream_open;
    cseg_point_stream_open_places_try(col: c_int, from: u32, to: u32) -> *mut c_void = core::ptr::null_mut()
        => crate::seg::points_stream::sift_rs_cseg_point_stream_open_places;
    cseg_point_tids_try(col: c_int, keys: *const i64, nkeys: c_int, keep: *const u64, tids: &mut *mut u64, n: &mut u32) -> bool = false
        => crate::seg::points::sift_rs_cseg_point_tids;
    cseg_point_rows_try(col: c_int, keys: *const i64, nkeys: c_int, rows: &mut *mut u32, nrows: &mut u32) -> bool = false
        => crate::seg::points::sift_rs_cseg_point_rows;
    cseg_dict_places_try(col: c_int, op: c_int, val: *const SiftColValueC, from: &mut u32, to: &mut u32) -> bool = false
        => crate::seg::dict_search_exports::sift_rs_cseg_dict_places;
    cseg_gorder_tids_group_range_try(col: c_int, lo: i64, hi: i64, limit: u32, tids: *mut *mut u64, n: *mut u32) -> bool = false
        => crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group_range;
    cseg_gorder_tids_group_try(col: c_int, gcol: c_int, group: i64, lo: i64, hi: i64, limit: u32, tids: &mut *mut u64, n: &mut u32) -> bool = false
        => crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_group;
    cseg_gorder_tids_keys_try(col: c_int, set: *const i64, nset: u32, limit: u32, tids: *mut *mut u64, n: *mut u32) -> bool = false
        => crate::seg::gorder::scan::sift_rs_cseg_gorder_tids_keys;
    cseg_gorder_tids_groups_try(col: c_int, set: *const i64, nset: u32, limit: u32, tids: *mut *mut u64, n: *mut u32) -> bool = false
        => crate::seg::gorder::exports::sift_rs_cseg_gorder_tids_groups;
}

unsafe fn cseg_prune_sets(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
) -> Result<(), SiftError> {
    let words = (uhi as usize).div_ceil(64);
    // SAFETY: the segment is open, and both bitmaps have a bit for each unit.
    unsafe {
        let (seg, keep, setcut) = (Segment::from_raw(seg), opt_slice_mut(keep, words), opt_slice_mut(setcut, words));
        prune_sets(seg, col, t, keep, ulo, uhi, setcut)
    }
}
seg_direct_void_fns! {
    cseg_dict_codes_try(col: c_int, from: u32, to: u32, keys: *mut i64)
        => crate::seg::points_stream::sift_rs_cseg_dict_codes;
    cseg_prune_full_try(col: c_int, t: &SiftCTestC, keep: *mut u64, ulo: u32, uhi: u32, setcut: *mut u64, sets: bool)
        => crate::seg::prune::sift_rs_cseg_prune;
    cseg_prune_sets_try(col: c_int, t: &SiftCTestC, keep: *mut u64, ulo: u32, uhi: u32, setcut: *mut u64)
        => cseg_prune_sets;
}

#[inline]
pub unsafe fn cseg_unit_fill_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    off: u32,
    len: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_direct_status(seg, crate::seg::core_exports::sift_rs_cseg_unit_fill(seg, u, off, len, err)) }
}

#[inline]
pub unsafe fn cseg_dict_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    out: &mut *mut SiftCDictC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_direct_status(seg, crate::seg::dict_exports::sift_rs_cseg_dict(seg, col, out, err)) }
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
            crate::guard::run_ffi(err, || crate::seg::dict_search_exports::sift_rs_cseg_dict_search(seg, col, op, out)),
        )
    }
}
