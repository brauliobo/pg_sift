use crate::cube::abi::SiftScopeGranSourceC;
use crate::f2::cube::abi::{SiftScopeDirtyC, SiftScopePairMapC};
use crate::scope::store::added_rows::CSiftF2ScopeAdded;
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::over::core::CSiftF2ScopeCell;
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::types::CGenMap;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
pub(crate) unsafe fn sift_pg_over_cached_slab_cells(
    p: &CScopeParts,
    cslab_idx: u32,
    grp: *const *const CSiftF2ScopeAdded,
    cnt: i32,
    rows: *const CSiftF2ScopeAdded,
    leaves: *const i32,
    nl: i32,
    cells: *mut CSiftF2ScopeCell,
    out_cx: &sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let added = p.added.get();
            let cslab = (*added).cslabs.add(cslab_idx as usize);
            crate::scope::store::over::delta_rt::sift_f2s_cached_slab_cells(
                p,
                &*cslab,
                grp.cast(),
                cnt,
                rows.cast(),
                leaves,
                nl,
                cells.cast(),
                out_cx,
            );
        })
    }
}
/* ---- Scan / Build / Bridge / W4 / V3 / Pck2 Bridges ---- */
pub(crate) unsafe fn sift_pg_scan_parts_new(
    rel: &HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    heap: &HostRel,
    cfg: *const c_void,
    snap: &sift_abi::HostSnap,
    pm: *mut c_void,
    cap: i32,
    out: &mut *mut crate::scope::store::structs::CScopeParts,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::scope::store::ent_rt::sift_f2s_parts_new(rel, &mut *store, heap, &*cfg.cast(), snap, pm, cap)
                .cast()
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_scan_granule_done(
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
pub(crate) unsafe fn sift_pg_scan_sibling_preagg_open(
    heap: &HostRel,
    rel: &HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg: *const crate::scope::store::cfg::structs::CScopeCfgFull,
    excl_leaf: i32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::scope::store::sibling_preagg_rt::sift_f2s_sibling_preagg_open(
                Some(heap),
                Some(rel),
                store.cast(),
                cfg.cast(),
                excl_leaf,
            )
            .cast()
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_scan_build_try_preagg(
    b: *mut crate::cube::abi::RustScopeBuild,
    src: &SiftScopeGranSourceC,
    g: u32,
    ng: u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *ok_out = crate::f2::cube::api_build::sift_scope_build_try_preagg_part(b, src, g, ng)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_scan_build_on_granule(
    b: *mut crate::cube::abi::RustScopeBuild,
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
            crate::f2::cube::api_build::sift_scope_build_set_list_cube(b, data, len, mdata, mlen);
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
pub(crate) unsafe fn sift_pg_bridge_coverage(
    base: Option<&sift_abi::HostRel>,
    ret: *const u64,
    nret: u32,
    live: *const CGenMap,
    nm: *const CGenMap,
    cov: *mut CGenMap,
    ur: &mut u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        use sift_pg_base::guard::opt_slice;
        *ok_out = false;
        *ok_out = crate::scope::store::bridge_rt::sift_f2s_bridge_coverage(
            base,
            opt_slice(ret, nret as usize),
            opt_slice((*live).gen_arr, ((*live).mask + 1) as usize),
            opt_slice((*nm).gen_arr, ((*nm).mask + 1) as usize),
            &mut *cov,
            ur,
        )?;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_meta_map(
    m: *const crate::cube::abi::SiftScopeMetaC,
    out: *mut CGenMap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::scope::store::cur_rt::sift_f2s_meta_map(&*m, &mut *out);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_gen_map_init(gm: *mut CGenMap, cap: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            (*gm).init(cap);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_scope_dirty_fast(
    meta: *const c_void,
    edits: *mut SiftScopePairMapC,
    members: *const i64,
    nm: u32,
    dirty_out: &mut *mut SiftScopeDirtyC,
    nd_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *dirty_out = ptr::null_mut();
        *nd_out = 0;
        crate::scope::store::pg::pg_try_copy(|| {
            *nd_out = crate::f2::cube::api_io::sift_scope_dirty_fast(&*meta.cast(), edits, members, nm, dirty_out)
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w4_granule_elems(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, g: u32, want: *const bool, parent: i32, child: i32, out: &mut *mut CSiftStrCell, n_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::cfg::maps::sift_rs_f2b_granule_elems(sift_pg_base::pg::held(rel), &mut *part, g, want, parent, child, n_out, out);
    pub(crate) sift_pg_w4_slot_exc(p: &CScopeParts, s: &CScopeSlot, out: &mut *const CVariantExcSummary, n_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *out = crate::scope::store::slot_rt::sift_f2s_slot_exc(p, s, n_out) });
    pub(crate) sift_pg_w4_slot_zone_flags(p: &CScopeParts, s: &CScopeSlot, leaf: i32, g: u32, flags_out: &mut u32) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *flags_out = crate::scope::store::slot_meta_rt::sift_f2s_slot_zone(p, s, leaf, g).flags });
    pub(crate) sift_pg_w4_slot_granule_cols(p: &CScopeParts, s: &CScopeSlot, g: u32, want: *const bool, gd_out: *mut CSiftGranuleDesc, rec_out: &mut *mut c_char) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *rec_out = crate::scope::store::slot_rt::sift_f2s_slot_granule_cols(p, s, g, want, &mut *gd_out) });
}
#[inline]
pub(crate) unsafe fn sift_pg_v3_prebuilt_open(
    rel: &HostRel,
    ord: i32,
    old: *mut c_void,
) -> Result<bool, sift_host::SiftError> {
    let mut found = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            found = crate::scope::store::cur_rt::sift_f2s_prebuilt(rel, ord, &mut *old.cast())
        })
    }?;
    Ok(found)
}
