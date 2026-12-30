#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use core::ptr;
#[inline]
pub fn sift_f2a_scope_l1_can_serve(meta: &SiftScopeMetaC, q: &SiftScopeQueryNeedsC) -> bool {
    let m = meta;
    if (m.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 {
        return true;
    }
    !q.distinct && q.has_need && q.need.dim_mask == 0
}
#[inline]
pub unsafe fn sift_f2a_ent_live(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    row_ord: u32,
    live_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *live_out = true;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (*ent).live
        {
            *live_out = sift_pg_base::pg::pg_try_call(|| f((*ent).arg, gidx, row_ord))?;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_meta_excl_covered(e: *const sift_abi::HostScopeEntity) -> bool {
    unsafe {
        let ent = e.cast::<SiftScopeEntityC>();
        !ent.is_null() && (*ent).meta_excl_covered
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_ring_zone(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    ring: u32,
    zmin: &mut i64,
    zmax: &mut i64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (*ent).ring_zone
        {
            let (mut lo, mut hi) = (0i64, 0i64);
            let ok = sift_pg_base::pg::pg_try_call(|| {
                f((*ent).arg, gidx, ring, &raw mut lo, &raw mut hi)
            })?;
            *ok_out = ok;
            if ok {
                *zmin = lo;
                *zmax = hi;
            }
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_scan_ring(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    ring: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (*ent).scan_ring
        {
            *n_out = sift_pg_base::pg::pg_try_call(|| {
                f((*ent).arg, gidx, ring, impure, key, lo, hi, out)
            })?;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_scan_stride(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    stride: u32,
    impure: bool,
    key: i64,
    out: *mut SiftScopeNewestC,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = 0;
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (*ent).scan_stride
        {
            *n_out =
                sift_pg_base::pg::pg_try_call(|| f((*ent).arg, gidx, stride, impure, key, out))?;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_meta_topk_full(
    meta: *const SiftScopeMetaC,
    hdr_flags: &mut u32,
    ntopk_rings: &mut u32,
    topk_packed: &mut bool,
    reserved0: &mut u64,
    topk_sec: &mut *const SiftScopeSectionC,
    monthmap_sec: &mut *const SiftScopeSectionC,
    l2_sec: &mut *const SiftScopeSectionC,
) {
    unsafe {
        let m = &*meta;
        *hdr_flags = m.hdr.flags;
        *ntopk_rings = m.ntopk_rings;
        *topk_packed = m.topk_packed;
        *reserved0 = m.hdr.reserved[0];
        *topk_sec = &raw const m.topk;
        *monthmap_sec = &raw const m.monthmap;
        *l2_sec = &raw const m.l2;
    }
}
#[inline]
pub fn sift_f2a_monthmap_offset(meta: &SiftScopeMetaC, r: &SiftScopeL2RootC) -> u64 {
    let (m, rr) = (meta, r);
    if (m.hdr.flags & SIFT_SMETA_OFF64) != 0 {
        (u64::from(rr.reserved1[1] as u32) << 32) | u64::from(rr.monthmap_off)
    } else {
        u64::from(rr.monthmap_off)
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_rings_info(
    spec: *const SiftScopeBuildSpecC,
    member_leaf: &mut i16,
    time_leaf: &mut i16,
) {
    unsafe {
        let sp = &*spec;
        *member_leaf = sp.member_leaf;
        *time_leaf = sp.time_leaf;
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_rings_set(
    spec: *mut SiftScopeBuildSpecC,
    nrings: u8,
    extra: *const i16,
) {
    unsafe {
        let sp = &mut *spec;
        sp.ntopk_rings = nrings;
        sift_pg_base::guard::copy_opt(extra, sp.extra_leaf.as_mut_ptr(), sp.extra_leaf.len());
    }
}
#[inline]
pub fn sift_f2a_spec_pool_info(
    spec: &SiftScopeBuildSpecC,
    pool_limit: &mut u64,
    pool_budget: &mut *mut c_void,
) {
    let sp = spec;
    *pool_limit = sp.pool_limit;
    *pool_budget = sp.pool_budget.cast();
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_member_hash(member: i64) -> u64 => hash_bytes_uint32_extended(member as u32, (member >> 32) as u64);
}
#[inline]
pub unsafe fn sift_f2a_call_void_cb(
    cb: *const c_void,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut u8) = crate::cast_fn_ptr(cb);
        sift_pg_base::pg::pg_try_call(|| f(arg.cast()))
    }
}
#[inline]
pub unsafe fn sift_f2a_map_meas_read(
    map_meas: *mut c_void,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_map_meas_read(
                map_meas.cast(),
                sec.cast(),
            )
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_base_bins_read(
    base_bins: *mut c_void,
    map_meas: *const c_void,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_base_bins_read(
                base_bins.cast(),
                map_meas.cast_mut().cast(),
                sec.cast(),
            )
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_list_meas_read(
    meta: *mut SiftScopeMetaC,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_f2_storage::storage::root::scope_api::sift_scope_list_meas_read(
                meta.cast(),
                sec.cast(),
            )
        })?;
        Ok(())
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_colz_require_lz4(what: *const c_char) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::memory_context::sift_pg_colz_require(i32::from(SIFT_CC_ALG_LZ4), what,);
}
#[inline]
pub unsafe fn sift_f2a_scope_key_cube_mask(
    meta: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object::gidx::sift_rs_f2a_scope_key_cube_mask_stored(
            meta, r, month, need, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_node_cube_needs(
    meta: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object::gidx::sift_rs_f2a_scope_node_cube_needs_stored(
            meta, n, month, distinct, dim_bins, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_slice_cube_needs(
    meta: *const SiftScopeMetaC,
    slice_id: u32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object::query::sift_rs_f2a_scope_slice_cube_needs_stored(
            meta, slice_id, distinct, dim_bins, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_key_year_cube_mask(
    meta: *const SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st = crate::f2::cube::object::query::sift_rs_f2a_scope_key_year_cube_mask_stored(
            meta, key_ord, year, need, out, ok_out,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
#[inline]
pub fn sift_f2a_derived_classify_leaf_full(
    has_derived: bool,
    live_enabled: bool,
    has_dv_delta: bool,
    baseline_valid: bool,
    delta_bounded: bool,
) -> u32 {
    let inp = crate::f2::preagg::common::CSiftDerivedLeafInput {
        pruned: false,
        has_derived,
        live_enabled,
        has_prior_cd: false,
        cd_matches: false,
        prior_cd_ready: false,
        has_col_delta: false,
        has_dv_delta,
        has_rel_edit: false,
        baseline_valid,
        delta_bounded,
    };
    crate::f2::preagg::common::sift_derived_classify_leaf(&inp)
}
#[inline]
pub unsafe fn sift_f2a_ent_dead_rows(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = &*e.cast::<SiftScopeEntityC>();

        sift_pg_base::pg::pg_try_call(|| {
            if let Some(f) = ent.dead_rows {
                f(ent.arg, gidx, rows, map_out);
            }
        })
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_cube(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map_out: &mut *const SiftScopeDictMapC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut has_cb = false;
        sift_f2a_ent_granule_cube_opt(e, gidx, month, out, map_out, &mut has_cb, ok_out)
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_cube_opt(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map_out: *mut *const SiftScopeDictMapC,
    has_cb_out: &mut bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = e.cast::<SiftScopeEntityC>();
        *ok_out = false;
        if !ent.is_null()
            && let Some(f) = (*ent).granule_cube
        {
            *has_cb_out = true;
            let ok = sift_pg_base::pg::pg_try_call(|| f((*ent).arg, gidx, month, out, map_out))?;
            *ok_out = ok;
        } else {
            *has_cb_out = false;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_gone_cube(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    what_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = e.cast::<SiftScopeEntityC>();
        *what_out = if !ent.is_null()
            && let Some(f) = (*ent).gone_cube
        {
            sift_pg_base::pg::pg_try_call(|| f((*ent).arg, key, month, out))?
        } else {
            crate::scope::store::over::dv::SIFT_GONE_MANY as u32
        };
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_any_dirty(
    e: *const sift_abi::HostScopeEntity,
    has_cb_out: &mut bool,
    dirty_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ent = e.cast::<SiftScopeEntityC>();
        if !ent.is_null()
            && let Some(f) = (*ent).any_dirty
        {
            *has_cb_out = true;
            *dirty_out = true;
            *dirty_out = sift_pg_base::pg::pg_try_call(|| f((*ent).arg))?;
        } else {
            *has_cb_out = false;
            *dirty_out = true;
        }
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_added_months(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    months_out: *mut *const i32,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *months_out = ptr::null();
        super::core::ent_call_opt_u32(
            e,
            |ent| ent.added_months,
            |f, a| f(a, key, months_out),
            n_out,
        )
    }
}
#[inline]
pub unsafe fn sift_f2a_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_mem_allocset_exact_create(parent, name)
        })?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_caps(
    src: *const SiftScopeGranSourceC,
    has_rows: &mut bool,
    has_cube: &mut bool,
) {
    unsafe {
        if src.is_null() {
            *has_rows = false;
            *has_cube = false;
        } else {
            let s = &*src;
            *has_rows = !s.rows.is_null();
            *has_cube = !s.cube.is_null();
        }
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_cube(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    gran_cx: *mut HostMemCtx,
    gc: *mut SiftScopeGranCubeC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut u8, u32, *mut SiftScopeGranCubeC) =
            crate::cast_fn_ptr((*src).cube);
        super::build::gran_src_in_ctx(gran_cx, || f((*src).arg.cast(), gidx, gc))
    }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_rows(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    gran_cx: *mut HostMemCtx,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(
            *mut c_void,
            u32,
            *mut SiftScopeRowsFullC,
            *mut *const SiftScopeDictMapC,
        ) = crate::cast_fn_ptr((*src).rows);
        super::build::gran_src_in_ctx(gran_cx, || f((*src).arg, gidx, rows, map_out))
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_sub_info(
    spec: *const SiftScopeBuildSpecC,
    shape: &mut SiftScopeShapeC,
    old_src: &mut *const crate::cube::abi::SiftScopeGranSourceC,
    bin_cut: &mut *const [f64; 2],
    retired_lossless: &mut bool,
) {
    unsafe {
        let sp = &*spec;
        *shape = sp.shape;
        *old_src = sp.old_src;
        *bin_cut = sp.bin_cut.as_ptr();
        *retired_lossless = sp.retired_lossless;
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_row_delta_info(
    spec: *const SiftScopeBuildSpecC,
    shape: &mut SiftScopeShapeC,
    bin_cut: &mut *const [f64; 2],
    taken_src: &mut *const crate::cube::abi::SiftScopeGranSourceC,
    moves: &mut bool,
) {
    unsafe {
        let sp = &*spec;
        *shape = sp.shape;
        *bin_cut = sp.bin_cut.as_ptr();
        *taken_src = sp.taken_src;
        *moves = sp.moves;
    }
}
#[inline]
pub unsafe fn sift_f2a_call_dset_gone(
    gone: *const SiftDsetGoneC,
    d: u32,
    id: i64,
    month: i32,
    part_id: u64,
    res_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g = &*gone;
        *res_out = sift_pg_base::pg::pg_try_call(|| (g.fn_ptr)(g.arg, d, id, month, part_id))?;
        Ok(())
    }
}
#[inline]
pub unsafe fn sift_f2a_refresh_job_row_delta_info(
    job: *mut RustRefreshJob,
    sub_granules_ptr: &mut *mut u64,
    new_l0_slices: &mut u32,
) {
    unsafe {
        let j = &mut *job;
        *sub_granules_ptr = &raw mut j.sub_granules;
        *new_l0_slices = j.new_l0_slices;
    }
}
#[inline]
pub fn sift_f2a_refresh_job_row_delta_update(
    job: &mut RustRefreshJob,
    add_exact_hits: u64,
    set_new_l0: bool,
    new_l0_slices: u32,
) {
    let j = &mut *job;
    j.exact_posting_hit_granules += add_exact_hits;
    if set_new_l0 {
        j.new_l0_slices = new_l0_slices;
    }
}
