use super::*;
use crate::seg::hooks::{seg_checked, seg_direct_result};
use crate::seg::pagg_super::{self, PageMask};
use crate::seg::segment::Segment;
use crate::seg::sets::SETS;
use crate::seg::sets_exports::key_table;
use sift_host::SiftError;

#[inline]
unsafe fn seg_status_res(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    call: impl FnOnce(*mut SiftErrBuf) -> SiftStatus,
) -> Result<(), SiftError> {
    // SAFETY: `call` writes any error into `eb` and returns its `SiftStatus`; `seg_direct_result`
    // notes corrupt segments on `ErrCorruptIndex`.
    unsafe { seg_direct_result(seg, sift_pg_base::guard::call_host(|eb| call(eb))) }
}

macro_rules! seg_try {
    ($($name:ident($seg:ident: *mut sift_pg_col::host::types::SiftColSegmentC $(, $arg:ident: $ty:ty)* $(,)?) => $body:expr;)*) => {
        $(
            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub unsafe fn $name(
                $seg: *mut sift_pg_col::host::types::SiftColSegmentC,
                $($arg: $ty),*
            ) -> Result<(), SiftError> {
                // SAFETY: caller upholds segment and pointer validity for the delegated op.
                unsafe { seg_direct_result($seg, $body) }
            }
        )*
    };
}

macro_rules! seg_query {
    ($($name:ident($seg:ident: $sty:ty $(, $arg:ident: $ty:ty)*) -> ($ret:ty, $init:expr) => $body:expr;)*) => {
        $(
            #[inline]
            pub unsafe fn $name($seg: $sty, $($arg: $ty),*) -> $ret {
                let mut out: $ret = $init;
                let out_ptr: &mut $ret = &mut out;
                // SAFETY: caller upholds segment validity; query errors are ignored as default.
                let _ = unsafe { $body($seg, out_ptr) };
                out
            }
        )*
    };
}

#[inline]
pub unsafe fn cseg_dirty_any_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    from: u32,
    n: u32,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `seg` and `out` are valid for the duration of the call.
    unsafe { seg_status_res(seg, |eb| crate::seg::core_exports::sift_rs_cseg_dirty_any(seg, from, n, out, eb)) }
}

#[inline]
pub unsafe fn cseg_unit_view_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u32,
    v: &mut SiftCUnitViewC,
    out: &mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `seg`, `v`, and `out` are valid for the duration of the call.
    unsafe { seg_status_res(seg, |eb| crate::seg::core_exports::sift_rs_cseg_unit_view(seg, u, v, out, eb)) }
}

