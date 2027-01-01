use super::*;
use crate::seg::hooks::{seg_checked, seg_direct_result};
use crate::seg::pagg_super::{self, PageMask};
use crate::seg::segment::Segment;
use crate::seg::sets::SETS;
use crate::seg::sets_exports::key_table;
use sift_host::SiftError;

macro_rules! seg_try {
    ($($name:ident($seg:ident $(, $arg:ident: $ty:ty)* $(,)?) => $body:expr;)*) => {
        $(
            #[inline]
            #[allow(clippy::too_many_arguments)]
            pub(crate) unsafe fn $name(
                $seg: Segment<'_>,
                $($arg: $ty),*
            ) -> Result<(), SiftError> {
                // SAFETY: caller upholds segment and pointer validity for the delegated op.
                unsafe { seg_direct_result($seg.as_ptr(), $body) }
            }
        )*
    };
}

seg_try! {
    cseg_dict_count_try(seg, col: c_int, op: c_int, c: *const SiftColValueC, rows: *mut u64, out: *mut bool) => {
        match crate::seg::dict_search_exports::dict_count(seg, col, op, &*c)? {
            Some(r) => {
                *rows = r;
                *out = true;
            }
            None => *out = false,
        }
        Ok(())
    };
    cseg_gorder_info_try(seg, col: c_int, entries: *mut u32, values: *mut u32, out: &mut bool) => {
        match crate::seg::gorder::core_exports::gorder_info(seg, col)? {
            Some((e, v)) => {
                *entries = e;
                *values = v;
                *out = true;
            }
            None => *out = false,
        }
        Ok(())
    };
    cseg_dict_view_lazy_try(seg, col: c_int, d: *mut SiftColDictC, out: &mut bool) => {
        *out = crate::seg::dict_exports::dict_view_lazy(seg, col, d)?;
        Ok(())
    };
    cseg_dict_get_try(seg, col: c_int, code: u32, len: &mut u32, buf: *mut c_char, out: &mut *const c_char) => {
        *out = crate::seg::dict_exports::dict_get(seg, col, code, len, buf)?;
        Ok(())
    };
    cseg_gorder_group_at_try(seg, slot: c_int, gi: u32, group: *mut i64, vs: *mut u32, ve: *mut u32, ns: *mut u32, ne: *mut u32) => {
        let (g, v0, v1, n0, n1) = crate::seg::gorder::core::gorder_group_at(seg, slot, gi)?;
        *group = g;
        *vs = v0;
        *ve = v1;
        *ns = n0;
        *ne = n1;
        Ok(())
    };
    cseg_gorder_ends_try(seg, slot: c_int, entries: *mut u32, values: *mut u32, head: &mut u32, vtotal: &mut u32, out: &mut bool) => {
        match crate::seg::gorder::core_exports::gorder_ends(seg, slot)? {
            Some((e, v, h, vt)) => {
                *entries = e;
                *values = v;
                *head = h;
                *vtotal = vt;
                *out = true;
            }
            None => *out = false,
        }
        Ok(())
    };
    cseg_gorder_range_try(seg, slot: c_int, gval: i64, vs: *mut u32, ve: *mut u32, ns: *mut u32, ne: *mut u32) => {
        let (v0, v1, n0, n1) = crate::seg::gorder::core::gorder_range(seg, slot, gval)?;
        *vs = v0;
        *ve = v1;
        *ns = n0;
        *ne = n1;
        Ok(())
    };
    cseg_gorder_seek_try(seg, slot: c_int, vs: u32, ve: u32, key: i64, after: bool, keep: *mut c_void, out: &mut u32) => {
        *out = crate::seg::gorder::scan::gorder_seek(
            seg,
            slot,
            vs..ve,
            key,
            after,
            keep.cast::<crate::seg::SiftCGOrdBufC>().as_mut(),
        )?;
        Ok(())
    };
    cseg_gorder_before_try(seg, slot: c_int, vs: u32, ve: u32, v: i64, desc: bool, clo: &mut u32, chi: &mut u32, memo: *mut c_void, out: &mut bool) => {
        match crate::seg::gorder::scan::gorder_before(
            seg,
            slot,
            vs..ve,
            v,
            desc,
            &mut *memo.cast::<crate::seg::SiftCGOrdBufC>(),
        )? {
            Some((lo, hi)) => {
                *clo = lo;
                *chi = hi;
                *out = true;
            }
            None => *out = false,
        }
        Ok(())
    };
    cseg_gorder_fill_try(seg, slot: c_int, p: u32, w: u32, buf: *mut u8) =>
        crate::seg::gorder::core_exports::gorder_fill(
            seg,
            slot,
            p,
            w,
            &mut *buf.cast::<crate::seg::SiftCGOrdBufC>(),
        );
    cseg_gorder_str_try(seg, slot: c_int, key: u32, len: &mut u32, out: &mut *const c_char) => {
        let (p, n) = crate::seg::gorder::sub::gorder_str(seg, slot, key)?;
        *len = n;
        *out = p;
        Ok(())
    };
    cseg_gorder_strrank_try(seg, slot: c_int, s: *const c_char, len: u32, after: bool, out: &mut u32) => {
        *out = crate::seg::gorder::exports::gorder_strrank(
            seg,
            slot,
            sift_pg_base::guard::opt_slice(s.cast::<u8>(), len as usize),
            after,
        )?;
        Ok(())
    };
    cseg_live_rows_try(seg, out: &mut u64) => {
        *out = crate::seg::core_exports::live_rows(seg)?;
        Ok(())
    };
    cseg_unit_dead_try(seg, u: u32, cx: *mut HostMemCtx, dead: &mut *mut u64, ndead: &mut u32, room: &mut u32, out: &mut bool) => {
        use sift_pg_base::pg::McxtOps;
        *out = crate::seg::dead::unit_dead(
            seg,
            u,
            sift_pg_base::pg::McxtRef::from_raw(cx),
            dead,
            ndead,
            room,
        )?;
        Ok(())
    };
}

