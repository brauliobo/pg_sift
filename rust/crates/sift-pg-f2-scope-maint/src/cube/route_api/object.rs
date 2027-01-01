use super::super::abi::{SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNeedMaskC};
use super::super::object::{
    sift_rs_f2a_scope_key_cube, sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_key_year_cube, sift_rs_f2a_scope_l2_find_ord,
    sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_ensure_topk, sift_rs_f2a_scope_meta_open_range,
    sift_rs_f2a_scope_slice_cube,
};
use super::{rs_out, rs_ret, rs_void};
use crate::cube::abi::{Section, sift_f2a_scope_meta_fit};
use core::ptr;
use sift_host::SiftError;
pub unsafe extern "C" fn sift_scope_meta_close(m: *mut SiftScopeMetaC) {
    unsafe { rs_void(|| sift_rs_f2a_scope_meta_close(&mut *m)) };
}
pub(crate) unsafe fn sift_scope_meta_ensure_topk(m: &SiftScopeMetaC) -> bool {
    unsafe { rs_ret(|| sift_rs_f2a_scope_meta_ensure_topk(m)) }
}
pub(crate) unsafe fn sift_scope_meta_open_range(m: *mut SiftScopeMetaC, obj: Section<'_>, flags: u32) -> bool {
    unsafe { rs_ret(|| sift_rs_f2a_scope_meta_open_range(m, obj, flags)) }
}
pub unsafe fn sift_scope_l2_find_ord(
    m: &SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    ord_out: *mut u32,
) -> *const SiftScopeL2RootC {
    unsafe {
        let found = rs_ret(|| sift_rs_f2a_scope_l2_find_ord(m, scope_key));
        sift_pg_base::guard::write_opt(ord_out, found.map_or(u32::MAX, |f| f.0));
        let Some((_, root)) = found else {
            return ptr::null();
        };
        *out = root;
        out
    }
}
pub unsafe extern "C" fn sift_scope_l2_find(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
) -> *const SiftScopeL2RootC {
    unsafe { sift_scope_l2_find_ord(&*m, scope_key, out, ptr::null_mut()) }
}
pub unsafe fn sift_scope_key_refs(m: &SiftScopeMetaC, r: &SiftScopeL2RootC, out: *mut SiftScopeGranRefC) -> u32 {
    unsafe { rs_out(0u32, |o| sift_rs_f2a_scope_key_refs(&*m, &*r, out, &mut *o)) }
}
/// Gives a cube that a key has the measures that all of the object covers.
unsafe fn fitted(
    m: &SiftScopeMetaC,
    out: &mut SiftScopeCubeAccC,
    read: impl FnOnce(&mut SiftScopeCubeAccC, &mut bool) -> Result<(), SiftError>,
) -> bool {
    unsafe {
        rs_out(false, |found| {
            read(out, &mut *found)?;
            if *found { sift_f2a_scope_meta_fit(m, &mut *out) } else { Ok(()) }
        })
    }
}
pub(crate) unsafe fn sift_scope_key_cube_mask(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe { fitted(m, out, |out, found| sift_rs_f2a_scope_key_cube_mask_stored(m, r, month, need, out, &mut *found)) }
}
pub unsafe fn sift_scope_key_cube(
    m: &SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    month: i32,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe { rs_out(false, |o| sift_rs_f2a_scope_key_cube(&*m, r, month, out, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) fn sift_scope_slice_cube(m: &SiftScopeMetaC, slice_id: u32, out: &mut SiftScopeCubeAccC) -> bool {
    unsafe { rs_out(false, |o| sift_rs_f2a_scope_slice_cube(m, slice_id, out, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_key_year_cube(
    m: &SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe { rs_out(false, |o| sift_rs_f2a_scope_key_year_cube(m, key_ord, year, distinct, out, &mut *o)) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_key_dayrange_cube(
    m: &SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        fitted(m, out, |out, found| sift_rs_f2a_scope_key_dayrange_cube_stored(m, key_ord, lo_day, hi_day, out, found))
    }
}
