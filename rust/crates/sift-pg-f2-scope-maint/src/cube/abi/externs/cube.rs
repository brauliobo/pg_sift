#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::cube::abi::*;
use sift_pg_sys::pg::hash_bytes_uint32_extended;
#[inline]
pub fn sift_f2a_scope_l1_can_serve(meta: &SiftScopeMetaC, q: &SiftScopeQueryNeedsC) -> bool {
    let m = meta;
    if (m.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 {
        return true;
    }
    !q.distinct && q.has_need && q.need.dim_mask == 0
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
pub unsafe fn sift_f2a_spec_rings_info(spec: *const SiftScopeBuildSpecC, member_leaf: &mut i16, time_leaf: &mut i16) {
    unsafe {
        let sp = &*spec;
        *member_leaf = sp.member_leaf;
        *time_leaf = sp.time_leaf;
    }
}
#[inline]
pub unsafe fn sift_f2a_spec_rings_set(spec: *mut SiftScopeBuildSpecC, nrings: u8, extra: *const i16) {
    unsafe {
        let sp = &mut *spec;
        sp.ntopk_rings = nrings;
        sift_pg_base::guard::copy_opt(extra, sp.extra_leaf.as_mut_ptr(), sp.extra_leaf.len());
    }
}
#[inline]
pub fn sift_f2a_spec_pool_info(spec: &SiftScopeBuildSpecC, pool_limit: &mut u64, pool_budget: &mut *mut c_void) {
    let sp = spec;
    *pool_limit = sp.pool_limit;
    *pool_budget = sp.pool_budget.cast();
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_member_hash(member: i64) -> u64 => hash_bytes_uint32_extended(member as u32, (member >> 32) as u64);
}
#[inline]
pub unsafe fn sift_f2a_call_void_cb(cb: *const c_void, arg: *mut c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut u8) = crate::cast_fn_ptr(cb);
        sift_pg_base::pg::pg_try_call(|| f(arg.cast()))
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2a_colz_require_lz4(what: *const c_char) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::memory_context::sift_pg_colz_require(i32::from(SIFT_CC_ALG_LZ4), what,);
}
#[inline]
pub unsafe fn sift_f2a_scope_key_cube_mask(
    meta: &SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let st =
            crate::f2::cube::object::gidx::sift_rs_f2a_scope_key_cube_mask_stored(meta, r, month, need, out, ok_out);
        f2a_fit_cube_if_ok(meta, out, ok_out, st)
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_node_cube_needs(
    meta: &SiftScopeMetaC,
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
    meta: &SiftScopeMetaC,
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
    meta: &SiftScopeMetaC,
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
pub unsafe fn sift_f2a_allocset_exact_create(
    parent: &HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = sift_pg_base::pg::pg_try_call(|| crate::host::sift_mem_allocset_exact_create(parent.as_ptr(), name))?;
        Ok(())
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
