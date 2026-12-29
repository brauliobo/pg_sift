use super::super::abi::{
    SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeNeedMaskC, SiftScopeSectionC,
};
use super::super::object::{
    sift_rs_f2a_scope_gidx_part, sift_rs_f2a_scope_key_cube,
    sift_rs_f2a_scope_key_cube_mask_stored, sift_rs_f2a_scope_key_dayrange_cube_stored,
    sift_rs_f2a_scope_key_refs, sift_rs_f2a_scope_key_year_cube, sift_rs_f2a_scope_l2_find_ord,
    sift_rs_f2a_scope_meta_close, sift_rs_f2a_scope_meta_ensure_topk,
    sift_rs_f2a_scope_meta_open_range, sift_rs_f2a_scope_node_cube, sift_rs_f2a_scope_node_refs,
    sift_rs_f2a_scope_slice_cube,
};
use super::{rs_out, rs_void};
use core::ffi::c_char;
use core::ptr;
pub unsafe extern "C" fn sift_scope_meta_close(m: *mut SiftScopeMetaC) {
    unsafe { rs_void(|eb| crate::status_of(eb, sift_rs_f2a_scope_meta_close(m))) };
}
pub(crate) unsafe fn sift_scope_meta_ensure_topk(m: *mut SiftScopeMetaC) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_meta_ensure_topk(m, o))
        })
    }
}
pub(crate) unsafe fn sift_scope_meta_open_range(
    m: *mut SiftScopeMetaC,
    obj: &SiftScopeSectionC,
    flags: u32,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_meta_open_range(m, obj, flags, o))
        })
    }
}
pub unsafe fn sift_scope_meta_open_ex(
    m: *mut SiftScopeMetaC,
    base: *const c_char,
    len: u64,
    flags: u32,
) -> bool {
    unsafe {
        let mut s = SiftScopeSectionC::default();
        s.p = base;
        s.len = len;
        sift_scope_meta_open_range(m, &s, flags)
    }
}
pub unsafe extern "C" fn sift_scope_meta_open(
    m: *mut SiftScopeMetaC,
    base: *const c_char,
    len: u64,
) -> bool {
    unsafe { sift_scope_meta_open_ex(m, base, len, 0) }
}
pub unsafe fn sift_scope_l2_find_ord(
    m: &SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    ord_out: *mut u32,
) -> *const SiftScopeL2RootC {
    unsafe {
        rs_out(ptr::null(), |o, eb| {
            crate::status_of(
                eb,
                sift_rs_f2a_scope_l2_find_ord(m, scope_key, out, ord_out, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_scope_l2_find(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
) -> *const SiftScopeL2RootC {
    unsafe { sift_scope_l2_find_ord(&*m, scope_key, out, ptr::null_mut()) }
}
pub unsafe extern "C" fn sift_scope_gidx_part(
    m: *const SiftScopeMetaC,
    gidx: u32,
    part_gen: *mut u64,
    granule_id: *mut u32,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                sift_rs_f2a_scope_gidx_part(m, gidx, part_gen, granule_id, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_scope_node_refs(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    out: *mut SiftScopeGranRefC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_node_refs(m, n, out, o))
        })
    }
}
pub unsafe extern "C" fn sift_scope_key_refs(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeGranRefC,
) -> u32 {
    unsafe {
        rs_out(0u32, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_key_refs(m, &*r, out, o))
        })
    }
}
pub unsafe fn sift_scope_key_cube_mask_stored(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                sift_rs_f2a_scope_key_cube_mask_stored(m, r, month, need, out, o),
            )
        })
    }
}
pub unsafe extern "C" fn sift_scope_key_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_key_cube(m, r, month, out, o))
        })
    }
}
pub unsafe extern "C" fn sift_scope_node_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_node_cube(m, n, month, out, o))
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) fn sift_scope_slice_cube(
    m: &SiftScopeMetaC,
    slice_id: u32,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(eb, sift_rs_f2a_scope_slice_cube(m, slice_id, out, o))
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_key_year_cube(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: &mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                sift_rs_f2a_scope_key_year_cube(m, key_ord, year, distinct, out, o),
            )
        })
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub unsafe fn sift_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    unsafe {
        rs_out(false, |o, eb| {
            crate::status_of(
                eb,
                sift_rs_f2a_scope_key_dayrange_cube_stored(m, key_ord, lo_day, hi_day, out, o),
            )
        })
    }
}
