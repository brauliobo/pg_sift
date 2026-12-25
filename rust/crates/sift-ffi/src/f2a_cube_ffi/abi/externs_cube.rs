//! Cube/entity/build PG leaf wrappers for `f2a_cube_ffi` backed by `sift_f2a_pg_op` / `sift_f2a_pg_query`
//! and Rust-owned `RustScopeBuild` / `RustRefreshJob` / `RustPcwPools`.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ptr;

use super::*;
use crate::f2a_cube_ffi::{palloc, set_err};
use crate::r3_core_ffi::memtrack::sift_mem_end;

#[inline]
pub unsafe fn sift_f2a_scope_l1_can_serve(
    meta: *const c_void,
    q: *const SiftScopeQueryNeedsC,
) -> bool {
    unsafe {
        let m = &*meta.cast::<SiftScopeMetaC>();
        if (m.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) == 0 {
            return true;
        }
        !q.is_null() && !(*q).distinct && (*q).has_need && (*q).need.dim_mask == 0
    }
}

#[inline]
pub unsafe fn sift_f2a_ent_live(
    e: *const c_void,
    gidx: u32,
    row_ord: u32,
    live_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 8;
    a.n[1] = gidx;
    a.n[2] = row_ord;
    a.p[0] = e.cast_mut();
    let st = unsafe { f2a_op(13, &mut a, err) };
    unsafe { *live_out = if st == SiftStatus::Ok { a.b[0] } else { true } };
    st
}

#[inline]
pub unsafe fn sift_f2a_ent_meta_excl_covered(e: *const c_void) -> bool {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 3;
    a.p[0] = e.cast_mut();
    unsafe { f2a_q(5, &mut a) };
    a.b[0]
}

#[inline]
pub unsafe fn sift_f2a_ent_ring_zone(
    e: *const c_void,
    gidx: u32,
    ring: u32,
    zmin: *mut i64,
    zmax: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 9;
    a.n[1] = gidx;
    a.n[2] = ring;
    a.p[0] = e.cast_mut();
    let st = unsafe { f2a_op(13, &mut a, err) };
    unsafe {
        *ok_out = st == SiftStatus::Ok && a.b[0];
        if *ok_out {
            *zmin = a.i[0];
            *zmax = a.i[1];
        }
    }
    st
}

#[inline]
#[inline]
unsafe fn ent_scan_common(
    sub: u32,
    e: *const c_void,
    gidx: u32,
    slot: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs {
        n: [sub, gidx, slot, 0, 0, 0],
        b: [impure, false, false, false],
        i: [key, lo, hi, 0],
        ..SiftF2aPgArgs::default()
    };
    (a.p[0], a.p[1]) = (e.cast_mut(), out.cast());
    unsafe { f2a_op_u32(13, a, 3, n_out, err) }
}

