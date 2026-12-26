//! Live C-ABI FFI cutover for `src/col/f2/agg/scope/run_map_each.c`.
//!
//! Covers `sift_f2_scope_build_slot_groups`, `sift_f2_scope_can_ent_month_dist`,
//! `sift_f2_scope_map_each_emit`, `sift_f2_scope_map_dim_acc`,
//! `sift_f2_scope_read_ent_cube`, `sift_f2_scope_ent_dim_view`,
//! `sift_f2_scope_dim_setup`, and `sift_f2_scope_map_dim_emit`.

use core::ffi::c_void;
use core::{ptr, slice};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::{map_dim_dist_days, map_dim_dist_months};
use sift_f2_agg::scope::r3_exec::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, ScopeAggAccState, check_dim_slots_present,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};

use crate::f2::scope::common::{
    Datum, R3ScopeAggDesc, R3ScopeSpecInfo, ScopeAggAccC, apply_merge_view, check_interrupts,
    leaf_to_merge_view, r3_pg_scope_agg_desc, r3_pg_scope_spec_info,
};
use crate::f2::scope::exec::ext::{sift_f2_scope_ext_bin_ok, sift_f2_scope_select_dim};
use crate::f2::scope::exec::run_ext::sift_f2_scope_ext_filter_matches;
use crate::shared::SiftMeasMaskC;
use crate::shared::SiftScopeCubeAccC;
use crate::shared::SiftScopeDimC;
use crate::shared::SiftScopeGroupBinsC;
use crate::shared::SiftScopeGroupExtC;
use crate::shared::SiftScopeGroupMC;
use crate::shared::SiftScopeLeafAggC;
use crate::shared::SiftScopeShapeC;

use crate::f2::scope::common::{DIST_FALLBACK_MAX_MEMBERS, SIFT_SCOPE_LAYOUT_MEAS};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3EntMonthInfo {
    pub has_entity: bool,
    pub has_em: bool,
    pub has_em_days: bool,
    pub need_summary_excl: bool,
    pub has_live_changes: bool,
}

pub(crate) use crate::f2::scope::exec::run::r3_compat::*;

/// Direct live export of `sift_f2_scope_build_slot_groups`.
///
/// # Safety
/// `sp`, `slot_grp`, and `grp_rep` must be valid pointers.
pub unsafe extern "C" fn sift_f2_scope_build_slot_groups(
    sp: *const c_void,
    slot_grp: *mut i32,
    grp_rep: *mut i32,
) -> i32 {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` is valid.
    unsafe { r3_pg_scope_spec_info(sp, ptr::null(), &mut info) };
    let mut ng = 0i32;
    for i in 0..info.nmap_active {
        let mut found = -1i32;
        for g in 0..ng {
            // SAFETY: `grp_rep[g]` is initialized for `g < ng`.
            let rep = unsafe { *grp_rep.add(g as usize) };
            let eq = if info.nmap_groups == 0 {
                true
            } else {
                // SAFETY: `sp` is valid and `i`, `rep` are in bounds.
                unsafe { r3_pg_scope_map_slot_lists_equal(sp, i, rep) }
            };
            if eq {
                found = g;
                break;
            }
        }
        if found < 0 {
            found = ng;
            // SAFETY: `ng < SIFT_SCOPE_LAYOUT_MEAS`.
            unsafe {
                *grp_rep.add(ng as usize) = i;
            }
            ng += 1;
        }
        // SAFETY: `i < info.nmap_active <= SIFT_SCOPE_LAYOUT_MEAS`.
        unsafe {
            *slot_grp.add(i as usize) = found;
        }
    }
    ng
}

/// Direct live export of `sift_f2_scope_ent_dim_view`.
///
/// # Safety
/// `sp` and `ec` must be valid pointers.
pub unsafe extern "C" fn sift_f2_scope_ent_dim_view(
    sp: *const c_void,
    ec: *const SiftScopeCubeAccC,
) -> *const SiftScopeDimC {
    if sp.is_null() || ec.is_null() {
        return ptr::null();
    }
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` is valid.
    unsafe { r3_pg_scope_spec_info(sp, ptr::null(), &mut info) };
    // SAFETY: `ec` is valid.
    let c = unsafe { &*ec };
    let esd: *const SiftScopeDimC = if info.use_rollup >= 0 {
        let r = info.use_rollup as usize;
        if r < usize::from(c.shape.nrollups) {
            ptr::addr_of!(c.rollup[r])
        } else {
            ptr::null()
        }
    } else if info.dim_mask != 0 {
        let d = info.dim_mask.trailing_zeros() as usize;
        if d < usize::from(c.shape.ndims) {
            ptr::addr_of!(c.dim[d])
        } else {
            ptr::null()
        }
    } else {
        ptr::null()
    };
    if esd.is_null() {
        return ptr::null();
    }
    // SAFETY: `esd` points into `c.rollup` or `c.dim`.
    if unsafe { (*esd).overflow } {
        ptr::null()
    } else {
        esd
    }
}

