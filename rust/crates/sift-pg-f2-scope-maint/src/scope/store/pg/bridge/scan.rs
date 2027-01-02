use crate::cube::abi::SiftScopeGranSourceC;
use crate::f2::cube::abi::{SiftScopeDirtyC, SiftScopePairMapC};

use crate::scope::store::map_cells::CSiftStrCell;

use crate::scope::store::structs::{CScopeParts, CScopeSlot};

use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
#[inline]
pub(crate) fn sift_pg_scan_granule_done(
    p: &crate::scope::store::structs::CScopeParts,
    s: &CScopeSlot,
    gi: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::build_rt::sift_f2s_granule_done(p, s, gi);
        })
    }
}
#[inline]
pub(crate) fn sift_pg_scan_sibling_preagg_open(
    heap: &HostRel,
    rel: &HostRel,
    store: &mut sift_pg_table::types::CSiftF2Store,
    cfg: &crate::scope::store::cfg::structs::CScopeCfgFull,
    excl_leaf: i32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::scope::store::sibling_preagg_rt::sift_f2s_sibling_preagg_open(
                Some(heap),
                Some(rel),
                ptr::from_mut(store).cast(),
                ptr::from_ref(cfg).cast(),
                excl_leaf,
            )
            .cast()
        })
    }
}
#[inline]
pub(crate) fn sift_pg_scan_build_try_preagg(
    b: &mut crate::cube::abi::RustScopeBuild,
    src: &SiftScopeGranSourceC,
    g: u32,
    ng: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = crate::scope::store::pg::pg_try_copy(|| {
            crate::cube::build_preagg::sift_rs_f2a_scope_build_try_preagg_part(b, src, g, ng)
        })??;
        Ok(())
    }
}
#[inline]
pub(crate) fn sift_pg_scan_build_on_granule(
    b: &mut crate::cube::abi::RustScopeBuild,
    src: &SiftScopeGranSourceC,
    g: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::cube::api::sift_scope_build_on_granule(b, src, g);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_build_set_list_cube(
    b: *mut crate::cube::abi::RustScopeBuild,
    data: *const c_char,
    len: u64,
    mdata: *const c_char,
    mlen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::cube::api_build::sift_scope_build_set_list_cube(b.as_mut(), data, len, mdata, mlen);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_w4_build_seed_strs(
    b: &mut crate::cube::abi::RustScopeBuild,
    strs: *const *const c_char,
    lens: *const u32,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::cube::api_build::sift_scope_build_seed_strs(b, strs, lens, n);
        })
    }
}
#[inline]
pub(crate) fn sift_pg_scope_dirty_fast(
    meta: &crate::f2::cube::abi::SiftScopeMetaC,
    edits: &mut SiftScopePairMapC,
    members: &[i64],
    dirty_out: &mut *mut SiftScopeDirtyC,
    nd_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dirty_out = ptr::null_mut();
        *nd_out = 0;
        crate::scope::store::pg::pg_try_copy(|| {
            *nd_out = crate::f2::cube::api_io::sift_scope_dirty_fast(
                meta,
                edits,
                members.as_ptr(),
                members.len() as u32,
                dirty_out,
            )
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w4_granule_elems(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, g: u32, want: *const bool, parent: i32, child: i32, out: &mut *mut CSiftStrCell, n_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::cfg::maps::sift_rs_f2b_granule_elems(sift_pg_base::pg::held(rel), &mut *part, g, sift_pg_base::guard::opt_slice(want, (*part).hdr().ncols as usize), parent, child, n_out, out);
    pub(crate) sift_pg_w4_slot_zone_flags(p: &CScopeParts, s: &CScopeSlot, leaf: i32, g: u32, flags_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *flags_out = crate::scope::store::slot_meta_rt::sift_f2s_slot_zone(p, s, leaf, g).flags });
    pub(crate) sift_pg_w4_slot_granule_cols(p: &CScopeParts, s: &CScopeSlot, g: u32, want: *const bool, gd_out: *mut CSiftGranuleDesc, rec_out: &mut *mut c_char) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *rec_out = crate::scope::store::slot_rt::sift_f2s_slot_granule_cols(p, s, g, sift_pg_base::guard::opt_slice(want, p.f2_store().ncols.max(1) as usize), &mut *gd_out) });
}
#[inline]
pub(crate) fn sift_pg_v3_prebuilt_open(
    rel: &HostRel,
    ord: i32,
    old: &mut crate::cube::abi::SiftScopeMetaC,
) -> Result<bool, sift_host::SiftError> {
    let mut found = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| found = crate::scope::store::cur_rt::sift_f2s_prebuilt(rel, ord, old))
    }?;
    Ok(found)
}