pub unsafe fn sift_f2a_ent_scan_ring(
    e: *const c_void,
    gidx: u32,
    ring: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ent_scan_common(10, e, gidx, ring, impure, key, lo, hi, out, n_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_ent_scan_stride(
    e: *const c_void,
    gidx: u32,
    stride: u32,
    impure: bool,
    key: i64,
    out: *mut SiftScopeNewestC,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ent_scan_common(11, e, gidx, stride, impure, key, 0, 0, out, n_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_meta_topk_full(
    meta: *const c_void,
    hdr_flags: *mut u32,
    ntopk_rings: *mut u32,
    topk_packed: *mut bool,
    reserved0: *mut u64,
    topk_sec: *mut *const SiftScopeSectionC,
    monthmap_sec: *mut *const SiftScopeSectionC,
    l2_sec: *mut *const SiftScopeSectionC,
) {
    unsafe {
        let m = &*meta.cast::<SiftScopeMetaC>();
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
pub unsafe fn sift_f2a_monthmap_offset(meta: *const c_void, r: *const SiftScopeL2RootC) -> u64 {
    unsafe {
        let m = &*meta.cast::<SiftScopeMetaC>();
        let rr = &*r;
        if (m.hdr.flags & SIFT_SMETA_OFF64) != 0 {
            (u64::from(rr.reserved1[1] as u32) << 32) | u64::from(rr.monthmap_off)
        } else {
            u64::from(rr.monthmap_off)
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_spec_rings_info(
    spec: *const c_void,
    member_leaf: *mut i16,
    time_leaf: *mut i16,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *member_leaf = sp.member_leaf;
        *time_leaf = sp.time_leaf;
    }
}

#[inline]
pub unsafe fn sift_f2a_spec_rings_set(spec: *mut c_void, nrings: u8, extra: *const i16) {
    unsafe {
        let sp = &mut *spec.cast::<SiftScopeBuildSpecC>();
        sp.ntopk_rings = nrings;
        ptr::copy_nonoverlapping(extra, sp.extra_leaf.as_mut_ptr(), sp.extra_leaf.len());
    }
}

#[inline]
pub unsafe fn sift_f2a_spec_pool_info(
    spec: *const c_void,
    pool_limit: *mut u64,
    pool_budget: *mut *mut c_void,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *pool_limit = sp.pool_limit;
        *pool_budget = sp.pool_budget.cast();
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_job_kept_info(
    job: *mut c_void,
    kept_pool: *mut *mut c_void,
    shape: *mut SiftScopeShapeC,
    plans: *mut *mut SiftKeyPlanC,
    nplans: *mut u32,
) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        *kept_pool = (&raw mut j.kept).cast();
        *shape = j.spec.shape;
        *plans = j.plans;
        *nplans = j.nplans;
    }
}

#[inline]
pub unsafe fn sift_f2a_member_hash(member: i64) -> u64 {
    unsafe { hash_bytes_uint32_extended(member as u32, (member >> 32) as u64) }
}

#[inline]
pub unsafe fn sift_f2a_call_void_cb(
    cb: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.p[0] = cb.cast_mut();
    a.p[1] = arg;
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_map_meas_read(
    map_meas: *mut c_void,
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 0;
    a.p[0] = map_meas;
    a.p[1] = sec.cast_mut().cast();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_base_bins_read(
    base_bins: *mut c_void,
    map_meas: *const c_void,
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.p[0] = base_bins;
    a.p[1] = map_meas.cast_mut();
    a.p[2] = sec.cast_mut().cast();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_list_meas_read(
    meta: *mut SiftScopeMetaC,
    sec: *const SiftScopeSectionC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.p[0] = meta.cast();
    a.p[1] = sec.cast_mut().cast();
    let st = unsafe { f2a_op(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_colz_require_lz4(what: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 7;
    a.p[0] = what.cast_mut().cast();
    unsafe { f2a_op(15, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_scope_key_cube_mask(
    meta: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_key_cube_mask_stored(
            meta, r, month, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2a_cube_ffi::object::gidx::sift_rs_f2a_scope_node_cube_needs_stored(
            meta, n, month, distinct, dim_bins, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2a_cube_ffi::object::query::sift_rs_f2a_scope_slice_cube_needs_stored(
            meta, slice_id, distinct, dim_bins, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2a_cube_ffi::object::query::sift_rs_f2a_scope_key_year_cube_mask_stored(
            meta, key_ord, year, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
    }
}

#[inline]
pub unsafe fn sift_f2a_derived_classify_leaf_full(
    has_derived: bool,
    live_enabled: bool,
    has_dv_delta: bool,
    baseline_valid: bool,
    delta_bounded: bool,
) -> u32 {
    let inp = crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftDerivedLeafInput {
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
    crate::f2e_f2agg_ffi::preagg_core_ffi::host::sift_derived_classify_leaf(&inp)
}

#[inline]
pub unsafe fn sift_f2a_ent_dead_rows(
    e: *const c_void,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 12;
    a.n[1] = gidx;
    a.p[0] = e.cast_mut();
    a.p[1] = rows.cast();
    a.p[2] = map_out.cast();
    unsafe { f2a_op(13, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_ent_granule_cube(
    e: *const c_void,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map_out: *mut *const SiftScopeDictMapC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut has_cb = false;
    unsafe { sift_f2a_ent_granule_cube_opt(e, gidx, month, out, map_out, &mut has_cb, ok_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_ent_granule_cube_opt(
    e: *const c_void,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map_out: *mut *const SiftScopeDictMapC,
    has_cb_out: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 13;
    a.n[1] = gidx;
    a.i[0] = i64::from(month);
    a.p[0] = e.cast_mut();
    a.p[1] = out.cast();
    a.p[2] = map_out.cast();
    let st = unsafe { f2a_op(13, &mut a, err) };
    unsafe { (*has_cb_out, *ok_out) = (a.b[1], st == SiftStatus::Ok && a.b[0]) };
    st
}

#[inline]
pub unsafe fn sift_f2a_ent_gone_cube(
    e: *const c_void,
    key: i64,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    what_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 14;
    a.i[0] = key;
    a.i[1] = i64::from(month);
    a.p[0] = e.cast_mut();
    a.p[1] = out.cast();
    let st = unsafe { f2a_op(13, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *what_out = a.n[2] };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_ent_any_dirty(
    e: *const c_void,
    has_cb_out: *mut bool,
    dirty_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 15;
    a.p[0] = e.cast_mut();
    let st = unsafe { f2a_op(13, &mut a, err) };
    unsafe {
        *has_cb_out = a.b[1];
        *dirty_out = if st == SiftStatus::Ok { a.b[0] } else { true };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_ent_added_months(
    e: *const c_void,
    key: i64,
    months_out: *mut *const i32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 16;
    a.i[0] = key;
    a.p[0] = e.cast_mut();
    a.p[1] = months_out.cast();
    unsafe { *months_out = ptr::null() };
    unsafe { f2a_op_u32(13, a, 2, n_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.p[0] = parent.cast();
    a.p[1] = name.cast_mut().cast();
    let st = unsafe { f2a_op(10, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p[2].cast() };
    }
    st
}

#[inline]
pub unsafe fn sift_f2a_gran_source_caps(
    src: *const c_void,
    has_rows: *mut bool,
    has_cube: *mut bool,
) {
    unsafe {
        if src.is_null() {
            *has_rows = false;
            *has_cube = false;
        } else {
            let s = &*src.cast::<SiftScopeGranSourceC>();
            *has_rows = !s.rows.is_null();
            *has_cube = !s.cube.is_null();
        }
    }
}

#[inline]
pub unsafe fn sift_f2a_gran_source_cube(
    src: *const c_void,
    gidx: u32,
    gran_cx: *mut HostMemCtx,
    gc: *mut SiftScopeGranCubeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.n[1] = gidx;
    a.p[0] = src.cast_mut();
    a.p[1] = gc.cast();
    a.p[2] = gran_cx.cast();
    unsafe { f2a_op(12, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_gran_source_rows(
    src: *const c_void,
    gidx: u32,
    gran_cx: *mut HostMemCtx,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 2;
    a.n[1] = gidx;
    a.p[0] = src.cast_mut();
    a.p[1] = rows.cast();
    a.p[2] = gran_cx.cast();
    a.p[3] = map_out.cast();
    unsafe { f2a_op(12, &mut a, err) }
}

#[inline]
pub unsafe fn sift_f2a_spec_sub_info(
    spec: *const c_void,
    shape: *mut SiftScopeShapeC,
    old_src: *mut *const c_void,
    bin_cut: *mut *const [f64; 2],
    retired_lossless: *mut bool,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
        *shape = sp.shape;
        *old_src = sp.old_src;
        *bin_cut = sp.bin_cut.as_ptr();
        *retired_lossless = sp.retired_lossless;
    }
}

#[inline]
pub unsafe fn sift_f2a_spec_row_delta_info(
    spec: *const c_void,
    shape: *mut SiftScopeShapeC,
    bin_cut: *mut *const [f64; 2],
    taken_src: *mut *const c_void,
    moves: *mut bool,
) {
    unsafe {
        let sp = &*spec.cast::<SiftScopeBuildSpecC>();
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
    res_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::default();
    a.n[0] = 1;
    a.n[1] = d;
    a.i[0] = id;
    a.i[1] = i64::from(month);
    a.u[0] = part_id;
    a.p[0] = gone.cast_mut().cast();
    unsafe { f2a_op_bool(15, a, res_out, err) }
}

#[inline]
pub unsafe fn sift_f2a_refresh_job_row_delta_info(
    job: *mut c_void,
    sub_granules_ptr: *mut *mut u64,
    new_l0_slices: *mut u32,
) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        *sub_granules_ptr = &raw mut j.sub_granules;
        *new_l0_slices = j.new_l0_slices;
    }
}

#[inline]
pub unsafe fn sift_f2a_refresh_job_row_delta_update(
    job: *mut c_void,
    add_exact_hits: u64,
    set_new_l0: bool,
    new_l0_slices: u32,
) {
    unsafe {
        let j = &mut *job.cast::<RustRefreshJob>();
        j.exact_posting_hit_granules += add_exact_hits;
        if set_new_l0 {
            j.new_l0_slices = new_l0_slices;
        }
    }
}