/// Direct live export of `sift_f2_scope_dim_setup` (zero PG throws).
///
/// # Safety
/// All pointers must be valid (`ext` may be null).
pub unsafe extern "C" fn sift_f2_scope_dim_setup(
    sp: *const c_void,
    ext: *const c_void,
    cube: *const SiftScopeCubeAccC,
    sd_out: *mut *const SiftScopeDimC,
    nk_out: *mut u32,
    dim_slot: *mut i32,
    has_dist_out: *mut bool,
) -> bool {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` is valid.
    unsafe { r3_pg_scope_spec_info(sp, ptr::null(), &mut info) };
    // SAFETY: `cube` is valid.
    let c = unsafe { &*cube };
    if info.map_each {
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for &slot in &info.map_slots[..nmap] {
            let att = usize::from(slot);
            if att >= usize::from(c.shape.nmeas) || c.leaf.is_null() {
                return false;
            }
            // SAFETY: `att < c.shape.nmeas`.
            if (unsafe { (*c.leaf.add(att)).zflags } & SIFT_SLA_SKIP) != 0 {
                return false;
            }
        }
    }
    let naggs = info.naggs.max(0) as usize;
    let mut needs_mm = false;
    let mut agg_fclauses = Vec::with_capacity(naggs);
    for j in 0..naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `j < naggs`.
        unsafe { r3_pg_scope_agg_desc(sp, j as i32, &mut ad) };
        agg_fclauses.push(ad.fclause);
        if ad.kind == 4 || ad.kind == 5 {
            needs_mm = true;
        }
        if ad.kind == SAGG_COUNT_DISTINCT {
            // SAFETY: `has_dist_out` is writable.
            unsafe {
                *has_dist_out = true;
            }
        }
        if !ad.is_map && ad.kind != SAGG_COUNT_STAR && ad.kind != SAGG_COUNT_DISTINCT {
            let att = ad.attno;
            if att < 0 || (att as u16) >= c.shape.nmeas || c.leaf.is_null() {
                return false;
            }
            // SAFETY: `att < c.shape.nmeas`.
            if (unsafe { (*c.leaf.add(att as usize)).zflags } & SIFT_SLA_SKIP) != 0 {
                return false;
            }
        }
        if (1..=63).contains(&ad.fclause) {
            if ad.is_map {
                let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
                for &slot in &info.map_slots[..nmap] {
                    // SAFETY: pure Rust bin check.
                    if !unsafe { sift_f2_scope_ext_bin_ok(cube, i32::from(slot)) } {
                        return false;
                    }
                }
            } else {
                // SAFETY: pure Rust bin check.
                if !unsafe { sift_f2_scope_ext_bin_ok(cube, ad.attno) } {
                    return false;
                }
            }
        }
    }
    if needs_mm && !c.shape.minmax {
        return false;
    }
    let mut sd: *const SiftScopeDimC = ptr::null();
    let mut nk = 0u32;
    let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
    // SAFETY: `sift_f2_scope_select_dim` is pure Rust.
    if !unsafe {
        sift_f2_scope_select_dim(
            cube,
            info.use_rollup,
            info.dim_mask,
            &mut sd,
            &mut nk,
            ptr::null_mut(),
            ds.as_mut_ptr(),
        )
    } {
        return false;
    }
    let mut fdims = vec![0i32; info.ndim_filters.max(0) as usize];
    let mut gdims = vec![0i32; info.ngroup_dims.max(0) as usize];
    // SAFETY: fills `fdims` and `gdims`.
    unsafe {
        r3_pg_scope_dim_filter_and_group_dims(
            sp,
            if fdims.is_empty() {
                ptr::null_mut()
            } else {
                fdims.as_mut_ptr()
            },
            if gdims.is_empty() {
                ptr::null_mut()
            } else {
                gdims.as_mut_ptr()
            },
        );
    }
    if !check_dim_slots_present(&ds, &fdims, &gdims, &agg_fclauses, !ext.is_null()) {
        return false;
    }
    // SAFETY: outputs are valid writable pointers.
    unsafe {
        *sd_out = sd;
        *nk_out = nk;
        ptr::copy_nonoverlapping(ds.as_ptr(), dim_slot, SIFT_SCOPE_DIMS_CAP);
    }
    true
}

/// Direct live export of `sift_f2_scope_map_dim_acc` (zero PG throws).
///
/// # Safety
/// All pointers must be valid (`ext`, `ge`, `gb` may be null when unused).
pub unsafe extern "C" fn sift_f2_scope_map_dim_acc(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    ext: *const c_void,
    shape: SiftScopeShapeC,
    keys: *const i64,
    dim_slot: *const i32,
    cnt: u64,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    attno: i32,
    aggs: *mut ScopeAggAccC,
    has_rows: *mut bool,
    inexact: *mut bool,
) {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    // SAFETY: `has_rows` is writable.
    unsafe {
        *has_rows = true;
    }
    let slot_nn = if info.map_each && attno >= 0 {
        // SAFETY: `gm[attno]` is valid when `info.map_each` is true.
        unsafe { (*gm.add(attno as usize)).nn }
    } else {
        0
    };
    for j in 0..info.naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `j < info.naggs`.
        unsafe { r3_pg_scope_agg_desc(sp, j, &mut ad) };
        if ad.kind == SAGG_COUNT_DISTINCT {
            continue;
        }
        if ad.fclause != 0 {
            // SAFETY: non-throwing Rust filter check.
            let matched = unsafe {
                sift_f2_scope_ext_filter_matches(
                    sp, sc, dx, ext, j, ad.fclause, keys, dim_slot, inexact,
                )
            };
            // SAFETY: `inexact` is valid.
            if unsafe { *inexact } {
                return;
            }
            if !matched {
                continue;
            }
        }
        let use_att = if ad.is_map { attno } else { ad.attno };
        let (m_nn, m_sum, m_sum_f, is_flt, ext_mm, bin_cnt) =
            crate::f2::scope::exec::map_dim::extract_dim_group_meas(
                shape, gm, ge, gb, use_att, cnt, ad.kind, ad.fclause, !ad.is_map,
            );
        // SAFETY: `aggs[j]` is valid.
        let mut st: ScopeAggAccState = unsafe { (*aggs.add(j as usize)).to_state() };
        if !crate::f2::scope::common::acc_dim_group_exact(
            &mut st,
            ad.kind,
            ad.fclause,
            ad.is_map,
            info.map_each,
            cnt,
            slot_nn,
            m_nn,
            m_sum,
            m_sum_f,
            is_flt,
            ext_mm,
            bin_cnt,
        ) {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            return;
        }
        // SAFETY: `aggs[j]` is writable.
        unsafe {
            *aggs.add(j as usize) = ScopeAggAccC::from_state(st);
        }
    }
}

fn read_exact_dset_count(
    c: &SiftScopeCubeAccC,
    slot: u32,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<Option<u64>, SiftStatus> {
    let idx = slot as usize;
    // SAFETY: `c.dset[idx]` checked non-null before dereference.
    let ovf = !c.dset[idx].is_null() && unsafe { (*c.dset[idx]).overflow };
    if c.shape.ndsets <= slot as u8 || ovf {
        *inexact = true;
        return Ok(None);
    }
    let mut n = 0u32;
    let mut ids: *const i64 = ptr::null();
    // SAFETY: computes distinct count under `SIFT_HOST_TRY`.
    let st = unsafe { r3_pg_scope_dset_ids(c, slot, &mut n, &mut ids, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(Some(u64::from(n)))
}

#[allow(clippy::too_many_arguments)]
fn accumulate_presence_dist(
    ids: &[i64],
    need_mask: SiftMeasMaskC,
    grp_masks: &[SiftMeasMaskC],
    grp_idx: &[usize],
    ngrps: usize,
    grp_dist: &mut [u64],
    inexact: &mut bool,
    err: *mut SiftErrBuf,
    mut probe: impl FnMut(
        i64,
        &mut SiftMeasMaskC,
        &mut SiftMeasMaskC,
        &mut bool,
        &mut bool,
    ) -> SiftStatus,
) -> Result<bool, SiftStatus> {
    for &id in ids {
        check_interrupts(err)?;
        let mut present = SiftMeasMaskC::default();
        let mut skip = SiftMeasMaskC::default();
        let mut unknown = false;
        let mut hit = false;
        let st = probe(id, &mut present, &mut skip, &mut unknown, &mut hit);
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !hit {
            if unknown {
                *inexact = true;
                return Ok(false);
            }
            continue;
        }
        if unknown || mm_any(mm_and(skip, need_mask)) {
            *inexact = true;
            return Ok(false);
        }
        for i in 0..ngrps {
            if mm_any(mm_and(present, grp_masks[i])) {
                grp_dist[grp_idx[i]] += 1;
            }
        }
    }
    Ok(true)
}

/// Live C-ABI cutover of `sift_f2_scope_can_ent_month_dist`.
///
/// # Safety
/// All pointers must be valid (`w` may be null).
pub unsafe extern "C" fn sift_rs_scope_can_ent_month_dist(
    sp: *const c_void,
    sc: *mut c_void,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    mo_lo: *mut i32,
    mo_hi: *mut i32,
    ids_out: *mut *const i64,
    nent_out: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    let mut em = R3EntMonthInfo::default();
    // SAFETY: `sc` may be null (handled by C helper).
    unsafe { r3_pg_scope_ent_month_info(sc, &mut em) };
    // SAFETY: `cube` is valid.
    let c = unsafe { &*cube };
    let dset0_ok = if c.shape.ndsets > 0 && !c.dset[0].is_null() {
        // SAFETY: `c.dset[0]` is non-null and valid.
        unsafe {
            let d = &*c.dset[0];
            !d.overflow && d.n <= DIST_FALLBACK_MAX_MEMBERS
        }
    } else {
        false
    };
    // SAFETY: `w` is null or valid.
    let w_ref = unsafe { w.as_ref() };
    let range = map_dim_dist_months(info.by_month, w_ref, grain, bucket);
    if !em.has_entity
        || !em.has_em
        || em.need_summary_excl
        || (!info.has_dim_usage && em.has_live_changes)
        || !dset0_ok
        || range.is_none()
    {
        // SAFETY: `ok_out` is writable.
        unsafe {
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }
    let (lo, hi) = range.unwrap_or((0, 0));
    // SAFETY: `mo_lo` and `mo_hi` are writable.
    unsafe {
        *mo_lo = lo;
        *mo_hi = hi;
    }
    // SAFETY: fetches sorted distinct IDs under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { r3_pg_scope_dset_ids(cube, 0, nent_out, ids_out, err) });
    // SAFETY: `ok_out` is writable.
    unsafe {
        *ok_out = true;
    }
    SiftStatus::Ok
}

#[inline]
fn mm_any(m: SiftMeasMaskC) -> bool {
    (m.w[0] | m.w[1]) != 0
}

#[inline]
fn mm_and(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC {
        w: [a.w[0] & b.w[0], a.w[1] & b.w[1]],
    }
}

#[inline]
fn mm_or(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC {
        w: [a.w[0] | b.w[0], a.w[1] | b.w[1]],
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_map_each_dist(
    sc: *mut c_void,
    sp: *const c_void,
    info: &R3ScopeSpecInfo,
    w: *const ScopeMonthWindowC,
    grain: u32,
    month: i32,
    c: &SiftScopeCubeAccC,
    d1m: i32,
    slot_grp: &[i32],
    ngroups: usize,
    grp_dist: &mut [u64],
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut grp_masks = [SiftMeasMaskC::default(); SIFT_SCOPE_LAYOUT_MEAS];
    let mut grp_idx = [0usize; SIFT_SCOPE_LAYOUT_MEAS];
    let mut ngrps = 0usize;
    let mut need_mask = SiftMeasMaskC::default();
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());

    for (g, gdist_slot) in grp_dist.iter_mut().enumerate().take(ngroups) {
        let mut gm = SiftMeasMaskC::default();
        let mut any_zero_nnull = false;
        let mut nslots_in_g = 0usize;
        let mut only_attno = -1i32;
        for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
            let attno = usize::from(info.map_slots[s]);
            // SAFETY: `attno < c.shape.nmeas`.
            let nnull = unsafe { (*c.leaf.add(attno)).nnull };
            if sg != g as i32 || c.row_count <= nnull {
                continue;
            }
            gm.w[attno / 64] |= 1u64 << (attno & 63);
            nslots_in_g += 1;
            only_attno = attno as i32;
            if nnull == 0 {
                any_zero_nnull = true;
            }
        }
        if !mm_any(gm) {
            continue;
        }
        if info.by_member {
            *gdist_slot = 1;
        } else if any_zero_nnull {
            let Some(n) = read_exact_dset_count(c, 0, inexact, err)? else {
                return Ok(false);
            };
            *gdist_slot = n;
        } else if nslots_in_g == 1 && c.shape.ndsets >= 2 && only_attno == d1m {
            let Some(n) = read_exact_dset_count(c, 1, inexact, err)? else {
                return Ok(false);
            };
            *gdist_slot = n;
        } else {
            if ngrps >= SIFT_SCOPE_LAYOUT_MEAS {
                *inexact = true;
                return Ok(false);
            }
            grp_masks[ngrps] = gm;
            grp_idx[ngrps] = g;
            ngrps += 1;
            need_mask = mm_or(need_mask, gm);
        }
    }
    if ngrps == 0 {
        return Ok(true);
    }
    let prep =
        crate::f2::scope::exec::map_dim::query_ent_month_dist(sp, sc, w, grain, month, c, err)?;
    let Some(prep) = prep else {
        let mut em = R3EntMonthInfo::default();
        // SAFETY: reads entity-month capability flags.
        unsafe { r3_pg_scope_ent_month_info(sc, &mut em) };
        // SAFETY: `w` is null or valid.
        let drange = map_dim_dist_days(info.by_month, unsafe { w.as_ref() }, grain, month);
        let dset0_ok = if c.shape.ndsets > 0 && !c.dset[0].is_null() {
            // SAFETY: `c.dset[0]` is non-null and valid.
            unsafe {
                let d = &*c.dset[0];
                !d.overflow && d.n <= DIST_FALLBACK_MAX_MEMBERS
            }
        } else {
            false
        };
        if !em.has_entity
            || !em.has_em_days
            || !em.has_em
            || em.need_summary_excl
            || em.has_live_changes
            || !dset0_ok
            || drange.is_none()
        {
            *inexact = true;
            return Ok(false);
        }
        let (d_lo, d_hi) = drange.unwrap_or((0, 0));
        let mut ids_ptr: *const i64 = ptr::null();
        let mut nent = 0u32;
        // SAFETY: fetches distinct IDs under `SIFT_HOST_TRY`.
        let st = unsafe { r3_pg_scope_dset_ids(c, 0, &mut nent, &mut ids_ptr, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let ids = if nent > 0 && !ids_ptr.is_null() {
            // SAFETY: `ids_ptr` holds `nent` valid `i64`s.
            unsafe { slice::from_raw_parts(ids_ptr, nent as usize) }
        } else {
            &[]
        };
        return accumulate_presence_dist(
            ids,
            need_mask,
            &grp_masks,
            &grp_idx,
            ngrps,
            grp_dist,
            inexact,
            err,
            |id, present, skip, unknown, hit| {
                // SAFETY: checks day presence under `SIFT_HOST_TRY`.
                unsafe {
                    r3_pg_scope_em_day_presence(
                        sc,
                        id,
                        d_lo,
                        d_hi,
                        info.excl_col == 0,
                        need_mask,
                        grp_masks.as_ptr(),
                        ngrps as i32,
                        present,
                        skip,
                        unknown,
                        hit,
                        err,
                    )
                }
            },
        );
    };

    let ids = if prep.nent > 0 && !prep.ids_ptr.is_null() {
        // SAFETY: `ids_ptr` holds `nent` valid `i64`s.
        unsafe { slice::from_raw_parts(prep.ids_ptr, prep.nent as usize) }
    } else {
        &[]
    };
    accumulate_presence_dist(
        ids,
        need_mask,
        &grp_masks,
        &grp_idx,
        ngrps,
        grp_dist,
        inexact,
        err,
        |id, present, skip, _unknown, hit| {
            // SAFETY: checks month presence under `SIFT_HOST_TRY`.
            unsafe {
                r3_pg_scope_em_month_presence(
                    sc,
                    id,
                    prep.mo_lo,
                    prep.mo_hi,
                    info.excl_col == 0,
                    need_mask,
                    grp_masks.as_ptr(),
                    ngrps as i32,
                    present,
                    skip,
                    hit,
                    err,
                )
            }
        },
    )
}

/// Live C-ABI cutover of `sift_f2_scope_map_each_emit`.
///
/// # Safety
/// All pointers must be valid (`kr_vals`/`kr_nulls` may be null).
pub unsafe extern "C" fn sift_rs_scope_map_each_emit(
    sc: *mut c_void,
    sp: *const c_void,
    w: *const ScopeMonthWindowC,
    grain: u32,
    d1m: i32,
    key: Datum,
    month: i32,
    cube: *const SiftScopeCubeAccC,
    kr_vals: *const Datum,
    kr_nulls: *const bool,
    merged_keys: i64,
    member_key_datum: Datum,
    emit_fn: *const c_void,
    arg: *mut c_void,
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    // SAFETY: `cube` is valid.
    let c = unsafe { &*cube };
    if info.nmap_active == 0 || c.row_count == 0 {
        // SAFETY: `sp` is valid.
        if unsafe { r3_pg_scope_is_scalar(sp) } {
            // SAFETY: emits zero row under `SIFT_HOST_TRY`.
            return unsafe { r3_pg_scope_emit_zero_map(sp, key, emit_fn, arg, err) };
        }
        return SiftStatus::Ok;
    }
    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
    for &slot in &info.map_slots[..nmap] {
        let att = usize::from(slot);
        let bad = att >= usize::from(c.shape.nmeas) || c.leaf.is_null() || {
            // SAFETY: `att < c.shape.nmeas` and `c.leaf` is non-null.
            (unsafe { (*c.leaf.add(att)).zflags } & SIFT_SLA_SKIP) != 0
        };
        if bad {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            return SiftStatus::Ok;
        }
    }
    let mut has_dist = false;
    for j in 0..info.naggs {
        let mut ad = R3ScopeAggDesc::default();
        // SAFETY: `j < info.naggs`.
        unsafe { r3_pg_scope_agg_desc(sp, j, &mut ad) };
        if ad.kind == SAGG_COUNT_DISTINCT {
            has_dist = true;
            break;
        }
    }
    let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
    let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
    // SAFETY: `slot_grp` and `grp_rep` have `SIFT_SCOPE_LAYOUT_MEAS` entries.
    let ngroups =
        unsafe { sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr()) }
            as usize;
    let mut grp_dist = [0u64; SIFT_SCOPE_LAYOUT_MEAS];
    let mut inex = false;
    if has_dist {
        match compute_map_each_dist(
            sc,
            sp,
            &info,
            w,
            grain,
            month,
            c,
            d1m,
            &slot_grp,
            ngroups,
            &mut grp_dist,
            &mut inex,
            err,
        ) {
            Ok(true) => {}
            Ok(false) => {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = inex;
                }
                return SiftStatus::Ok;
            }
            Err(st) => return st,
        }
    }

    let mut emitted = false;
    for g in 0..ngroups {
        let mut syn_leaf = SiftScopeLeafAggC::default();
        // SAFETY: zeroed synthetic cube populated below.
        let mut syn: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        syn.leaf = &raw mut syn_leaf;
        let mut use_attno = i32::from(info.map_slots[grp_rep[g] as usize]);
        let mut nslots_in_g = 0i32;
        let mut have_rows = false;
        let mut dst_view = leaf_to_merge_view(&syn_leaf);
        for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
            let attno = usize::from(info.map_slots[s]);
            // SAFETY: `attno < c.shape.nmeas`.
            let src_leaf = unsafe { &*c.leaf.add(attno) };
            if sg != g as i32 || c.row_count <= src_leaf.nnull {
                continue;
            }
            nslots_in_g += 1;
            use_attno = attno as i32;
            if ngroups != nmap {
                let src_view = leaf_to_merge_view(src_leaf);
                let mut tnn = syn.row_count;
                crate::f2::scope::common::merge_slot_leaf_exact(
                    &mut dst_view,
                    &mut tnn,
                    &src_view,
                    c.row_count,
                    !have_rows,
                );
                syn.row_count = tnn;
            }
            have_rows = true;
        }
        if !have_rows {
            continue;
        }
        apply_merge_view(&mut syn_leaf, &dst_view);
        if (syn_leaf.zflags & SIFT_SLA_SKIP) != 0 {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            return SiftStatus::Ok;
        }
        let use_c: *const SiftScopeCubeAccC = if ngroups != nmap {
            syn.shape = c.shape;
            syn.shape.nmeas = 1;
            syn.shape.float_meas = SiftMeasMaskC {
                w: [
                    if (syn_leaf.zflags & SIFT_SLA_FLOAT) != 0 {
                        1
                    } else {
                        0
                    },
                    0,
                ],
            };
            syn.shape.bin_meas = SiftMeasMaskC {
                w: [
                    if (syn_leaf.zflags & SIFT_SLA_BINS) != 0 {
                        1
                    } else {
                        0
                    },
                    0,
                ],
            };
            &raw const syn
        } else {
            cube
        };
        let mut grp_emitted = false;
        // SAFETY: emits one map-each group under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            r3_pg_scope_emit_map_each_group(
                sc,
                sp,
                w,
                grain,
                d1m,
                key,
                month,
                cube,
                use_c,
                ngroups as i32,
                grp_rep[g],
                use_attno,
                nslots_in_g,
                grp_dist[g],
                kr_vals,
                kr_nulls,
                merged_keys,
                member_key_datum,
                emit_fn,
                arg,
                inexact,
                &mut grp_emitted,
                err,
            )
        });
        // SAFETY: `inexact` is valid.
        if unsafe { *inexact } {
            return SiftStatus::Ok;
        }
        emitted |= grp_emitted;
    }
    // SAFETY: `sp` is valid.
    if !emitted && unsafe { r3_pg_scope_is_scalar(sp) } {
        // SAFETY: emits zero row under `SIFT_HOST_TRY`.
        return unsafe { r3_pg_scope_emit_zero_map(sp, key, emit_fn, arg, err) };
    }
    SiftStatus::Ok
}
