//! Live Rust replacement for `src/col/f2/cube/dirty_sub.c`.
//!
//! Granule/slice subtraction and partial L1 node patching for `L1_MEAS_ONLY`
//! incremental scope refresh.

use core::ffi::{c_char, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::cube::abi::{
    SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_L1_HAS_IMPURE, SIFT_L1_REL_OFF,
    SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_PURE_GRANULE, SIFT_SLA_BINS,
    SIFT_SLA_SKIP, SIFT_SLA_SUMSQ_OVF, SIFT_SMETA_CLUSTERED_11, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftCubeKeyPlanC, SiftDsetGoneC,
    SiftKeyNodeRecC, SiftKeySubStateC, SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayTableC,
    SiftScopeDictMapC, SiftScopeDirtyC, SiftScopeGranCubeC, SiftScopeGranRangeC, SiftScopeGranRefC,
    SiftScopeL1NodeC, SiftScopeLeafAggC, SiftScopeMetaC, SiftScopeMonthTableC, SiftScopePairMapC,
    SiftScopeRowsC, SiftScopeRowsFullC, SiftScopeShapeC, SiftScopeSubLossC,
    sift_f2a_gran_source_cube, sift_f2a_gran_source_rows, sift_f2a_l1_encode_full,
    sift_f2a_mcxt_delete, sift_f2a_phase_visit_dirty_sub, sift_f2a_scope_node_at,
    sift_f2a_scope_node_part_id, sift_f2a_scope_slice_cube_needs, sift_f2a_spec_sub_info,
};
use crate::f2::cube::cube::{
    scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner, shape_equal_ref,
    sift_rs_f2a_scube_sub_tracked, sift_rs_f2a_smonth_add_rows, sift_rs_f2a_smonth_merge,
    sift_rs_f2a_smonth_merge_cube, sift_scube_bytes, sift_scube_free, sift_smonth_find,
    sift_smonth_free, sift_smonth_sort, smonth_get_inner,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_scube_merge_leaves, sift_rs_f2a_sday_add_rows, sift_rs_f2a_sday_merge,
    sift_rs_f2a_sday_merge_cube, sift_rs_f2a_smonth_from_days, sift_scope_day_end,
    sift_scope_day_of, sift_scope_day_start, sift_sday_free, sift_sday_sort,
};
use crate::f2::cube::delta::need_all_mask;
use crate::f2::cube::dirty::{
    block_end, mm_andnot, mm_or, mm_set, mm_test, mm_zero, scube_leaf_add_f,
    sift_rs_f2a_scope_load_l1_node_state, sift_rs_f2a_scope_load_l2_state,
    sift_rs_f2a_scope_repair_l2_from_l1, sift_rs_f2a_scope_sub_state_ensure_excl,
    sift_rs_f2a_scope_sub_state_init, sift_scope_apply_repair, sift_scope_fold_repair,
    sift_scope_sub_state_free, sub_loss_any_group, sub_loss_any_leaf,
};
use crate::f2::cube::extrema::{ext_sub2, time_merge, time_sub};
use crate::f2::cube::object::{sift_rs_f2a_scope_node_has_member, sift_rs_f2a_scope_node_refs};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_owns_key;
use crate::f2::cube::repair_plan::{
    sift_dset_gone_dirty, sift_psub_free, sift_rs_f2a_psub_begin, sift_rs_f2a_psub_finish,
    sift_rs_f2a_psub_sub, sift_rs_f2a_psub_sub_many, sift_rs_f2a_scope_sub_dsets_exact,
};
use crate::f2::cube::route::sift_rs_f2a_scope_ent_route;
use crate::f2::cube::row_delta::sift_scope_keep_l2;
use crate::f2::cube::{palloc, pfree};

#[inline]
fn loss_or(dst: &mut SiftScopeSubLossC, src: &SiftScopeSubLossC) {
    dst.leaves = mm_or(dst.leaves, src.leaves);
    dst.groups = mm_or(dst.groups, src.groups);
    dst.dsets |= src.dsets;
    dst.float_leaves = mm_or(dst.float_leaves, src.float_leaves);
    dst.float_groups = mm_or(dst.float_groups, src.float_groups);
    dst.time_lost |= src.time_lost;
}

use crate::f2::cube::cube::sub_month::float_cancelled as sub_float_cancelled;

#[inline]
pub(crate) fn gran_in_ranges(retired: &[SiftScopeGranRangeC], gidx: u32) -> bool {
    for r in retired {
        if gidx >= r.lo && gidx < r.hi {
            return true;
        }
    }
    false
}

#[inline]
fn ci128_sub(
    a: crate::f2::cube::abi::SiftCI128A8,
    b: crate::f2::cube::abi::SiftCI128A8,
) -> crate::f2::cube::abi::SiftCI128A8 {
    let av = (a.lo as u128) | ((a.hi as u128) << 64);
    let bv = (b.lo as u128) | ((b.hi as u128) << 64);
    let r = av.wrapping_sub(bv);
    crate::f2::cube::abi::SiftCI128A8 {
        lo: r as u64,
        hi: (r >> 64) as u64,
    }
}

#[inline]
pub(crate) fn leaf_bin_sub(l: &mut SiftScopeLeafAggC, o: &SiftScopeLeafAggC) {
    if (l.zflags & SIFT_SLA_BINS) == 0 || (o.zflags & SIFT_SLA_BINS) == 0 {
        l.zflags &= !SIFT_SLA_BINS;
        return;
    }
    for b in 0..5 {
        l.bin_n[b] = l.bin_n[b].wrapping_sub(o.bin_n[b]);
    }
}

unsafe fn sub_day_table(
    dst: *mut SiftScopeDayTableC,
    src: *const SiftScopeDayTableC,
    loss: &mut SiftScopeSubLossC,
    time_lost: Option<&mut bool>,
    widen_days: bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if src.is_null() {
            return true;
        }
        let (dr, sr) = (&mut *dst, &*src);
        if sr.n == 0 {
            return true;
        }

        sift_sday_sort(dst);
        sift_sday_sort(src);

        let mut tl = false;
        let dnm = usize::from(dr.shape.nmeas);
        let snm = usize::from(sr.shape.nmeas);
        for se in sift_pg_base::guard::opt_slice(sr.e, sr.n as usize) {
            let mut de_idx: Option<usize> = None;
            for j in 0..(dr.n as usize) {
                if (*dr.e.add(j)).day_id == se.day_id {
                    de_idx = Some(j);
                    break;
                }
            }
            let Some(dj) = de_idx else {
                return false;
            };
            let de = &mut *dr.e.add(dj);
            if de.row_count < se.row_count {
                return false;
            }
            if de.row_count == se.row_count {
                de.row_count = 0;
                continue;
            }
            let rem_rc = de.row_count - se.row_count;
            for m in 0..dnm {
                let (dl, sl) = (
                    &mut *dr.meas.add((de.slot as usize) * dnm + m),
                    &*sr.meas.add((se.slot as usize) * snm + m),
                );
                let fl = mm_test(dr.shape.float_meas, m as u32);
                let gross = dl.sum_f;
                let src_has = se.row_count > sl.nnull;
                if (sl.zflags & SIFT_SLA_SKIP) != 0 {
                    dl.zflags |= SIFT_SLA_SKIP;
                    continue;
                }
                dl.nnull = dl.nnull.wrapping_sub(sl.nnull);
                dl.sum = ci128_sub(dl.sum, sl.sum);
                dl.sum_f -= sl.sum_f;
                dl.sumsq = ci128_sub(dl.sumsq, sl.sumsq);
                dl.zflags |= sl.zflags & SIFT_SLA_SUMSQ_OVF;
                let ext_lost = ext_sub2(
                    &dr.shape,
                    m as u32,
                    src_has,
                    rem_rc - dl.nnull,
                    &mut dl.min,
                    &mut dl.max,
                    &mut dl.min_cnt,
                    &mut dl.max_cnt,
                    &mut dl.min2_pack,
                    &mut dl.max2_pack,
                    sl.min,
                    sl.max,
                    sl.min_cnt,
                    sl.max_cnt,
                    sl.min2_pack,
                    sl.max2_pack,
                );
                if ext_lost {
                    mm_set(&mut loss.leaves, m as u32);
                }
                if rem_rc == dl.nnull {
                    dl.sum_f = 0.0;
                } else if src_has && fl && sub_float_cancelled(gross, dl.sum_f) {
                    mm_set(&mut loss.float_leaves, m as u32);
                }
                leaf_bin_sub(dl, sl);
            }
            de.row_count = rem_rc;
            let mut tnn = u64::from(de.time_nn);
            let mut tlo = u64::from(de.time_min_cnt);
            let mut thi = u64::from(de.time_max_cnt);
            let lost = time_sub(
                &mut de.has_time,
                &mut de.time_min,
                &mut de.time_max,
                &mut tnn,
                &mut tlo,
                &mut thi,
                se.has_time,
                se.time_min,
                se.time_max,
                u64::from(se.time_nn),
                u64::from(se.time_min_cnt),
                u64::from(se.time_max_cnt),
                de.row_count,
            );
            de.time_nn = if tnn <= u64::from(u32::MAX) {
                tnn as u32
            } else {
                0
            };
            de.time_min_cnt = if tlo <= u64::from(u32::MAX) {
                tlo as u32
            } else {
                0
            };
            de.time_max_cnt = if thi <= u64::from(u32::MAX) {
                thi as u32
            } else {
                0
            };
            if lost {
                tl = true;
                if widen_days {
                    de.time_min = sift_scope_day_start(de.day_id);
                    de.time_max = sift_scope_day_end(de.day_id) - 1;
                    de.time_min_cnt = 0;
                    de.time_max_cnt = 0;
                }
            }
        }
        if let Some(t) = time_lost
            && tl
        {
            *t = true;
        }
        let mut w = 0usize;
        for j in 0..(dr.n as usize) {
            {
                let e = *dr.e.add(j);
                if e.row_count > 0 {
                    *dr.e.add(w) = e;
                    w += 1;
                }
            }
        }
        dr.n = w as u32;
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_leaves(
    all: *mut SiftScopeCubeAccC,
    mo: *mut SiftScopeMonthTableC,
    day: *mut SiftScopeDayTableC,
    l1_sh: SiftScopeShapeC,
    adds: *const SiftKeySubStateC,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_f2a_phase_visit_dirty_sub(0);
        for ag in sift_pg_base::guard::opt_slice(adds, n as usize) {
            crate::try_status!(sift_rs_f2a_scube_merge_leaves(all, &ag.all, err));
            if !mo.is_null() {
                let mor = &mut *mo;
                for ame in sift_pg_base::guard::opt_slice(ag.months.e, ag.months.n as usize) {
                    let mut c = ptr::null_mut();
                    crate::try_status!(smonth_get_inner(mo, ame.month_id, l1_sh, &mut c, err));
                    let before = sift_scube_bytes(c);
                    crate::try_status!(sift_rs_f2a_scube_merge_leaves(c, &ame.cube, err));
                    let after = sift_scube_bytes(c);
                    mor.bytes = mor.bytes.wrapping_add(after.wrapping_sub(before));
                }
            }
            if !day.is_null() {
                crate::try_status!(sift_rs_f2a_sday_merge(
                    day,
                    l1_sh,
                    &ag.days,
                    ptr::null(),
                    err
                ));
            }
        }
        SiftStatus::Ok
    }
}

unsafe fn sub_cube_proj(
    dst: *mut SiftScopeCubeAccC,
    src: *const SiftScopeCubeAccC,
    loss: *mut SiftScopeSubLossC,
    as_l1: bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    // SAFETY: `dst` and `src` are valid.
    let (dsh, ssh) = unsafe { (&(*dst).shape, &(*src).shape) };
    let mut mask = 0u32;
    if !as_l1 || shape_equal_ref(dsh, ssh) {
        // SAFETY: subtracts `src` from `dst`.
        crate::check_status(unsafe {
            sift_rs_f2a_scube_sub_tracked(dst, src, need_all_mask(), loss, &mut mask, err)
        })?;
        return Ok(mask);
    }
    // SAFETY: copies shallow struct view with zeroed dims/rollups/dsets.
    let mut proj = unsafe { *src };
    proj.shape = *dsh;
    // SAFETY: all-zero `SiftScopeDimC` is valid empty dim.
    let empty_dim: crate::f2::cube::abi::SiftScopeDimC = unsafe { core::mem::zeroed() };
    proj.dim = [empty_dim; 8];
    proj.rollup = [empty_dim; 4];
    proj.dset = [ptr::null_mut(); 4];
    // SAFETY: subtracts projected leaf cube.
    let st =
        unsafe { sift_rs_f2a_scube_sub_tracked(dst, &proj, need_all_mask(), loss, &mut mask, err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(mask)
}

unsafe fn sub_month_table(
    dst: *mut SiftScopeMonthTableC,
    src: *const SiftScopeMonthTableC,
    loss: &mut SiftScopeSubLossC,
    time_lost: Option<&mut bool>,
    as_l1: bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if src.is_null() {
            return Ok(true);
        }
        let (dr, sr) = (&mut *dst, &*src);
        if sr.n == 0 {
            return Ok(true);
        }

        sift_smonth_sort(dst);
        sift_smonth_sort(src);

        let mut tl = false;
        for sme in sift_pg_base::guard::opt_slice(sr.e, sr.n as usize) {
            let dm = sift_smonth_find(dst, sme.month_id).cast_mut();
            if dm.is_null() {
                return Ok(false);
            }
            let dmr = &mut *dm;
            if dmr.row_count < sme.cube.row_count {
                return Ok(false);
            }
            if dmr.row_count == sme.cube.row_count {
                dmr.row_count = 0;
                continue;
            }
            let mut mloss = SiftScopeSubLossC::default();
            let _ = sub_cube_proj(dm, &sme.cube, &mut mloss, as_l1, err)?;
            loss_or(loss, &mloss);
            if mloss.time_lost {
                tl = true;
            }
        }
        if let Some(t) = time_lost
            && tl
        {
            *t = true;
        }
        let mut w = 0usize;
        for j in 0..(dr.n as usize) {
            let ej = &mut *dr.e.add(j);
            if ej.cube.row_count > 0 {
                if w != j {
                    *dr.e.add(w) = *ej;
                }
                w += 1;
            } else {
                sift_scube_free(&mut ej.cube);
            }
        }
        dr.n = w as u32;
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn old_member_owned(
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    d: *const SiftScopeDirtyC,
    pm: *const SiftScopePairMapC,
    key: i64,
    member: i64,
    certain: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *certain = true;
        let oldr = &*old;
        if oldr.pair_ckpt_v2.len > 0 || oldr.member_keys.len > 0 {
            let keys = crate::f2::cube::dirty::load_member_keys_vec(old, member, err)?;
            return Ok(keys.binary_search(&key).is_ok());
        }
        if (oldr.hdr.flags & SIFT_SMETA_CLUSTERED_11) != 0 && oldr.ent_route.len > 0 {
            let mut homes = [0i64; 4];
            let mut nh = 0u32;
            let mut kind = 0u32;
            crate::check_status(sift_rs_f2a_scope_ent_route(
                old.cast::<c_void>(),
                member,
                homes.as_mut_ptr(),
                4,
                &mut nh,
                &mut kind,
                err,
            ))?;
            if kind != 0 && nh > 0 {
                return Ok(homes[0] == key);
            }
            return Ok(false);
        }
        if !d.is_null() {
            let dr = &*d;
            let dmems = if dr.nmembers > 0 && !dr.members.is_null() {
                core::slice::from_raw_parts(dr.members, dr.nmembers as usize)
            } else {
                &[]
            };
            if dmems.binary_search(&member).is_ok() {
                if (oldr.hdr.flags & SIFT_SMETA_MULTISET) != 0 {
                    *certain = false;
                    return Ok(false);
                }
                let mut has = false;
                crate::check_status(sift_rs_f2a_scope_node_has_member(
                    old, nd, member, &mut has, err,
                ))?;
                if (nd.flags & SIFT_L1_HAS_BLOOM) == 0 && nd.bloom_len > 0 {
                    return Ok(has);
                }
                if !has {
                    return Ok(false);
                }
                *certain = false;
                return Ok(false);
            }
        }
        if pm.is_null() {
            return Ok(false);
        }
        let mut owns = false;
        crate::check_status(sift_rs_f2a_spm_owns_key(pm, member, key, &mut owns, err))?;
        Ok(owns)
    }
}

/// FFI entrypoint for `sift_scope_fold_row`.
///
/// # Safety
/// `dst` and `rows` must be valid.
pub unsafe fn sift_rs_f2a_scope_fold_row(
    dst: *mut SiftKeySubStateC,
    rows: *const SiftScopeRowsC,
    r: u32,
    map: *const SiftScopeDictMapC,
    bin_cut: *const [f64; 2],
    is_excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (dr, rr) = (&mut *dst, &*rows);
        let (all, months, days) = if is_excl {
            crate::try_status!(sift_rs_f2a_scope_sub_state_ensure_excl(dst, err));
            let ex = &mut *dr.excl;
            (
                ptr::from_mut(&mut ex.all),
                ptr::from_mut(&mut ex.months),
                ptr::from_mut(&mut ex.days),
            )
        } else {
            (
                ptr::from_mut(&mut dr.all),
                ptr::from_mut(&mut dr.months),
                ptr::from_mut(&mut dr.days),
            )
        };
        crate::try_status!(scube_add_row_inner(all, rows, r, map, bin_cut, err));
        let has_t = dr.has_time
            && !rr.time.is_null()
            && (rr.time_null.is_null() || { *rr.time_null.add(r as usize) == 0 });
        if has_t {
            crate::try_status!(sift_rs_f2a_smonth_add_rows(
                months, dr.shape, rows, &r, 1, map, bin_cut, err
            ));
            crate::try_status!(sift_rs_f2a_sday_add_rows(
                days, dr.l1_sh, rows, &r, 1, map, bin_cut, err
            ));
        }
        SiftStatus::Ok
    }
}

pub(crate) mod granule;
pub(crate) mod patch;
pub(crate) mod subtract;

pub(crate) use granule::*;
pub(crate) use patch::*;
pub(crate) use subtract::*;

use granule::collect_granule_contrib;