seg_try! {
    cseg_dict_count_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, op: c_int, c: *const SiftColValueC, rows: *mut u64, out: *mut bool) => {
        match crate::seg::dict_search_exports::dict_count(crate::seg::segment::Segment::from_raw(seg), col, op, &*c)? {
            Some(r) => {
                *rows = r;
                *out = true;
            }
            None => *out = false,
        }
        Ok(())
    };
    cseg_gorder_info_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, entries: *mut u32, values: *mut u32, out: &mut bool) =>
        crate::seg::gorder::core_exports::sift_rs_cseg_gorder(seg, col, entries, values, out);
    cseg_dict_view_lazy_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, d: *mut SiftColDictC, out: &mut bool) => {
        *out = crate::seg::dict_exports::dict_view_lazy(crate::seg::segment::Segment::from_raw(seg), col, d)?;
        Ok(())
    };
    cseg_dict_get_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, code: u32, len: &mut u32, buf: *mut c_char, out: &mut *const c_char) => {
        *out = crate::seg::dict_exports::dict_get(crate::seg::segment::Segment::from_raw(seg), col, code, len, buf)?;
        Ok(())
    };
    cseg_live_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, u: u32, bits: *mut u64) =>
        crate::seg::core::cseg_live_impl(seg, u, bits);
    cseg_gorder_group_at_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, gi: u32, group: *mut i64, vs: *mut u32, ve: *mut u32, ns: *mut u32, ne: *mut u32) =>
        crate::seg::gorder::core_exports::sift_rs_cseg_gorder_group_at(seg, slot, gi, group, vs, ve, ns, ne);
    cseg_gorder_ends_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, entries: *mut u32, values: *mut u32, head: &mut u32, vtotal: &mut u32, out: &mut bool) =>
        crate::seg::gorder::core_exports::sift_rs_cseg_gorder_ends(seg, slot, entries, values, head, vtotal, out);
    cseg_gorder_range_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, gval: i64, vs: *mut u32, ve: *mut u32, ns: *mut u32, ne: *mut u32) =>
        crate::seg::gorder::core_exports::sift_rs_cseg_gorder_range(seg, slot, gval, vs, ve, ns, ne);
    cseg_gorder_seek_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, vs: u32, ve: u32, key: i64, after: bool, keep: *mut c_void, out: &mut u32) =>
        crate::seg::gorder::scan::sift_rs_cseg_gorder_seek(seg, slot, vs, ve, key, after, keep.cast(), out);
    cseg_gorder_before_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, vs: u32, ve: u32, v: i64, desc: bool, clo: &mut u32, chi: &mut u32, memo: *mut c_void, out: &mut bool) =>
        crate::seg::gorder::scan::sift_rs_cseg_gorder_before(seg, slot, vs, ve, v, desc, clo, chi, memo.cast(), out);
    cseg_gorder_fill_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, p: u32, w: u32, buf: *mut u8) =>
        crate::seg::gorder::core_exports::sift_rs_cseg_gorder_fill(seg, slot, p, w, buf.cast());
    cseg_gorder_str_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, key: u32, len: &mut u32, out: &mut *const c_char) =>
        crate::seg::gorder::exports::sift_rs_cseg_gorder_str(seg, slot, key, len, out);
    cseg_gorder_strrank_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int, s: *const c_char, len: u32, after: bool, out: &mut u32) =>
        crate::seg::gorder::exports::sift_rs_cseg_gorder_strrank(seg, slot, s, len, after, out);
    cseg_live_rows_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, out: &mut u64) =>
        crate::seg::core_exports::sift_rs_cseg_live_rows(seg, out);
    cseg_dirty_units_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, dirty: *mut u64) =>
        crate::seg::core_exports::sift_rs_cseg_dirty_units(seg, dirty);
    cseg_unit_dead_try(seg: *mut sift_pg_col::host::types::SiftColSegmentC, u: u32, cx: *mut HostMemCtx, dead: &mut *mut u64, ndead: &mut u32, room: &mut u32, out: &mut bool) =>
        crate::seg::dead::sift_rs_cseg_unit_dead(seg, u, cx, dead, ndead, room, out);
}

