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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[8, gidx, row_ord], &[e.cast_mut().cast()]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *live_out = if st == SiftStatus::Ok { a.b[0] } else { true };
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_meta_excl_covered(e: *const sift_abi::HostScopeEntity) -> bool {
    let mut a = SiftF2aPgArgs::new(&[3], &[e.cast_mut().cast()]);
    f2a_q(5, &mut a);
    a.b[0]
}
#[inline]
pub unsafe fn sift_f2a_ent_ring_zone(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    ring: u32,
    zmin: &mut i64,
    zmax: &mut i64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[9, gidx, ring], &[e.cast_mut().cast()]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    {
        *ok_out = st == SiftStatus::Ok && a.b[0];
        if *ok_out {
            *zmin = a.i[0];
            *zmax = a.i[1];
        }
    }
    st
}
struct EntScanCommonArgs<'a0, 'a1> {
    sub: u32,
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    slot: u32,
    impure: bool,
    key: i64,
    lo: i64,
    hi: i64,
    out: *mut SiftScopeNewestC,
    n_out: &'a0 mut u32,
    err: &'a1 mut SiftErrBuf,
}
#[inline]
unsafe fn ent_scan_common(
    EntScanCommonArgs {
        sub,
        e,
        gidx,
        slot,
        impure,
        key,
        lo,
        hi,
        out,
        n_out,
        err,
    }: EntScanCommonArgs<'_, '_>,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs {
        n: [sub, gidx, slot, 0, 0, 0],
        b: [impure, false, false, false],
        i: [key, lo, hi, 0],
        ..SiftF2aPgArgs::default()
    };
    (a.p[0], a.p[1]) = (e.cast_mut().cast(), out.cast());
    unsafe { f2a_op_u32(13, a, 3, n_out, err) }
}
#[derive(Debug)]
pub struct SiftF2aEntScanRingArgs<'a0, 'a1> {
    pub e: *const sift_abi::HostScopeEntity,
    pub gidx: u32,
    pub ring: u32,
    pub impure: bool,
    pub key: i64,
    pub lo: i64,
    pub hi: i64,
    pub out: *mut SiftScopeNewestC,
    pub n_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_f2a_ent_scan_ring(
    SiftF2aEntScanRingArgs {
        e,
        gidx,
        ring,
        impure,
        key,
        lo,
        hi,
        out,
        n_out,
        err,
    }: SiftF2aEntScanRingArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        ent_scan_common(EntScanCommonArgs {
            sub: 10,
            e,
            gidx,
            slot: ring,
            impure,
            key,
            lo,
            hi,
            out,
            n_out,
            err,
        })
    }
}
#[derive(Debug)]
pub struct SiftF2aEntScanStrideArgs<'a0, 'a1> {
    pub e: *const sift_abi::HostScopeEntity,
    pub gidx: u32,
    pub stride: u32,
    pub impure: bool,
    pub key: i64,
    pub out: *mut SiftScopeNewestC,
    pub n_out: &'a0 mut u32,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_f2a_ent_scan_stride(
    SiftF2aEntScanStrideArgs {
        e,
        gidx,
        stride,
        impure,
        key,
        out,
        n_out,
        err,
    }: SiftF2aEntScanStrideArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        ent_scan_common(EntScanCommonArgs {
            sub: 11,
            e,
            gidx,
            slot: stride,
            impure,
            key,
            lo: 0,
            hi: 0,
            out,
            n_out,
            err,
        })
    }
}
#[derive(Debug)]
pub struct SiftF2aMetaTopkFullArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub meta: *const SiftScopeMetaC,
    pub hdr_flags: &'a0 mut u32,
    pub ntopk_rings: &'a1 mut u32,
    pub topk_packed: &'a2 mut bool,
    pub reserved0: &'a3 mut u64,
    pub topk_sec: &'a4 mut *const SiftScopeSectionC,
    pub monthmap_sec: &'a5 mut *const SiftScopeSectionC,
    pub l2_sec: &'a6 mut *const SiftScopeSectionC,
}
#[inline]
pub unsafe fn sift_f2a_meta_topk_full(
    SiftF2aMetaTopkFullArgs {
        meta,
        hdr_flags,
        ntopk_rings,
        topk_packed,
        reserved0,
        topk_sec,
        monthmap_sec,
        l2_sec,
    }: SiftF2aMetaTopkFullArgs<'_, '_, '_, '_, '_, '_, '_>,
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
        ptr::copy_nonoverlapping(extra, sp.extra_leaf.as_mut_ptr(), sp.extra_leaf.len());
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
#[inline]
pub unsafe fn sift_f2a_member_hash(member: i64) -> u64 {
    unsafe { hash_bytes_uint32_extended(member as u32, (member >> 32) as u64) }
}
#[inline]
pub unsafe fn sift_f2a_call_void_cb(
    cb: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0], &[cb.cast_mut(), arg]);
    unsafe { f2a_op(15, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_map_meas_read(
    map_meas: *mut c_void,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[0], &[map_meas, sec.cast_mut().cast()]);
        let st = f2a_op(16, &mut a, err);
        if st == SiftStatus::Ok {
            *ok_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_base_bins_read(
    base_bins: *mut c_void,
    map_meas: *const c_void,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(
            &[1],
            &[base_bins, map_meas.cast_mut(), sec.cast_mut().cast()],
        );
        let st = f2a_op(16, &mut a, err);
        if st == SiftStatus::Ok {
            *ok_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_list_meas_read(
    meta: *mut SiftScopeMetaC,
    sec: *const SiftScopeSectionC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[2], &[meta.cast(), sec.cast_mut().cast()]);
        let st = f2a_op(16, &mut a, err);
        if st == SiftStatus::Ok {
            *ok_out = a.b[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_colz_require_lz4(what: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[7], &[what.cast_mut().cast()]);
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
        let st = crate::f2::cube::object::gidx::sift_rs_f2a_scope_key_cube_mask_stored(
            meta, r, month, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
    }
}
#[derive(Debug)]
pub struct SiftF2aScopeNodeCubeNeedsArgs<'a0> {
    pub meta: *const SiftScopeMetaC,
    pub n: *const SiftScopeL1NodeC,
    pub month: i32,
    pub distinct: bool,
    pub dim_bins: bool,
    pub out: *mut SiftScopeCubeAccC,
    pub ok_out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_f2a_scope_node_cube_needs(
    SiftF2aScopeNodeCubeNeedsArgs {
        meta,
        n,
        month,
        distinct,
        dim_bins,
        out,
        ok_out,
        err,
    }: SiftF2aScopeNodeCubeNeedsArgs<'_>,
) -> SiftStatus {
    unsafe {
        let st = crate::f2::cube::object::gidx::sift_rs_f2a_scope_node_cube_needs_stored(
            crate::f2::cube::object::gidx::SiftRsF2aScopeNodeCubeNeedsStoredArgs {
                m: meta,
                n,
                month,
                distinct,
                dim_bins,
                out,
                ok_out,
                err,
            },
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2::cube::object::query::sift_rs_f2a_scope_slice_cube_needs_stored(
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2::cube::object::query::sift_rs_f2a_scope_key_year_cube_mask_stored(
            meta, key_ord, year, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[12, gidx],
        &[e.cast_mut().cast(), rows.cast(), map_out.cast()],
    );
    unsafe { f2a_op(13, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_cube(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    map_out: &mut *const SiftScopeDictMapC,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut has_cb = false;
    unsafe {
        sift_f2a_ent_granule_cube_opt(SiftF2aEntGranuleCubeOptArgs {
            e,
            gidx,
            month,
            out,
            map_out,
            has_cb_out: &mut has_cb,
            ok_out,
            err,
        })
    }
}
#[derive(Debug)]
pub struct SiftF2aEntGranuleCubeOptArgs<'a0, 'a1> {
    pub e: *const sift_abi::HostScopeEntity,
    pub gidx: u32,
    pub month: i32,
    pub out: *mut SiftScopeCubeAccC,
    pub map_out: *mut *const SiftScopeDictMapC,
    pub has_cb_out: &'a0 mut bool,
    pub ok_out: *mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_cube_opt(
    SiftF2aEntGranuleCubeOptArgs {
        e,
        gidx,
        month,
        out,
        map_out,
        has_cb_out,
        ok_out,
        err,
    }: SiftF2aEntGranuleCubeOptArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(
            &[13, gidx],
            &[e.cast_mut().cast(), out.cast(), map_out.cast()],
        )
        .signed(&[i64::from(month)]);
        let st = f2a_op(13, &mut a, err);
        (*has_cb_out, *ok_out) = (a.b[1], st == SiftStatus::Ok && a.b[0]);
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_ent_gone_cube(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    what_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[14], &[e.cast_mut().cast(), out.cast()])
        .signed(&[key, i64::from(month)]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    if st == SiftStatus::Ok {
        *what_out = a.n[2];
    }
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_any_dirty(
    e: *const sift_abi::HostScopeEntity,
    has_cb_out: &mut bool,
    dirty_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[15], &[e.cast_mut().cast()]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *has_cb_out = a.b[1];
    *dirty_out = if st == SiftStatus::Ok { a.b[0] } else { true };
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_added_months(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    months_out: *mut *const i32,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftF2aPgArgs::new(&[16], &[e.cast_mut().cast(), months_out.cast()]).signed(&[key]);
    unsafe {
        *months_out = ptr::null();
        f2a_op_u32(13, a, 2, n_out, err)
    }
}
#[inline]
pub unsafe fn sift_f2a_allocset_exact_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[1], &[parent.cast(), name.cast_mut().cast()]);
    let st = unsafe { f2a_op(10, &mut a, err) };
    if st == SiftStatus::Ok {
        *out = a.p[2].cast();
    }
    st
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[1, gidx],
        &[src.cast_mut().cast(), gc.cast(), gran_cx.cast()],
    );
    unsafe { f2a_op(12, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_rows(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    gran_cx: *mut HostMemCtx,
    rows: *mut SiftScopeRowsFullC,
    map_out: *mut *const SiftScopeDictMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::granule_rows(src, gidx, rows, gran_cx, map_out);
    unsafe { f2a_op(12, &mut a, err) }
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftF2aPgArgs::new(&[1, d], &[gone.cast_mut().cast()])
        .unsigned(&[part_id])
        .signed(&[id, i64::from(month)]);
    unsafe { f2a_op_bool(15, a, res_out, err) }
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
