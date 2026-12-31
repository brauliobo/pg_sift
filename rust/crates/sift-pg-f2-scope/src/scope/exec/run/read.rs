use crate::f2::scope::common::{Datum, ScopeAggAccC, SpecView};
use crate::f2::scope::exec::map_each::EntMonthInfo;
use crate::scope::exec::run::abi::{CSiftScopeDimExt, SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH};
use crate::scope::exec::run::exec::{emit_map_dim_bucket, emit_zero_row};
use crate::scope::exec::run::pg::{const_lists_equal, scube_dset_ids};
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ptr;
use sift_abi::PgCustomScanState;
use sift_host::SiftError;

pub(crate) unsafe fn pg_scope_map_slot_lists_equal(sp: &CScopeSpec, i: i32, j: i32) -> Result<bool, SiftError> {
    unsafe { SpecView::new(sp).lists().map_slots.map_or(Ok(false), |slots| const_lists_equal(slots, i, j)) }
}

pub(crate) fn pg_scope_ent_month_info(sc: &ScopeHandle) -> EntMonthInfo {
    let m = sc.meta();
    EntMonthInfo {
        has_em: (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && m.entity_month.len() > 0,
        has_em_days: (m.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0,
        need_summary_excl: sc.need_summary_excl(),
        has_live_changes: sc.is_delta(),
    }
}

pub(crate) fn pg_scope_dset_ids(cube: &SiftScopeCubeAccC, d: u32) -> &[i64] {
    let mut n = 0u32;
    let p = unsafe { scube_dset_ids(cube, d, &mut n) };
    unsafe { crate::guard::opt_slice(p, n as usize) }
}

pub(crate) fn pg_scope_em_day_presence(
    sc: &ScopeHandle,
    id: i64,
    d_lo: i32,
    d_hi: i32,
    excl_zero: bool,
    need: SiftMeasMaskC,
    grps: &[SiftMeasMaskC],
    pres: &mut SiftMeasMaskC,
    skip: &mut SiftMeasMaskC,
    unk: &mut bool,
    hit: &mut bool,
) -> Result<(), SiftError> {
    let mut any_row = false;
    unsafe {
        crate::f2::cube::ent_month_day::sift_rs_f2a_scope_entity_month_day_presence(
            ptr::from_ref(sc.meta()).cast(),
            id,
            d_lo,
            d_hi,
            true,
            excl_zero,
            *&raw const need,
            grps.as_ptr(),
            grps.len() as i32,
            &mut any_row,
            pres,
            skip,
            unk,
            hit,
        )
    }
}

pub(crate) fn pg_scope_em_month_presence(
    sc: &ScopeHandle,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    excl_zero: bool,
    need: SiftMeasMaskC,
    grps: &[SiftMeasMaskC],
    pres: &mut SiftMeasMaskC,
    skip: &mut SiftMeasMaskC,
    hit: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        crate::f2::cube::ent_month_read::sift_rs_f2a_scope_entity_month_presence(
            sc.meta(),
            id,
            mo_lo,
            mo_hi,
            true,
            excl_zero,
            *&raw const need,
            grps.as_ptr(),
            grps.len() as i32,
            pres,
            skip,
            hit,
        )
    }
}

pub(crate) unsafe fn emit_empty_map(sp: &CScopeSpec, key: Datum, arg: &mut PgCustomScanState) -> Result<(), SiftError> {
    if SpecView::new(sp).is_scalar() { unsafe { emit_zero_row(arg, sp, key, true) } } else { Ok(()) }
}

pub(crate) fn pg_scope_dim_filter_and_group_dims(sp: &CScopeSpec, fdims: &mut [i32], gdims: &mut [i32]) {
    let sv = SpecView::new(sp);
    let dims = sv.dimensions();
    for (dst, flt) in fdims.iter_mut().zip(dims.filters) {
        *dst = flt.dim;
    }
    for (dst, grp) in gdims.iter_mut().zip(dims.groups) {
        *dst = grp.dim;
    }
}

pub(crate) unsafe fn pg_scope_emit_map_dim_bucket(
    sp: &CScopeSpec,
    ext: Option<&CSiftScopeDimExt>,
    shape: SiftScopeShapeC,
    key: Datum,
    bucket: i32,
    grain: u32,
    grp_rep: i32,
    ov: &[Datum],
    on: &[bool],
    aggs: &[ScopeAggAccC],
    arg: &mut PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe { emit_map_dim_bucket(arg, sp, ext, shape, key, bucket, grain, grp_rep, ov, on, aggs) }
}