#[inline]
pub(crate) fn cseg_gorder_group(seg: Segment<'_>, slot: c_int) -> c_int {
    crate::seg::gorder::core_exports::gorder_group(seg, slot).unwrap_or(-1)
}
#[inline]
pub(crate) fn cseg_gorder_slot(seg: Segment<'_>, col: c_int, grouped: bool) -> c_int {
    crate::seg::gorder::core::gorder_slot(seg, col, grouped).unwrap_or(-1)
}

/// Defines functions that report damage of the segment to the backend.
macro_rules! seg_reads {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $read:path;)*) => {
        $(
            #[inline]
            pub(crate) fn $name(seg: Segment<'_>, $($arg: $ty),*) -> Result<$ret, SiftError> {
                seg_checked(seg, |seg| $read(seg, $($arg),*))
            }
        )*
    };
}
seg_reads! {
    cseg_dirty_any_try(first: u32, n: u32) -> bool => crate::seg::core_exports::cseg_dirty_any;
    cseg_unit_view_try(u: u32, v: &mut SiftCUnitViewC) -> bool => crate::seg::core::cseg_unit_view;
    cseg_live_try(u: u32, bits: &mut [u64]) -> () => crate::seg::core::cseg_live;
    cseg_dirty_units_try(dirty: &mut [u64]) -> () => crate::seg::core_exports::cseg_dirty_units;
    cseg_page_mask_try(u: u32) -> Option<PageMask> => pagg_super::page_mask;
    cseg_page_masks_try(first: u32, masks: &mut [PageMask]) -> () => pagg_super::read_page_masks;
}
/// The keys of leaf `col`, null when the segment does not keep them.
#[inline]
pub(crate) fn cseg_ktab_try(seg: Segment<'_>, col: c_int) -> Result<*const SiftCHistDimC, SiftError> {
    seg_checked(seg, |seg| Ok(key_table(seg, col)?.map_or(core::ptr::null(), core::ptr::from_ref)))
}
/// Defines functions that take damage of the segment for "no".
macro_rules! seg_asks {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $read:expr;)*) => {
        $(
            #[inline]
            pub(crate) fn $name(seg: Segment<'_>, $($arg: $ty),*) -> $ret {
                $read(seg, $($arg),*).unwrap_or_default()
            }
        )*
    };
}
seg_asks! {
    cseg_point_is_tid(col: c_int) -> bool => crate::seg::points::lists_addresses;
    cseg_point_count(col: c_int) -> u32 => crate::seg::points::point_count;
    cseg_point_nkeys(col: c_int) -> u32 => crate::seg::points::point_keys;
    cseg_gorder_grouped_by(col: c_int, gcol: c_int) -> bool => crate::seg::gorder::exports::gorder_grouped_by;
    cseg_dict_counted(col: c_int) -> bool => crate::seg::dict_exports::dict_counted;
    cseg_dict_lazy(col: c_int, m: u32) -> bool => crate::seg::dict_exports::dict_lazy;
    cseg_dict_inplace(col: c_int) -> bool => crate::seg::vers_live::dict_inplace;
    cseg_gorder_has(col: c_int) -> bool => crate::seg::gorder::sub::gorder_has;
    cseg_gorder_ngroups(slot: c_int) -> u32 => crate::seg::gorder::core_exports::gorder_ngroups;
    cseg_gorder_collation(slot: c_int) -> u32 => crate::seg::gorder::exports::gorder_collation;
    cseg_gorder_compact(slot: c_int) -> bool => crate::seg::gorder::core_exports::gorder_compact;
    cseg_dead_fits() -> bool => crate::seg::dead::dead_fits;
    cseg_set_kinds(col: c_int) -> u32 => |seg, col| SETS.kinds(seg, col);
    cseg_super_fan() -> u32 => pagg_super::super_fan;
    cseg_super_at(u: u32, skip: u32) -> Option<u32> => pagg_super::super_at;
    cseg_super_of(first: u32, n: u32) -> Option<u32> => pagg_super::super_of;
    cseg_super_range(k: u32) -> (u32, u32) => pagg_super::super_range;
}
