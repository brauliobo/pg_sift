use core::ffi::c_void;

use sift_abi::{HostScope, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;

use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::{Datum, ScopeAggAccC};
use crate::f2::scope::exec::map_each::EntMonthInfo;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::shared::CScopeSpec;
use crate::shared::SiftMeasMaskC;
use crate::shared::SiftScopeCubeAccC;
use crate::shared::SiftScopeShapeC;

use crate::scope::exec::run::abi::CSiftScopeDimExt;
use crate::scope::exec::run::abi::SIFT_SMETA_EM_DAY_MASKS;
use crate::scope::exec::run::abi::SIFT_SMETA_ENTITY_MONTH;
use crate::scope::exec::run::abi::to_f2b_span;
use crate::scope::exec::run::dim_fetch::read_cube;
use crate::scope::exec::run::dim_fetch::window_month_cube;
use crate::scope::exec::run::exec::add_row;
use crate::scope::exec::run::exec::emit_map_dim_bucket;
use crate::scope::exec::run::exec::emit_map_each_group;
use crate::scope::exec::run::exec::emit_zero_row;
use crate::scope::exec::run::pg::const_lists_equal;
use crate::scope::exec::run::pg::scope_key_cube;
use crate::scope::exec::run::pg::scope_root_at_or_find;
use crate::scope::exec::run::pg::scope_view;
use crate::scope::exec::run::pg::scube_dset_ids;
use crate::scope::exec::run::time_member::read_ent_cube;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_window_month_cube(
    sc: *mut HostScope,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    w: *const ScopeMonthWindowC,
    mo: i32,
    out: *mut SiftScopeCubeAccC,
    inexact: *mut bool,
    got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe { window_month_cube(sc, key, *q, &*w, mo, out, &mut inex, err) };
    unsafe { *inexact |= inex };
    match res {
        Ok(g) => {
            *got = g;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn pg_scope_add_row_cb(
    _fn_p: *const c_void,
    arg: *mut PgCustomScanState,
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

pub(crate) unsafe fn pg_scope_key_cube_all(
    sc: *mut HostScope,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    out: &mut SiftScopeCubeAccC,
    exact: &mut bool,
    got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut q2 = unsafe { *q };
    q2.month = SIFT_SCOPE_NO_MONTH;
    let mut ex = false;
    match unsafe { scope_key_cube(sc, key, &q2, out, &mut ex, err) } {
        Ok(g) => {
            *exact = ex;
            *got = g;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) use crate::f2::scope::store::added_rows::sift_rs_f2b_added_keys;

pub(crate) unsafe fn pg_scope_root_at_or_find(
    sc: *const HostScope,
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
pub(crate) unsafe fn pg_scope_read_cube_cb(
    sc: *mut HostScope,
    root: *const c_void,
    key: i64,
    q: *const CSiftScopeQueryNeeds,
    w: *const ScopeMonthWindowC,
    out: &mut SiftScopeCubeAccC,
    inexact: *mut bool,
    got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe { read_cube(sc, root.cast(), key, *q, &*w, out, &mut inex, err) };
    unsafe { *inexact |= inex };
    match res {
        Ok(g) => {
            *got = g;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn pg_scope_map_slot_lists_equal(sp: *const CScopeSpec, i: i32, j: i32) -> bool {
    let msv = unsafe { (*sp).map_slot_vals };
    unsafe { const_lists_equal(msv, i, j) }
}

pub(crate) unsafe fn pg_scope_ent_month_info(sc: *const HostScope, out: &mut EntMonthInfo) {
    if sc.is_null() {
        *out = EntMonthInfo::default();
        return;
    }
    let sv = unsafe { scope_view(sc) };
    let m = unsafe { &*sv.meta };
    *out = EntMonthInfo {
        has_entity: !sv.parts.is_null(),
        has_em: (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && m.entity_month.len > 0,
        has_em_days: (m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0,
        need_summary_excl: sv.need_summary_excl(),
        has_live_changes: !sv.parts.is_null()
            && (sv.nchanged > 0 || sv.any_dirty() || !sv.added.is_null()),
    };
}

pub(crate) unsafe fn pg_scope_dset_ids(
    cube: *const SiftScopeCubeAccC,
    d: u32,
    nent: &mut u32,
    ids: &mut *const i64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    let p = unsafe { scube_dset_ids(cube, d, &mut n) };
    *nent = n;
    *ids = p;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_em_day_presence(
    sc: *const HostScope,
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
        crate::f2::cube::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence(
            sv.meta.cast(),
            id,
            d_lo,
            d_hi,
            true,
            excl_zero,
            *&raw const need,
            grps,
            ngrps,
            &mut any_row,
            pres,
            skip,
            unk,
            hit,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_em_month_presence(
    sc: *const HostScope,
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
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_month_presence(
            sv.meta,
            id,
            mo_lo,
            mo_hi,
            true,
            excl_zero,
            *&raw const need,
            grps,
            ngrps,
            pres,
            skip,
            hit,
            err,
        )
    }
}

pub(crate) unsafe fn emit_empty_map(
    sp: *const CScopeSpec,
    key: Datum,
    emit_fn: *const c_void,
    arg: *mut PgCustomScanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { crate::scope::exec::run::abi::spec_is_scalar(sp) } {
        unsafe { pg_scope_emit_zero_map(sp, key, emit_fn, arg, err) }
    } else {
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn pg_scope_emit_zero_map(
    sp: *const CScopeSpec,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut PgCustomScanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { emit_zero_row(arg, &*sp, key, true, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_emit_map_each_group(
    sc: *mut HostScope,
    sp: *const CScopeSpec,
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
    arg: *mut PgCustomScanState,
    inexact: *mut bool,
    emitted_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut inex = unsafe { *inexact };
    let res = unsafe {
        emit_map_each_group(
            arg,
            sc,
            &*sp,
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
            *emitted_out = em;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn pg_scope_dim_filter_and_group_dims(
    sp_p: *const CScopeSpec,
    fdims: *mut i32,
    gdims: *mut i32,
) {
    let sp = unsafe { &*sp_p };
    for f in 0..(sp.ndim_filters.max(0) as usize) {
        unsafe { *fdims.add(f) = (*sp.dim_filters.add(f)).dim };
    }
    for i in 0..(sp.ngroup_dims.max(0) as usize) {
        unsafe { *gdims.add(i) = (*sp.dim_groups.add(i)).dim };
    }
}

pub(crate) unsafe fn pg_scope_prepare_gone(
    sc: *mut HostScope,
    span: ScopeSpanC,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { scope_view(sc) };
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::scope::store::over::dv::sift_rs_f2b_prepare_gone(
                sv.parts,
                to_f2b_span(span),
                ok_out,
            )
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_read_ent_cube_impl(
    sc: *mut HostScope,
    sp: *const CScopeSpec,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    span: ScopeSpanC,
    cube: *const SiftScopeCubeAccC,
    ec: &mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { read_ent_cube(sc, &*sp, id, mo_lo, mo_hi, span, &*cube, ec, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_scope_emit_map_dim_bucket(
    sp_p: *const CScopeSpec,
    ext_p: *const CSiftScopeDimExt,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    grp_rep: i32,
    ov: *const Datum,
    on: *const bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const c_void,
    arg: *mut PgCustomScanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*sp_p };
    let ext = unsafe { ext_p.as_ref() };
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
