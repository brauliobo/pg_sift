use crate::f2::cube::abi::SiftScopeL2RootC;
use crate::f2::scope::common::{Datum, ScopeAggAccC};
use crate::f2::scope::exec::map_each::EntMonthInfo;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::abi::{
    CSiftScopeDimExt, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH, to_f2b_span,
};
use crate::scope::exec::run::dim_fetch::{
    ReadCubeArgs, WindowMonthCubeArgs, read_cube, window_month_cube,
};
use crate::scope::exec::run::exec::{
    EmitMapDimBucketArgs, EmitMapEachGroupArgs, add_row, emit_map_dim_bucket, emit_map_each_group,
    emit_zero_row,
};
use crate::scope::exec::run::pg::{
    const_lists_equal, scope_key_cube, scope_root_at_or_find, scope_view, scube_dset_ids,
};
use crate::scope::exec::run::time_member::{ReadEntCubeArgs, read_ent_cube};
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_void;
use sift_abi::{HostScope, PgCustomScanState, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::SIFT_SCOPE_NO_MONTH;
pub(crate) struct PgScopeWindowMonthCubeArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) sc: *mut HostScope,
    pub(crate) key: i64,
    pub(crate) q: *const CSiftScopeQueryNeeds,
    pub(crate) w: &'a0 ScopeMonthWindowC,
    pub(crate) mo: i32,
    pub(crate) out: *mut SiftScopeCubeAccC,
    pub(crate) inexact: &'a1 mut bool,
    pub(crate) got: &'a2 mut bool,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_window_month_cube(
    PgScopeWindowMonthCubeArgs {
        sc,
        key,
        q,
        w,
        mo,
        out,
        inexact,
        got,
        err,
    }: PgScopeWindowMonthCubeArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut inex = *inexact;
        let res = window_month_cube(WindowMonthCubeArgs {
            sc,
            key,
            q: *q,
            w,
            month: mo,
            out,
            inexact: &mut inex,
            err,
        });
        *inexact |= inex;
        match res {
            Ok(g) => {
                *got = g;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_scope_add_row_cb(
    _fn_p: *const c_void,
    arg: *mut PgCustomScanState,
    cube: *const SiftScopeCubeAccC,
    key: i64,
    mo: i32,
    err: &mut SiftErrBuf,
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut q2 = *q;
        q2.month = SIFT_SCOPE_NO_MONTH;
        let mut ex = false;
        match scope_key_cube(sc, key, &q2, out, &mut ex, err) {
            Ok(g) => {
                *exact = ex;
                *got = g;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) use crate::f2::scope::store::added_rows::sift_rs_f2b_added_keys;
pub(crate) unsafe fn pg_scope_root_at_or_find(
    sc: *const HostScope,
    by_idx: bool,
    arg: i64,
    scratch: *mut u8,
    key_out: &mut i64,
    found: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match scope_root_at_or_find(sc, by_idx, arg, scratch.cast::<SiftScopeL2RootC>(), err) {
            Ok(Some(k)) => {
                *key_out = k;
                *found = true;
                SiftStatus::Ok
            }
            Ok(None) => {
                *found = false;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) struct PgScopeReadCubeCbArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) sc: *mut HostScope,
    pub(crate) root: *const sift_abi::HostPlannerInfo,
    pub(crate) key: i64,
    pub(crate) q: *const CSiftScopeQueryNeeds,
    pub(crate) w: &'a0 ScopeMonthWindowC,
    pub(crate) out: &'a1 mut SiftScopeCubeAccC,
    pub(crate) inexact: &'a2 mut bool,
    pub(crate) got: &'a3 mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_read_cube_cb(
    PgScopeReadCubeCbArgs {
        sc,
        root,
        key,
        q,
        w,
        out,
        inexact,
        got,
        err,
    }: PgScopeReadCubeCbArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut inex = *inexact;
        let res = read_cube(ReadCubeArgs {
            sc,
            root: root.cast(),
            key,
            q: *q,
            w,
            out,
            inexact: &mut inex,
            err,
        });
        *inexact |= inex;
        match res {
            Ok(g) => {
                *got = g;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_scope_map_slot_lists_equal(sp: *const CScopeSpec, i: i32, j: i32) -> bool {
    let msv = unsafe { (*sp).map_slot_vals };
    unsafe { const_lists_equal(msv.cast(), i, j) }
}
pub(crate) unsafe fn pg_scope_ent_month_info(sc: *const HostScope, out: &mut EntMonthInfo) {
    unsafe {
        if sc.is_null() {
            *out = EntMonthInfo::default();
            return;
        }
        let sv = scope_view(sc);
        let m = &*sv.meta;
        *out = EntMonthInfo {
            has_entity: !sv.parts.is_null(),
            has_em: (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && m.entity_month.len > 0,
            has_em_days: (m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0,
            need_summary_excl: sv.need_summary_excl(),
            has_live_changes: !sv.parts.is_null()
                && (sv.nchanged > 0 || sv.any_dirty() || !sv.added.is_null()),
        };
    }
}
pub(crate) unsafe fn pg_scope_dset_ids(
    cube: *const SiftScopeCubeAccC,
    d: u32,
    nent: &mut u32,
    ids: &mut *const i64,
    _err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut n = 0u32;
    let p = unsafe { scube_dset_ids(cube, d, &mut n) };
    *nent = n;
    *ids = p;
    SiftStatus::Ok
}
pub(crate) struct PgScopeEmDayPresenceArgs<'a0> {
    pub(crate) sc: *const HostScope,
    pub(crate) id: i64,
    pub(crate) d_lo: i32,
    pub(crate) d_hi: i32,
    pub(crate) excl_zero: bool,
    pub(crate) need: SiftMeasMaskC,
    pub(crate) grps: *const SiftMeasMaskC,
    pub(crate) ngrps: i32,
    pub(crate) pres: *mut SiftMeasMaskC,
    pub(crate) skip: *mut SiftMeasMaskC,
    pub(crate) unk: *mut bool,
    pub(crate) hit: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_em_day_presence(
    PgScopeEmDayPresenceArgs {
        sc,
        id,
        d_lo,
        d_hi,
        excl_zero,
        need,
        grps,
        ngrps,
        pres,
        skip,
        unk,
        hit,
        err,
    }: PgScopeEmDayPresenceArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sv = scope_view(sc);
        let mut any_row = false;
        crate::f2::cube::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence(
            crate::f2::cube::ent_month_day::SiftRsF2aScopeEntityMonthDayPresenceArgs {
                m: sv.meta.cast(),
                entity_id: id,
                day_lo: d_lo,
                day_hi: d_hi,
                include_live: true,
                include_excl: excl_zero,
                meas_mask: *&raw const need,
                grp_masks: grps,
                ngrps,
                any_row_out: &mut any_row,
                present_mask_out: pres,
                skip_mask_out: skip,
                unknown_out: unk,
                ret_out: hit,
                err,
            },
        )
    }
}
pub(crate) struct PgScopeEmMonthPresenceArgs<'a0> {
    pub(crate) sc: *const HostScope,
    pub(crate) id: i64,
    pub(crate) mo_lo: i32,
    pub(crate) mo_hi: i32,
    pub(crate) excl_zero: bool,
    pub(crate) need: SiftMeasMaskC,
    pub(crate) grps: *const SiftMeasMaskC,
    pub(crate) ngrps: i32,
    pub(crate) pres: *mut SiftMeasMaskC,
    pub(crate) skip: *mut SiftMeasMaskC,
    pub(crate) hit: *mut bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_em_month_presence(
    PgScopeEmMonthPresenceArgs {
        sc,
        id,
        mo_lo,
        mo_hi,
        excl_zero,
        need,
        grps,
        ngrps,
        pres,
        skip,
        hit,
        err,
    }: PgScopeEmMonthPresenceArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sv = scope_view(sc);
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_month_presence(
            crate::f2::cube::ent_month_read::SiftRsF2aScopeEntityMonthPresenceArgs {
                m: sv.meta,
                entity_id: id,
                month_lo: mo_lo,
                month_hi: mo_hi,
                include_live: true,
                include_excl: excl_zero,
                meas_mask: *&raw const need,
                grp_masks: grps,
                ngrps,
                present_mask_out: pres,
                skip_mask_out: skip,
                any_out: hit,
                err,
            },
        )
    }
}
pub(crate) unsafe fn emit_empty_map(
    sp: *const CScopeSpec,
    key: Datum,
    emit_fn: *const c_void,
    arg: *mut PgCustomScanState,
    err: &mut SiftErrBuf,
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { emit_zero_row(arg, &*sp, key, true, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
pub(crate) struct PgScopeEmitMapEachGroupArgs<'a0, 'a1, 'a2> {
    pub(crate) sc: *mut HostScope,
    pub(crate) sp: *const CScopeSpec,
    pub(crate) w: *const ScopeMonthWindowC,
    pub(crate) grain: u32,
    pub(crate) d1m: i32,
    pub(crate) key: Datum,
    pub(crate) month: i32,
    pub(crate) c: *const SiftScopeCubeAccC,
    pub(crate) use_c: *const SiftScopeCubeAccC,
    pub(crate) ngroups: i32,
    pub(crate) grp_rep_g: i32,
    pub(crate) use_attno: i32,
    pub(crate) nslots_in_g: i32,
    pub(crate) grp_dist_g: u64,
    pub(crate) kr_vals: *const Datum,
    pub(crate) kr_nulls: *const bool,
    pub(crate) merged_keys: i64,
    pub(crate) member_key_datum: Datum,
    pub(crate) _emit_fn: *const c_void,
    pub(crate) arg: *mut PgCustomScanState,
    pub(crate) inexact: &'a0 mut bool,
    pub(crate) emitted_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_emit_map_each_group(
    PgScopeEmitMapEachGroupArgs {
        sc,
        sp,
        w,
        grain,
        d1m,
        key,
        month,
        c,
        use_c,
        ngroups,
        grp_rep_g,
        use_attno,
        nslots_in_g,
        grp_dist_g,
        kr_vals,
        kr_nulls,
        merged_keys,
        member_key_datum,
        _emit_fn,
        arg,
        inexact,
        emitted_out,
        err,
    }: PgScopeEmitMapEachGroupArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut inex = *inexact;
        let res = emit_map_each_group(EmitMapEachGroupArgs {
            st_ptr: arg,
            sc,
            sp: &*sp,
            w,
            grain,
            d1m,
            key,
            month,
            c: &*c,
            use_c: &*use_c,
            ngroups,
            grp_rep_g,
            use_attno,
            nslots_in_g,
            grp_dist_g,
            kr_vals,
            kr_nulls,
            merged_keys,
            member_key_datum,
            inexact: &mut inex,
            err,
        });
        *inexact |= inex;
        match res {
            Ok(em) => {
                *emitted_out = em;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_scope_dim_filter_and_group_dims(
    sp_p: *const CScopeSpec,
    fdims: *mut i32,
    gdims: *mut i32,
) {
    unsafe {
        let sp = &*sp_p;
        for f in 0..(sp.ndim_filters.max(0) as usize) {
            *fdims.add(f) = (*sp.dim_filters.add(f)).dim;
        }
        for i in 0..(sp.ngroup_dims.max(0) as usize) {
            *gdims.add(i) = (*sp.dim_groups.add(i)).dim;
        }
    }
}
pub(crate) unsafe fn pg_scope_prepare_gone(
    sc: *mut HostScope,
    span: ScopeSpanC,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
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
pub(crate) struct PgScopeReadEntCubeImplArgs<'a0, 'a1> {
    pub(crate) sc: *mut HostScope,
    pub(crate) sp: *const CScopeSpec,
    pub(crate) id: i64,
    pub(crate) mo_lo: i32,
    pub(crate) mo_hi: i32,
    pub(crate) span: ScopeSpanC,
    pub(crate) cube: *const SiftScopeCubeAccC,
    pub(crate) ec: &'a0 mut SiftScopeCubeAccC,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_read_ent_cube_impl(
    PgScopeReadEntCubeImplArgs {
        sc,
        sp,
        id,
        mo_lo,
        mo_hi,
        span,
        cube,
        ec,
        err,
    }: PgScopeReadEntCubeImplArgs<'_, '_>,
) -> SiftStatus {
    match unsafe {
        read_ent_cube(ReadEntCubeArgs {
            sc,
            sp: &*sp,
            id,
            mo_lo,
            mo_hi,
            span,
            cube: &*cube,
            ec,
            err,
        })
    } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
pub(crate) struct PgScopeEmitMapDimBucketArgs<'a0> {
    pub(crate) sp_p: *const CScopeSpec,
    pub(crate) ext_p: *const CSiftScopeDimExt,
    pub(crate) shape: SiftScopeShapeC,
    pub(crate) key: Datum,
    pub(crate) bucket: i32,
    pub(crate) grain: u32,
    pub(crate) grp_rep: i32,
    pub(crate) ov: *const Datum,
    pub(crate) on: *const bool,
    pub(crate) aggs: *const ScopeAggAccC,
    pub(crate) _emit_fn: *const c_void,
    pub(crate) arg: *mut PgCustomScanState,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_emit_map_dim_bucket(
    PgScopeEmitMapDimBucketArgs {
        sp_p,
        ext_p,
        shape,
        key,
        bucket,
        grain,
        grp_rep,
        ov,
        on,
        aggs,
        _emit_fn,
        arg,
        err,
    }: PgScopeEmitMapDimBucketArgs<'_>,
) -> SiftStatus {
    unsafe {
        let sp = &*sp_p;
        let ext = ext_p.as_ref();
        let ov_sl = crate::guard::opt_slice(ov, sp.ngroup_dims.max(0) as usize);
        let on_sl = crate::guard::opt_slice(on, sp.ngroup_dims.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);
        match emit_map_dim_bucket(EmitMapDimBucketArgs {
            st_ptr: arg,
            sp,
            ext,
            shape,
            key,
            bucket,
            grain,
            grp_rep,
            ov: ov_sl,
            on: on_sl,
            aggs: aggs_sl,
            err,
        }) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
