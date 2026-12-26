//! Direct C-ABI object-reader entrypoints for F2 scope cubes
//! (replaces the object section of `src/col/f2/cube/f2a_cube_route_pg_ext.c`).

use core::ffi::c_char;
use core::mem::MaybeUninit;
use core::ptr;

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

/// Closes scope metadata (`sift_scope_meta_close`).
///
/// # Safety
/// `m` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_meta_close(m: *mut SiftScopeMetaC) {
    // SAFETY: delegates via `rs_void`.
    unsafe { rs_void(|eb| sift_rs_f2a_scope_meta_close(m, eb)) };
}

/// Ensures top-k section metadata is loaded (`sift_scope_meta_ensure_topk`).
///
/// # Safety
/// `m` must be valid.
pub(crate) unsafe extern "C" fn sift_scope_meta_ensure_topk(m: *mut SiftScopeMetaC) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe { rs_out(false, |o, eb| sift_rs_f2a_scope_meta_ensure_topk(m, o, eb)) }
}

/// Opens scope metadata from a section range (`sift_scope_meta_open_range`).
///
/// # Safety
/// `m` and `obj` must be valid.
pub(crate) unsafe fn sift_scope_meta_open_range(
    m: *mut SiftScopeMetaC,
    obj: *const SiftScopeSectionC,
    flags: u32,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_meta_open_range(m, obj, flags, o, eb)
        })
    }
}

/// Opens scope metadata from a raw buffer with flags (`sift_scope_meta_open_ex`).
///
/// # Safety
/// `m` and `base` must be valid.
pub unsafe extern "C" fn sift_scope_meta_open_ex(
    m: *mut SiftScopeMetaC,
    base: *const c_char,
    len: u64,
    flags: u32,
) -> bool {
    // SAFETY: zero-init POD `SiftScopeSectionC` and set `(p, len)`.
    unsafe {
        let mut s: SiftScopeSectionC = MaybeUninit::zeroed().assume_init();
        s.p = base;
        s.len = len;
        sift_scope_meta_open_range(m, &s, flags)
    }
}

/// Opens scope metadata from a raw buffer (`sift_scope_meta_open`).
///
/// # Safety
/// `m` and `base` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_meta_open(
    m: *mut SiftScopeMetaC,
    base: *const c_char,
    len: u64,
) -> bool {
    // SAFETY: delegates to `sift_scope_meta_open_ex`.
    unsafe { sift_scope_meta_open_ex(m, base, len, 0) }
}

/// Finds an L2 root and its ordinal (`sift_scope_l2_find_ord`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_l2_find_ord(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    ord_out: *mut u32,
) -> *const SiftScopeL2RootC {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(ptr::null(), |o, eb| {
            sift_rs_f2a_scope_l2_find_ord(m, scope_key, out, ord_out, o, eb)
        })
    }
}

/// Finds an L2 root for `scope_key` (`sift_scope_l2_find`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_l2_find(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
) -> *const SiftScopeL2RootC {
    // SAFETY: delegates to `sift_scope_l2_find_ord`.
    unsafe { sift_scope_l2_find_ord(m, scope_key, out, ptr::null_mut()) }
}

/// Resolves a global granule index to `(part_gen, granule_id)` (`sift_scope_gidx_part`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_gidx_part(
    m: *const SiftScopeMetaC,
    gidx: u32,
    part_gen: *mut u64,
    granule_id: *mut u32,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_gidx_part(m, gidx, part_gen, granule_id, o, eb)
        })
    }
}

/// Collects granule references of an L1 node (`sift_scope_node_refs`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_node_refs(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    out: *mut SiftScopeGranRefC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe { rs_out(0u32, |o, eb| sift_rs_f2a_scope_node_refs(m, n, out, o, eb)) }
}

/// Collects granule references of an L2 key root (`sift_scope_key_refs`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_refs(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: *mut SiftScopeGranRefC,
) -> u32 {
    // SAFETY: delegates via `rs_out`.
    unsafe { rs_out(0u32, |o, eb| sift_rs_f2a_scope_key_refs(m, r, out, o, eb)) }
}

/// Reads stored key cube with need mask (`sift_scope_key_cube_mask_stored`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_scope_key_cube_mask_stored(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_key_cube_mask_stored(m, r, month, need, out, o, eb)
        })
    }
}

/// Reads stored key cube (`sift_scope_key_cube`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_key_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_key_cube(m, r, month, out, o, eb)
        })
    }
}

/// Reads stored L1 node cube (`sift_scope_node_cube`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_node_cube(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_node_cube(m, n, month, out, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads stored L0 slice cube (`sift_scope_slice_cube`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe fn sift_scope_slice_cube(
    m: *const SiftScopeMetaC,
    slice_id: u32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_slice_cube(m, slice_id, out, o, eb)
        })
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Reads stored year cube (`sift_scope_key_year_cube`).
///
/// # Safety
/// Pointers must be valid per C contract.
pub(crate) unsafe extern "C" fn sift_scope_key_year_cube(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    distinct: bool,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_key_year_cube(m, key_ord, year, distinct, out, o, eb)
        })
    }
}

/// Reads stored day-range cube (`sift_scope_key_dayrange_cube_stored`).
///
/// # Safety
/// Pointers must be valid per C contract.
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_scope_key_dayrange_cube_stored(
    m: *const SiftScopeMetaC,
    key_ord: u32,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    // SAFETY: delegates via `rs_out`.
    unsafe {
        rs_out(false, |o, eb| {
            sift_rs_f2a_scope_key_dayrange_cube_stored(m, key_ord, lo_day, hi_day, out, o, eb)
        })
    }
}
