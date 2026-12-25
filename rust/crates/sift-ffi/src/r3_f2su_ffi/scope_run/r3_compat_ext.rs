//! Second half of `r3_compat` (split <= 1000 LOC): read/open/ent-month/map-emit
//! direct Rust-to-Rust implementations replacing former `r3_pg_*` C host hooks.

use core::ffi::c_void;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2a_cube_ffi::abi::SiftScopeL2RootC;
use crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds;
use crate::r3_f2su_ffi::scope_map_each::R3EntMonthInfo;
use crate::r3_f2su_ffi::{Datum, ScopeAggAccC};

use super::abi::{CSiftScopeDimExt, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, to_f2b_span};
use super::dim_fetch::{read_cube, window_month_cube};
use super::exec_bridge::{add_row, emit_map_dim_bucket, emit_map_each_group, emit_zero_row};
use super::pg_leaf::{
    const_lists_equal, scope_key_cube, scope_open_plan, scope_root_at_or_find, scope_view,
    scube_dset_ids,
};
use super::time_member::read_ent_cube;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_window_month_cube(
    sc: *mut c_void,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    mo: i32,
    out: *mut SiftScopeCubeAccC,
    inexact: *mut bool,
    got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        window_month_cube(
            sc,
            key,
            *q.cast::<CSiftScopeQueryNeeds>(),
            &*w,
            mo,
            out,
            &mut inex,
            err,
        )
    };
    unsafe { *inexact |= inex };
    match res {
        Ok(g) => {
            unsafe { *got = g };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_add_row_cb(
    _fn_p: *const c_void,
    arg: *mut c_void,
    cube: *const SiftScopeCubeAccC,
    key: i64,
    mo: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { add_row(arg, &*cube, key, mo, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_key_cube_all(
    sc: *mut c_void,
    key: i64,
    q: *const c_void,
    out: *mut SiftScopeCubeAccC,
    exact: *mut bool,
    got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut q2 = unsafe { *q.cast::<CSiftScopeQueryNeeds>() };
    q2.month = SIFT_SCOPE_NO_MONTH;
    let mut ex = false;
    match unsafe { scope_key_cube(sc, key, &q2, out, &mut ex, err) } {
        Ok(g) => {
            unsafe {
                *exact = ex;
                *got = g;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_added_keys(
    sc: *mut c_void,
    ak: *mut *mut i64,
    na: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2b_scope_ffi::added_rows::sift_rs_f2b_added_keys(sc, ak, na, err) }
}

pub(crate) unsafe fn r3_pg_scope_root_at_or_find(
    sc: *const c_void,
    by_idx: bool,
    arg: i64,
    scratch: *mut u8,
    key_out: *mut i64,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { scope_root_at_or_find(sc, by_idx, arg, scratch.cast::<SiftScopeL2RootC>(), err) }
    {
        Ok(Some(k)) => {
            unsafe {
                *key_out = k;
                *found = true;
            }
            SiftStatus::Ok
        }
        Ok(None) => {
            unsafe { *found = false };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_read_cube_cb(
    sc: *mut c_void,
    root: *const c_void,
    key: i64,
    q: *const c_void,
    w: *const ScopeMonthWindowC,
    out: *mut SiftScopeCubeAccC,
    inexact: *mut bool,
    got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        read_cube(
            sc,
            root.cast(),
            key,
            *q.cast::<CSiftScopeQueryNeeds>(),
            &*w,
            out,
            &mut inex,
            err,
        )
    };
    unsafe { *inexact |= inex };
    match res {
        Ok(g) => {
            unsafe { *got = g };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_open_plan(
    rel: *mut c_void,
    sp: *const c_void,
    km: *mut c_void,
    snap: *mut c_void,
    span: *const c_void,
    keys: *const i64,
    nkeys: u32,
    measures: SiftMeasMaskC,
    need_dist: bool,
    want_dim_bins: bool,
    out_sc: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        scope_open_plan(
            rel,
            sp,
            km,
            snap,
            *span.cast::<ScopeSpanC>(),
            keys,
            nkeys,
            measures,
            need_dist,
            want_dim_bins,
            err,
        )
    } {
        Ok(sc) => {
            unsafe { *out_sc = sc };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_map_slot_lists_equal(sp: *const c_void, i: i32, j: i32) -> bool {
    let msv = unsafe { (*sp.cast::<CScopeSpec>()).map_slot_vals };
    unsafe { const_lists_equal(msv, i, j) }
}

pub(crate) unsafe fn r3_pg_scope_ent_month_info(sc: *const c_void, out: *mut R3EntMonthInfo) {
    if sc.is_null() {
        unsafe { *out = R3EntMonthInfo::default() };
        return;
    }
    let sv = unsafe { scope_view(sc) };
    let m = unsafe { &*sv.meta };
    unsafe {
        *out = R3EntMonthInfo {
            has_entity: !sv.parts.is_null(),
            has_em: (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && m.entity_month.len > 0,
            has_em_days: (m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0,
            need_summary_excl: sv.need_summary_excl(),
            has_live_changes: !sv.parts.is_null()
                && (sv.nchanged > 0 || sv.any_dirty() || !sv.added.is_null()),
        };
    }
}

pub(crate) unsafe fn r3_pg_scope_dset_ids(
    cube: *const SiftScopeCubeAccC,
    d: u32,
    nent: *mut u32,
    ids: *mut *const i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    let p = unsafe { scube_dset_ids(cube, d, &mut n) };
    unsafe {
        *nent = n;
        *ids = p;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_em_day_presence(
    sc: *const c_void,
    id: i64,
    d_lo: i32,
    d_hi: i32,
    excl_zero: bool,
    need: SiftMeasMaskC,
    grps: *const SiftMeasMaskC,
    ngrps: i32,
    pres: *mut SiftMeasMaskC,
    skip: *mut SiftMeasMaskC,
    unk: *mut bool,
    hit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { scope_view(sc) };
    let mut any_row = false;
    unsafe {
        crate::f2a_cube_ffi::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence(
            sv.meta.cast(),
            id,
            d_lo,
            d_hi,
            true,
            excl_zero,
            *(&raw const need).cast(),
            grps.cast(),
            ngrps,
            &mut any_row,
            pres.cast(),
            skip.cast(),
            unk,
            hit,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_em_month_presence(
    sc: *const c_void,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    excl_zero: bool,
    need: SiftMeasMaskC,
    grps: *const SiftMeasMaskC,
    ngrps: i32,
    pres: *mut SiftMeasMaskC,
    skip: *mut SiftMeasMaskC,
    hit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { scope_view(sc) };
    unsafe {
        crate::f2a_cube_ffi::ent_month_read::sift_rs_f2a_scope_entity_month_presence(
            sv.meta,
            id,
            mo_lo,
            mo_hi,
            true,
            excl_zero,
            *(&raw const need).cast(),
            grps.cast(),
            ngrps,
            pres.cast(),
            skip.cast(),
            hit,
            err,
        )
    }
}

pub(crate) unsafe fn r3_pg_scope_emit_zero_map(
    sp: *const c_void,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { emit_zero_row(arg, &*sp.cast::<CScopeSpec>(), key, true, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_emit_map_each_group(
    sc: *mut c_void,
    sp: *const c_void,
    w: *const ScopeMonthWindowC,
    grain: u32,
    d1m: i32,
    key: Datum,
    month: i32,
    c: *const SiftScopeCubeAccC,
    use_c: *const SiftScopeCubeAccC,
    ngroups: i32,
    grp_rep_g: i32,
    use_attno: i32,
    nslots_in_g: i32,
    grp_dist_g: u64,
    kr_vals: *const Datum,
    kr_nulls: *const bool,
    merged_keys: i64,
    member_key_datum: Datum,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    inexact: *mut bool,
    emitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        emit_map_each_group(
            arg,
            sc,
            &*sp.cast::<CScopeSpec>(),
            w,
            grain,
            d1m,
            key,
            month,
            &*c,
            &*use_c,
            ngroups,
            grp_rep_g,
            use_attno,
            nslots_in_g,
            grp_dist_g,
            kr_vals,
            kr_nulls,
            merged_keys,
            member_key_datum,
            &mut inex,
            err,
        )
    };
    unsafe { *inexact |= inex };
    match res {
        Ok(em) => {
            unsafe { *emitted_out = em };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_scope_dim_filter_and_group_dims(
    sp_p: *const c_void,
    fdims: *mut i32,
    gdims: *mut i32,
) {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    for f in 0..(sp.ndim_filters.max(0) as usize) {
        unsafe { *fdims.add(f) = (*sp.dim_filters.add(f)).dim };
    }
    for i in 0..(sp.ngroup_dims.max(0) as usize) {
        unsafe { *gdims.add(i) = (*sp.dim_groups.add(i)).dim };
    }
}

pub(crate) unsafe fn r3_pg_scope_prepare_gone(
    sc: *mut c_void,
    span: ScopeSpanC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { scope_view(sc) };
    unsafe {
        crate::f2b_scope_ffi::over_dv::sift_rs_f2b_prepare_gone(
            sv.parts,
            to_f2b_span(span),
            ok_out,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_read_ent_cube_impl(
    sc: *mut c_void,
    sp: *const c_void,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    span: ScopeSpanC,
    cube: *const SiftScopeCubeAccC,
    ec: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        read_ent_cube(
            sc,
            &*sp.cast::<CScopeSpec>(),
            id,
            mo_lo,
            mo_hi,
            span,
            &*cube,
            ec,
            err,
        )
    } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_emit_map_dim_bucket(
    sp_p: *const c_void,
    ext_p: *const c_void,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    grp_rep: i32,
    ov: *const Datum,
    on: *const bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let ext = unsafe { ext_p.cast::<CSiftScopeDimExt>().as_ref() };
    let ov_sl = unsafe { crate::guard::opt_slice(ov, sp.ngroup_dims.max(0) as usize) };
    let on_sl = unsafe { crate::guard::opt_slice(on, sp.ngroup_dims.max(0) as usize) };
    let aggs_sl = unsafe { crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize) };
    match unsafe {
        emit_map_dim_bucket(
            arg, sp, ext, shape, key, bucket, grain, grp_rep, ov_sl, on_sl, aggs_sl, err,
        )
    } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
