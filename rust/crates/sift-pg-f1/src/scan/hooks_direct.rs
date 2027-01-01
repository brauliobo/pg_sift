use super::*;
use crate::seg::hooks::{seg_checked, seg_direct_result, seg_direct_status};
use crate::seg::points::{point_addresses, point_rows};
use crate::seg::points_stream::{dict_codes, point_stream_open, point_stream_open_places};
use crate::seg::segment::Segment;
use crate::seg::sets::prune_sets;
use crate::table::host_helpers::host_alloc;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_slice};
use sift_pg_base::pg::{McxtOps, McxtRef};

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

unsafe fn copy_to_host<T: Copy>(items: &[T], out_ptr: &mut *mut T, out_len: &mut u32) {
    // SAFETY: called on the backend thread; allocates at least one element so `pfree` is always valid.
    unsafe {
        let dst: *mut T =
            host_alloc(core::ptr::null_mut(), items.len().max(1) * size_of::<T>(), align_of::<T>(), false).cast();
        write_slice(dst, items);
        *out_ptr = dst;
        *out_len = items.len() as u32;
    }
}
pub unsafe fn cseg_point_stream_open_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `seg` is an open segment, `keys` has `nkeys` items, and the stream lives in the current context.
    unsafe {
        let s = Segment::from_raw(seg);
        let mcxt = McxtRef::from_raw(core::ptr::null_mut());
        let stream = seg_checked(s, |s| point_stream_open(s, col, opt_slice(keys, nkeys.max(0) as usize), mcxt))?;
        Ok(stream.map_or(core::ptr::null_mut(), |p| core::ptr::from_mut(p).cast()))
    }
}
pub unsafe fn cseg_point_stream_open_places_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `seg` is an open segment, and the stream lives in the current context.
    unsafe {
        let s = Segment::from_raw(seg);
        let mcxt = McxtRef::from_raw(core::ptr::null_mut());
        let stream = seg_checked(s, |s| point_stream_open_places(s, col, from, to, mcxt))?;
        Ok(stream.map_or(core::ptr::null_mut(), |p| core::ptr::from_mut(p).cast()))
    }
}
pub unsafe fn cseg_point_tids_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    keep: *const u64,
    tids: &mut *mut u64,
    n: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment, `keys` has `nkeys` items, and `keep` has a bit for each unit.
    unsafe {
        let s = Segment::from_raw(seg);
        let found = seg_checked(s, |s| {
            point_addresses(
                s,
                col,
                opt_slice(keys, nkeys.max(0) as usize),
                opt_slice(keep, (s.nsb as usize).div_ceil(64)),
            )
        })?;
        match found {
            Some(items) => {
                copy_to_host(&items, tids, n);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn cseg_point_rows_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    keys: *const i64,
    nkeys: c_int,
    rows: &mut *mut u32,
    nrows: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment, and `keys` has `nkeys` items.
    unsafe {
        let s = Segment::from_raw(seg);
        let found = seg_checked(s, |s| point_rows(s, col, opt_slice(keys, nkeys.max(0) as usize)))?;
        match found {
            Some(items) => {
                copy_to_host(&items, rows, nrows);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn cseg_dict_codes_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    from: u32,
    to: u32,
    keys: *mut i64,
) -> Result<(), SiftError> {
    // SAFETY: `seg` is an open segment, and `keys` has room for `to - from` items.
    unsafe {
        let s = Segment::from_raw(seg);
        seg_checked(s, |s| dict_codes(s, col, from, to, opt_slice_mut(keys, (to - from) as usize)))
    }
}
pub unsafe fn cseg_dict_places_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    op: c_int,
    val: *const SiftColValueC,
    from: &mut u32,
    to: &mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment, and `val` is a valid `SiftColValueC`.
    unsafe {
        let s = Segment::from_raw(seg);
        match seg_checked(s, |s| crate::seg::dict_search_exports::dict_places_range(s, col, op, &*val))? {
            Some((f, t)) => {
                *from = f;
                *to = t;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn cseg_gorder_tids_group_range_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    lo: i64,
    hi: i64,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open and `tids`/`n` are valid out pointers.
    unsafe {
        let s = Segment::from_raw(seg);
        match seg_checked(s, |s| crate::seg::gorder::exports::gorder_tids_group_range(s, col, lo, hi, limit))? {
            Some(items) => {
                copy_to_host(&items, &mut *tids, &mut *n);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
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
    // SAFETY: `seg` is open.
    unsafe {
        let s = Segment::from_raw(seg);
        match seg_checked(s, |s| crate::seg::gorder::exports::gorder_tids_group(s, col, gcol, group, (lo, hi), limit))?
        {
            Some(items) => {
                copy_to_host(&items, tids, n);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn cseg_gorder_tids_keys_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open, `set` has `nset` keys, and `tids`/`n` are valid out pointers.
    unsafe {
        let s = Segment::from_raw(seg);
        match seg_checked(s, |s| {
            crate::seg::gorder::scan::gorder_tids_keys(s, col, opt_slice(set, nset as usize), limit)
        })? {
            Some(items) => {
                copy_to_host(&items, &mut *tids, &mut *n);
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
pub unsafe fn cseg_gorder_tids_groups_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    set: *const i64,
    nset: u32,
    limit: u32,
    tids: *mut *mut u64,
    n: *mut u32,
) -> Result<bool, SiftError> {
    // SAFETY: `seg` is open, `set` has `nset` groups, and `tids`/`n` are valid out pointers.
    unsafe {
        let s = Segment::from_raw(seg);
        match seg_checked(s, |s| {
            crate::seg::gorder::exports::gorder_tids_groups(s, col, opt_slice(set, nset as usize), limit)
        })? {
            Some(items) => {
                copy_to_host(&items, &mut *tids, &mut *n);
                Ok(true)
            }
            None => Ok(false),
        }
    }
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
unsafe fn cseg_prune_full(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
    t: &SiftCTestC,
    keep: *mut u64,
    ulo: u32,
    uhi: u32,
    setcut: *mut u64,
    sets: bool,
) -> Result<(), SiftError> {
    // SAFETY: the segment is open, and both bitmaps have a bit for each unit.
    unsafe {
        let s = Segment::from_raw(seg);
        let words = (uhi.min(s.nsb) as usize).div_ceil(64);
        crate::seg::prune::prune_units(
            s,
            col,
            t,
            opt_slice_mut(keep, words),
            ulo..uhi,
            opt_slice_mut(setcut, words),
            sets,
        )
    }
}
seg_direct_void_fns! {
    cseg_prune_full_try(col: c_int, t: &SiftCTestC, keep: *mut u64, ulo: u32, uhi: u32, setcut: *mut u64, sets: bool)
        => cseg_prune_full;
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
    unsafe {
        seg_direct_status(
            seg,
            crate::guard::run_ffi(err, || crate::seg::core::cseg_unit_fill(Segment::from_raw(seg), u, off, len)),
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
            crate::guard::run_ffi(err, || {
                *out = crate::seg::dict::cseg_dict(Segment::from_raw(seg), col)?;
                Ok(())
            }),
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
                *out = crate::seg::dict_search_exports::dict_search(Segment::from_raw(seg), col, op)?;
                Ok(())
            }),
        )
    }
}
