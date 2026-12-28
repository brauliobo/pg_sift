use crate::cube::abi::*;
use crate::f2::cube::{palloc, set_err};
pub use crate::pg::externs::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use core::ptr;
#[inline]
pub unsafe fn sift_f2a_bytes_read(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[], &[sec.cast_mut().cast(), dst]).unsigned(&[off, len]);
    unsafe { f2a_op(1, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_bytes_view(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    len: u64,
    owned: *mut *mut c_char,
    out_ptr: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a =
            SiftF2aPgArgs::new(&[], &[sec.cast_mut().cast(), owned.cast()]).unsigned(&[off, len]);
        let st = f2a_op(2, &mut a, err);
        if st == SiftStatus::Ok {
            *out_ptr = a.p[2].cast();
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_write(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    src: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[], &[out.cast(), src.cast_mut()]).unsigned(&[len]);
    unsafe { f2a_op(3, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_scope_write_pad(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[], &[out.cast()]);
    unsafe { f2a_op(4, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_call_keep_part(
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
    part_gen: u64,
    res_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        SiftF2aPgArgs::new(&[], &[(keep as usize) as *mut c_void, arg]).unsigned(&[part_gen]);
    let st = unsafe { f2a_op(5, &mut a, err) };
    if st == SiftStatus::Ok {
        *res_out = a.b[0];
    }
    st
}
#[derive(Debug)]
pub struct SiftF2aProbeMetaArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub probe: *const c_void,
    pub nsingle: &'a0 mut u32,
    pub repeat: &'a1 mut bool,
    pub has_multi: &'a2 mut bool,
    pub lazy_keys: &'a3 mut bool,
    pub first_multi: &'a4 mut i64,
    pub has_lower_bound: &'a5 mut bool,
    pub has_lookup_member: &'a6 mut bool,
    pub has_range_hits: &'a7 mut bool,
}
#[inline]
pub unsafe fn sift_f2a_probe_meta(
    SiftF2aProbeMetaArgs {
        probe,
        nsingle,
        repeat,
        has_multi,
        lazy_keys,
        first_multi,
        has_lower_bound,
        has_lookup_member,
        has_range_hits,
    }: SiftF2aProbeMetaArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) {
    let mut a = SiftF2aPgArgs::new(&[], &[probe.cast_mut()]);
    f2a_q(3, &mut a);
    *nsingle = a.n[0];
    *repeat = a.b[0];
    *has_multi = a.b[1];
    *lazy_keys = a.b[2];
    *first_multi = a.i[0];
    *has_lower_bound = (a.n[1] & 1) != 0;
    *has_lookup_member = (a.n[1] & 2) != 0;
    *has_range_hits = (a.n[1] & 4) != 0;
}
#[inline]
pub unsafe fn sift_f2a_probe_bump_lookups(probe: *mut c_void) {
    let mut a = SiftF2aPgArgs::new(&[], &[probe]).flags(&[false, false, false, true]);
    f2a_q(3, &mut a);
}
#[inline]
pub unsafe fn sift_f2a_probe_member_at(
    probe: *const c_void,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0, pos], &[probe.cast_mut(), out.cast()]);
    unsafe { f2a_op(7, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_probe_ordinal_at(
    probe: *const c_void,
    pos: u64,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[1], &[probe.cast_mut()]).unsigned(&[pos]);
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *out = a.n[2];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_key_at(
    probe: *const c_void,
    pos: u32,
    out: &mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[2, pos], &[probe.cast_mut()]);
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *out = a.i[0];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_lower_bound(
    probe: *const c_void,
    member: i64,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs::new(&[3], &[probe.cast_mut()]).signed(&[member]);
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            *out = a.n[2];
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_lookup_member(
    probe: *const c_void,
    member: i64,
    first: *mut u64,
    end: *mut u64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs {
            n: [4, 0, 0, 0, 0, 0],
            i: [member, 0, 0, 0],
            ..SiftF2aPgArgs::default()
        };
        a.p[0] = probe.cast_mut();
        let st = f2a_op(7, &mut a, err);
        if st == SiftStatus::Ok {
            (*first, *end, *found_out) = (a.u[0], a.u[1], a.b[0]);
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_probe_range_hits(
    probe: *const c_void,
    lo: i64,
    hi: i64,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftF2aPgArgs::new(&[5], &[probe.cast_mut()]).signed(&[lo, hi]);
    unsafe { f2a_op_bool(7, a, hit_out, err) }
}
#[inline]
pub unsafe fn sift_f2a_probe_close(probe: *mut c_void, err: &mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[6], &[probe]);
    unsafe { f2a_op(7, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_opt_dir_read_footer(
    opt_dir: *const c_void,
    expect_magic: u32,
    ft: *mut SiftScopeOptStreamFooterC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0, expect_magic], &[opt_dir.cast_mut(), ft.cast()]);
    let st = unsafe { f2a_op(11, &mut a, err) };
    if st == SiftStatus::Ok {
        *ok_out = a.b[0];
    }
    st
}
#[inline]
pub unsafe fn sift_f2a_opt_stream_verify_ranges(
    dir_sec: *const c_void,
    ft: *const SiftScopeOptStreamFooterC,
    pay_end: u64,
    off_out: *mut u64,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut a = SiftF2aPgArgs {
            n: [1, 0, 0, 0, 0, 0],
            u: [pay_end, 0, 0, 0, 0, 0],
            ..SiftF2aPgArgs::default()
        };
        (a.p[0], a.p[1]) = (dir_sec.cast_mut(), ft.cast_mut().cast());
        let st = f2a_op(11, &mut a, err);
        if st == SiftStatus::Ok {
            (*off_out, *ok_out) = (a.u[1], a.b[0]);
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2a_v3_key_is_part_local(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftF2aPgArgs::new(&[2, key_ord], &[meta.cast_mut().cast()]);
    unsafe { f2a_op_bool(11, a, out, err) }
}
#[inline]
pub unsafe fn sift_f2a_scope_excl_cube_mask(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_cube_mask_stored(
            meta, key_ord, month, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_excl_year_cube_mask(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    key_ord: u32,
    year: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = crate::f2::cube::object_excl::sift_rs_f2a_scope_excl_year_cube_mask_stored(
            meta, key_ord, year, need, out, ok_out, err,
        );
        f2a_fit_cube_if_ok(meta, out, ok_out, st, err)
    }
}
#[repr(C)]
struct V3ColCtx {
    parts: *mut SiftScopePartMapEntryC,
    owners: *mut u64,
    nparts: u32,
    cap: u32,
    collecting_owners: bool,
}
unsafe extern "C" fn v3_collect_append(arg: *mut c_void, bytes: *const c_void, n: u64) {
    unsafe {
        let c = &mut *arg.cast::<V3ColCtx>();
        let esz = if c.collecting_owners {
            core::mem::size_of::<u64>()
        } else {
            core::mem::size_of::<SiftScopePartMapEntryC>()
        };
        let add = (n as usize / esz) as u32;
        sift_f2a_phase_visit_v3(2);
        if add == 0 || c.nparts.saturating_add(add) > c.cap {
            return;
        }
        if c.collecting_owners {
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>(),
                c.owners.add(c.nparts as usize).cast::<u8>(),
                (add as usize) * esz,
            );
        } else {
            ptr::copy_nonoverlapping(
                bytes.cast::<u8>(),
                c.parts.add(c.nparts as usize).cast::<u8>(),
                (add as usize) * esz,
            );
        }
        c.nparts += add;
    }
}
#[derive(Debug)]
pub struct SiftF2aEmitV3PartDirInputsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub em_v: *const SiftEmitC,
    pub hdr_v: *const SiftScopeMetaHeaderC,
    pub parts_out: &'a0 mut *const SiftScopePartMapEntryC,
    pub owners_out: &'a1 mut *const u64,
    pub phys_first_out: &'a2 mut *const u32,
    pub nparts_out: &'a3 mut u32,
    pub max_part_gen_out: &'a4 mut u64,
    pub meta_epoch_out: &'a5 mut u64,
    pub pcontrib_sec_out: &'a6 mut *const crate::cube::abi::SiftScopeSectionC,
    pub owned_parts_out: &'a7 mut *mut SiftScopePartMapEntryC,
    pub owned_owners_out: &'a8 mut *mut u64,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2a_emit_v3_part_dir_inputs(
    SiftF2aEmitV3PartDirInputsArgs {
        em_v,
        hdr_v,
        parts_out,
        owners_out,
        phys_first_out,
        nparts_out,
        max_part_gen_out,
        meta_epoch_out,
        pcontrib_sec_out,
        owned_parts_out,
        owned_owners_out,
        err,
    }: SiftF2aEmitV3PartDirInputsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (em, hdr) = (&*em_v, &*hdr_v);
        *owned_parts_out = ptr::null_mut();
        *owned_owners_out = ptr::null_mut();
        *nparts_out = hdr.nparts;
        *max_part_gen_out = hdr.max_part_gen;
        *meta_epoch_out = hdr.meta_epoch;
        *pcontrib_sec_out = (&raw const em.part_contrib);
        if !em.source.is_null() {
            let cap = hdr.nparts.max(1);
            let parts = palloc(
                (cap as usize) * core::mem::size_of::<SiftScopePartMapEntryC>(),
                false,
            )
            .cast::<SiftScopePartMapEntryC>();
            let owners = palloc((cap as usize) * core::mem::size_of::<u64>(), false).cast::<u64>();
            if parts.is_null() || owners.is_null() {
                return set_err(err, SiftStatus::ErrOom, "palloc failed");
            }
            let mut col = V3ColCtx {
                parts,
                owners,
                nparts: 0,
                cap,
                collecting_owners: false,
            };
            let col_ptr = &raw mut col;
            let mut cw = crate::f2::cube::empty_write();
            cw.append = (v3_collect_append as *const ()).cast();
            cw.arg = col_ptr.cast();
            let mut a = SiftF2aPgArgs::new(&[13], &[em.source.cast_mut(), (&raw mut cw).cast()]);
            crate::try_status!(f2a_op(15, &mut a, err));
            (*col_ptr).nparts = 0;
            (*col_ptr).collecting_owners = true;
            a.n[0] = 14;
            a.p[1] = (&raw mut cw).cast();
            crate::try_status!(f2a_op(15, &mut a, err));
            *parts_out = parts.cast_const();
            *owners_out = owners.cast_const();
            *phys_first_out = ptr::null();
            *owned_parts_out = parts;
            *owned_owners_out = owners;
            return SiftStatus::Ok;
        }
        *parts_out = em.parts;
        *owners_out = em.part_owners;
        *phys_first_out = em.part_phys_first;
        SiftStatus::Ok
    }
}
#[inline]
pub unsafe fn sift_f2a_scope_index_check(i: u32, n: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[i, n], &[]);
    unsafe { f2a_op(8, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_scope_root_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    ord: u32,
    out: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0, ord], &[meta.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(9, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_scope_node_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopeL1NodeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[1, idx], &[meta.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(9, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_scope_part_at(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    idx: u32,
    out: *mut SiftScopePartMapEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[2, idx], &[meta.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(9, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_gran_source_head(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    g: u32,
    out: *mut SiftScopeGranHeadC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0, g], &[src.cast_mut().cast(), out.cast()]);
    unsafe { f2a_op(12, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_allocset_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[0], &[parent.cast(), name.cast_mut().cast()]);
    let st = unsafe { f2a_op(10, &mut a, err) };
    if st == SiftStatus::Ok {
        *out = a.p[2].cast();
    }
    st
}
#[inline]
pub unsafe fn sift_f2a_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut a = SiftF2aPgArgs::new(&[], &[cx.cast()]);
    f2a_q(1, &mut a);
    a.p[1].cast()
}
#[inline]
pub unsafe fn sift_f2a_gran_source_runs(
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    out: *mut SiftEntHomeC,
    caller: *mut HostMemCtx,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[3, gidx],
        &[src.cast_mut().cast(), out.cast(), caller.cast()],
    );
    let st = unsafe { f2a_op(12, &mut a, err) };
    if st == SiftStatus::Ok {
        *n_out = a.n[2];
    }
    st
}
#[inline]
pub unsafe fn sift_f2a_meta_route_info(
    meta: *const SiftScopeMetaC,
    ent_route: &mut *const SiftScopeSectionC,
    member_keys: &mut *const SiftScopeSectionC,
    pair_ckpt_v2: &mut *const SiftScopeSectionC,
    flags: &mut u32,
) {
    unsafe {
        let m = &*meta;
        *ent_route = &raw const m.ent_route;
        *member_keys = &raw const m.member_keys;
        *pair_ckpt_v2 = &raw const m.pair_ckpt_v2;
        *flags = m.hdr.flags;
    }
}
#[inline]
pub unsafe fn sift_f2a_temp_file_limit() -> u64 {
    unsafe { i64::from(temp_file_limit) as u64 }
}
#[inline]
pub fn sift_f2a_derived_classify_leaf(
    l1_ok: bool,
    has_delta: bool,
    has_dv: bool,
    has_rel: bool,
) -> u32 {
    let inp = crate::f2::preagg::common::CSiftDerivedLeafInput {
        pruned: false,
        has_derived: l1_ok,
        live_enabled: false,
        has_prior_cd: false,
        cd_matches: false,
        prior_cd_ready: false,
        has_col_delta: has_delta,
        has_dv_delta: has_dv,
        has_rel_edit: has_rel,
        baseline_valid: false,
        delta_bounded: false,
    };
    crate::f2::preagg::common::sift_derived_classify_leaf(&inp)
}
#[inline]
pub unsafe fn sift_f2a_ent_added_cube(
    e: *const sift_abi::HostScopeEntity,
    key: i64,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[0],
        &[
            e.cast_mut().cast(),
            (&raw const span).cast_mut().cast(),
            out.cast(),
        ],
    )
    .signed(&[key]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *has_out = st == SiftStatus::Ok && a.b[0];
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_dead_count(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    nrows: *mut u32,
    dead_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[1, gidx], &[e.cast_mut().cast(), nrows.cast()]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *dead_out = if st == SiftStatus::Ok { a.n[2] } else { 0 };
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_granule_rows(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    rows: *mut SiftScopeRowsFullC,
    dead_out: *mut *const u8,
    map_out: *mut *const SiftScopeDictMapC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::granule_rows(e, gidx, rows, dead_out, map_out);
    unsafe { f2a_op(13, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_ent_member_cubes(
    e: *const sift_abi::HostScopeEntity,
    members: *const i64,
    nmembers: u32,
    span: SiftScopeSpanC,
    out: *mut SiftScopeCubeAccC,
    has: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(
        &[3, nmembers],
        &[
            e.cast_mut().cast(),
            members.cast_mut().cast(),
            (&raw const span).cast_mut().cast(),
            out.cast(),
            has.cast(),
        ],
    );
    unsafe { f2a_op(13, &mut a, err) }
}
#[inline]
pub unsafe fn sift_f2a_ent_old_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    answered: &mut bool,
    owns_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[4], &[e.cast_mut().cast()]).signed(&[member, key]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *answered = st == SiftStatus::Ok && a.b[0];
    *owns_out = st == SiftStatus::Ok && a.b[1];
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_owns(
    e: *const sift_abi::HostScopeEntity,
    member: i64,
    key: i64,
    owns_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[5], &[e.cast_mut().cast()]).signed(&[member, key]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    if st == SiftStatus::Ok {
        *owns_out = a.b[0];
    }
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_part_dirty(
    e: *const sift_abi::HostScopeEntity,
    part_gen: u64,
    dirty_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftF2aPgArgs::new(&[6], &[e.cast_mut().cast()]).unsigned(&[part_gen]);
    let st = unsafe { f2a_op(13, &mut a, err) };
    *dirty_out = st == SiftStatus::Ok && a.b[0];
    st
}
#[inline]
pub unsafe fn sift_f2a_ent_strides(
    e: *const sift_abi::HostScopeEntity,
    gidx: u32,
    st_out: *mut *const SiftTimeStrideC,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let a = SiftF2aPgArgs::new(&[7, gidx], &[e.cast_mut().cast(), st_out.cast()]);
    unsafe {
        *st_out = ptr::null();
        f2a_op_u32(13, a, 2, n_out, err)
    }
}
#[inline]
pub unsafe fn sift_f2a_meta_overlay_info(
    meta: *const crate::cube::abi::SiftScopeMetaC,
    flags_out: &mut u32,
    slot_cut_out: &mut *const [f64; 2],
) {
    let mut a = SiftF2aPgArgs::new(&[0], &[meta.cast_mut().cast()]);
    f2a_q(5, &mut a);
    *flags_out = a.n[1];
    *slot_cut_out = a.p[1].cast();
}
#[inline]
pub unsafe fn sift_f2a_mcxt_delete(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
    }
}
#[inline]
pub unsafe fn sift_f2a_mcxt_reset(cx: *mut HostMemCtx) {
    if !cx.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        let _ = unsafe { sift_host_pg_mcxt_reset(cx, eb.as_mut_ptr()) };
    }
}