seg_query! {
    cseg_point_is_tid(seg: *const sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (bool, false) =>
        |s: *const sift_pg_col::host::types::SiftColSegmentC, out: &mut bool| -> Result<(), SiftError> {
            *out = crate::seg::points::lists_addresses(crate::seg::segment::Segment::from_raw(s), col)?;
            Ok(())
        };
    cseg_point_count(seg: *const sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (u32, 0) =>
        |s: *const sift_pg_col::host::types::SiftColSegmentC, out: &mut u32| -> Result<(), SiftError> {
            *out = crate::seg::points::point_count(crate::seg::segment::Segment::from_raw(s), col)?;
            Ok(())
        };
    cseg_point_nkeys(seg: *const sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (u32, 0) =>
        |s: *const sift_pg_col::host::types::SiftColSegmentC, out: &mut u32| -> Result<(), SiftError> {
            *out = crate::seg::points::point_keys(crate::seg::segment::Segment::from_raw(s), col)?;
            Ok(())
        };
    cseg_gorder_grouped_by(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, gcol: c_int) -> (bool, false) =>
        |s, out| crate::seg::gorder::exports::sift_rs_cseg_gorder_grouped_by(s, col, gcol, out);
    cseg_dict_counted(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (bool, false) =>
        |s, out: &mut bool| -> Result<(), SiftError> {
            *out = crate::seg::dict_exports::dict_counted(crate::seg::segment::Segment::from_raw(s), col)?;
            Ok(())
        };
    cseg_gorder_group(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int) -> (c_int, -1) =>
        |s, out| crate::seg::gorder::core_exports::sift_rs_cseg_gorder_group(s, slot, out);
    cseg_dict_lazy(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, m: u32) -> (bool, false) =>
        |s, out: &mut bool| -> Result<(), SiftError> {
            *out = crate::seg::dict_exports::dict_lazy(crate::seg::segment::Segment::from_raw(s), col, m)?;
            Ok(())
        };
    cseg_dict_inplace(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (bool, false) =>
        |s, out: &mut bool| -> Result<(), SiftError> {
            *out = crate::seg::vers_live::dict_inplace(crate::seg::segment::Segment::from_raw(s), col)?;
            Ok(())
        };
    cseg_gorder_has(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int) -> (bool, false) =>
        |s, out| crate::seg::gorder::exports::sift_rs_cseg_gorder_has(s, col, out);
    cseg_gorder_slot(seg: *mut sift_pg_col::host::types::SiftColSegmentC, col: c_int, grouped: bool) -> (c_int, -1) =>
        |s, out| crate::seg::gorder::core_exports::sift_rs_cseg_gorder_slot(s, col, grouped, out);
    cseg_gorder_ngroups(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int) -> (u32, 0) =>
        |s, out| crate::seg::gorder::core_exports::sift_rs_cseg_gorder_ngroups(s, slot, out);
    cseg_gorder_collation(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int) -> (u32, 0) =>
        |s, out| crate::seg::gorder::exports::sift_rs_cseg_gorder_collation(s, slot, out);
    cseg_gorder_compact(seg: *mut sift_pg_col::host::types::SiftColSegmentC, slot: c_int) -> (bool, false) =>
        |s, out| crate::seg::gorder::core_exports::sift_rs_cseg_gorder_compact(s, slot, out);
}

/// Defines functions that report damage of the segment to the backend.
macro_rules! seg_reads {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $read:path;)*) => {
        $(
            #[inline]
            pub(crate) unsafe fn $name(seg: *mut sift_pg_col::host::types::SiftColSegmentC, $($arg: $ty),*) -> Result<$ret, SiftError> {
                // SAFETY: the caller has an open segment.
                seg_checked(unsafe { Segment::from_raw(seg) }, |seg| $read(seg, $($arg),*))
            }
        )*
    };
}
seg_reads! {
    cseg_page_mask_try(u: u32) -> Option<PageMask> => pagg_super::page_mask;
    cseg_page_masks_try(first: u32, masks: &mut [PageMask]) -> () => pagg_super::read_page_masks;
}
/// The keys of leaf `col`, null when the segment does not keep them.
#[inline]
pub(crate) unsafe fn cseg_ktab_try(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    col: c_int,
) -> Result<*const SiftCHistDimC, SiftError> {
    // SAFETY: the caller has an open segment.
    seg_checked(unsafe { Segment::from_raw(seg) }, |seg| {
        Ok(key_table(seg, col)?.map_or(core::ptr::null(), core::ptr::from_ref))
    })
}
/// Defines functions that take damage of the segment for "no".
macro_rules! seg_asks {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $read:expr;)*) => {
        $(
            #[inline]
            pub(crate) unsafe fn $name(seg: *const sift_pg_col::host::types::SiftColSegmentC, $($arg: $ty),*) -> $ret {
                // SAFETY: the caller has an open segment.
                $read(unsafe { Segment::from_raw(seg) }, $($arg),*).unwrap_or_default()
            }
        )*
    };
}
seg_asks! {
    cseg_set_kinds(col: c_int) -> u32 => |seg, col| SETS.kinds(seg, col);
    cseg_super_fan() -> u32 => pagg_super::super_fan;
    cseg_super_at(u: u32, skip: u32) -> Option<u32> => pagg_super::super_at;
    cseg_super_of(first: u32, n: u32) -> Option<u32> => pagg_super::super_of;
    cseg_super_range(k: u32) -> (u32, u32) => pagg_super::super_range;
}
#[inline]
pub unsafe fn cseg_dead_fits(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> bool {
    let (mut out, mut eb) = (false, SiftErrBuf::uninit_header());
    // SAFETY: `seg` and `out` are valid; `eb` receives any ignored error.
    let _ = unsafe { crate::seg::dead::sift_rs_cseg_dead_fits(seg, &mut out, eb.as_mut_ptr()) };
    out
}
