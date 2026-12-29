use crate::f2::scope::common::{
    DIST_FALLBACK_MAX_MEMBERS, Datum, SIFT_SCOPE_LAYOUT_MEAS, ScopeAggAccC, ScopeAggDesc,
    ScopeSpecInfo, apply_merge_view, check_interrupts, leaf_to_merge_view, read_agg_desc,
    read_spec_info,
};
use crate::f2::scope::exec::dimension_filter::sift_f2_scope_ext_filter_matches;
use crate::f2::scope::exec::dimensions::{sift_f2_scope_ext_bin_ok, sift_f2_scope_select_dim};
use crate::shared::{
    SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDimC, SiftScopeGroupBinsC, SiftScopeGroupExtC,
    SiftScopeGroupMC, SiftScopeLeafAggC, SiftScopeShapeC,
};
use core::ffi::c_void;
use core::{ptr, slice};
use sift_abi::{HostScope, SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec_ext::{map_dim_dist_days, map_dim_dist_months};
use sift_f2_agg::scope::merge_lookup::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, ScopeAggAccState, ScopeAggregate, ScopeDimMeasure,
    check_dim_slots_present,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_DIMS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP};
#[derive(Copy, Clone, Debug, Default)]
pub struct EntMonthInfo {
    pub has_entity: bool,
    pub has_em: bool,
    pub has_em_days: bool,
    pub need_summary_excl: bool,
    pub has_live_changes: bool,
}
pub(crate) use crate::f2::scope::exec::run::execution::*;
pub unsafe fn sift_f2_scope_build_slot_groups(
    sp: *const sift_abi::handles::SiftAggSpec,
    slot_grp: *mut i32,
    grp_rep: *mut i32,
) -> i32 {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let mut ng = 0i32;
        for i in 0..info.nmap_active {
            let mut found = -1i32;
            for g in 0..ng {
                let rep = *grp_rep.add(g as usize);
                let eq = if info.nmap_groups == 0 {
                    true
                } else {
                    pg_scope_map_slot_lists_equal(sp.cast(), i, rep)
                };
                if eq {
                    found = g;
                    break;
                }
            }
            if found < 0 {
                found = ng;
                *grp_rep.add(ng as usize) = i;
                ng += 1;
            }
            *slot_grp.add(i as usize) = found;
        }
        ng
    }
}
pub unsafe fn sift_f2_scope_ent_dim_view(
    sp: *const sift_abi::handles::SiftAggSpec,
    ec: *const SiftScopeCubeAccC,
) -> *const SiftScopeDimC {
    unsafe {
        if sp.is_null() || ec.is_null() {
            return ptr::null();
        }
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let c = &*ec;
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
        if (*esd).overflow { ptr::null() } else { esd }
    }
}
pub unsafe fn sift_f2_scope_dim_setup(
    sp: *const sift_abi::handles::SiftAggSpec,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    cube: *const SiftScopeCubeAccC,
    sd_out: &mut *const SiftScopeDimC,
    nk_out: &mut u32,
    dim_slot: *mut i32,
    has_dist_out: &mut bool,
) -> bool {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), ptr::null(), &mut info);
        let c = &*cube;
        if info.map_each {
            let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
            for &slot in &info.map_slots[..nmap] {
                let att = usize::from(slot);
                if att >= usize::from(c.shape.nmeas) || c.leaf.is_null() {
                    return false;
                }
                if ((*c.leaf.add(att)).zflags & SIFT_SLA_SKIP) != 0 {
                    return false;
                }
            }
        }
        let naggs = info.naggs.max(0) as usize;
        let mut needs_mm = false;
        let mut agg_fclauses = Vec::with_capacity(naggs);
        for j in 0..naggs {
            let mut ad = ScopeAggDesc::default();
            read_agg_desc(sp.cast(), j as i32, &mut ad);
            agg_fclauses.push(ad.fclause);
            if ad.kind == 4 || ad.kind == 5 {
                needs_mm = true;
            }
            if ad.kind == SAGG_COUNT_DISTINCT {
                *has_dist_out = true;
            }
            if !ad.is_map && ad.kind != SAGG_COUNT_STAR && ad.kind != SAGG_COUNT_DISTINCT {
                let att = ad.attno;
                if att < 0 || (att as u16) >= c.shape.nmeas || c.leaf.is_null() {
                    return false;
                }
                if ((*c.leaf.add(att as usize)).zflags & SIFT_SLA_SKIP) != 0 {
                    return false;
                }
            }
            if (1..=63).contains(&ad.fclause) {
                if ad.is_map {
                    let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
                    for &slot in &info.map_slots[..nmap] {
                        if !sift_f2_scope_ext_bin_ok(cube, i32::from(slot)) {
                            return false;
                        }
                    }
                } else {
                    if !sift_f2_scope_ext_bin_ok(cube, ad.attno) {
                        return false;
                    }
                }
            }
        }
        if needs_mm && !c.shape.minmax {
            return false;
        }
        let (mut sd, mut nk) = (ptr::null(), 0u32);
        let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
        if !sift_f2_scope_select_dim(
            cube,
            info.use_rollup,
            info.dim_mask,
            &mut sd,
            &mut nk,
            ptr::null_mut(),
            ds.as_mut_ptr(),
        ) {
            return false;
        }
        let mut fdims = vec![0i32; info.ndim_filters.max(0) as usize];
        let mut gdims = vec![0i32; info.ngroup_dims.max(0) as usize];
        pg_scope_dim_filter_and_group_dims(
            sp.cast(),
            crate::nullable_mut(&mut fdims),
            crate::nullable_mut(&mut gdims),
        );
        if !check_dim_slots_present(&ds, &fdims, &gdims, &agg_fclauses, !ext.is_null()) {
            return false;
        }
        *sd_out = sd;
        *nk_out = nk;
        ptr::copy_nonoverlapping(ds.as_ptr(), dim_slot, SIFT_SCOPE_DIMS_CAP);
        true
    }
}
pub unsafe fn sift_f2_scope_map_dim_acc(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *const HostScope,
    dx: *const c_void,
    ext: *const crate::scope::exec::run::abi::CSiftScopeDimExt,
    shape: SiftScopeShapeC,
    keys: *const i64,
    dim_slot: *const i32,
    cnt: u64,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    attno: i32,
    aggs: *mut ScopeAggAccC,
    has_rows: &mut bool,
    inexact: &mut bool,
) {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        *has_rows = true;
        let slot_nn = if info.map_each && attno >= 0 {
            (*gm.add(attno as usize)).nn
        } else {
            0
        };
        for j in 0..info.naggs {
            let mut ad = ScopeAggDesc::default();
            read_agg_desc(sp.cast(), j, &mut ad);
            if ad.kind == SAGG_COUNT_DISTINCT {
                continue;
            }
            if ad.fclause != 0 {
                let matched = sift_f2_scope_ext_filter_matches(
                    sp, sc, dx, ext, j, ad.fclause, keys, dim_slot, inexact,
                );
                if *inexact {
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
            let mut st: ScopeAggAccState = (*aggs.add(j as usize)).to_state();
            let agg = ScopeAggregate {
                kind: ad.kind,
                fclause: ad.fclause,
                is_map: ad.is_map,
                map_each: info.map_each,
            };
            let measure = ScopeDimMeasure {
                non_null: m_nn,
                sum: m_sum,
                sum_f: m_sum_f,
                is_float: is_flt,
                minmax: ext_mm,
                bin_count: bin_cnt,
            };
            if !st.accumulate_dim_group_exact(&agg, &measure, cnt, slot_nn) {
                *inexact = true;
                return;
            }
            *aggs.add(j as usize) = ScopeAggAccC::from_state(st);
        }
    }
}
fn read_exact_dset_count(
    c: &SiftScopeCubeAccC,
    slot: u32,
    inexact: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<Option<u64>, SiftStatus> {
    unsafe {
        let idx = slot as usize;
        let ovf = !c.dset[idx].is_null() && (*c.dset[idx]).overflow;
        if c.shape.ndsets <= slot as u8 || ovf {
            *inexact = true;
            return Ok(None);
        }
        let (mut n, mut ids) = (0u32, ptr::null());
        crate::check_status(crate::status_of(
            err,
            pg_scope_dset_ids(c, slot, &mut n, &mut ids),
        ))?;
        Ok(Some(u64::from(n)))
    }
}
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
        let (mut present, mut skip) = (SiftMeasMaskC::default(), SiftMeasMaskC::default());
        let (mut unknown, mut hit) = (false, false);
        crate::check_status(probe(id, &mut present, &mut skip, &mut unknown, &mut hit))?;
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
pub unsafe fn sift_rs_scope_can_ent_month_dist(
    sp: *const sift_abi::handles::SiftAggSpec,
    sc: *mut HostScope,
    w: *const ScopeMonthWindowC,
    grain: u32,
    bucket: i32,
    cube: *const SiftScopeCubeAccC,
    mo_lo: &mut i32,
    mo_hi: &mut i32,
    ids_out: &mut *const i64,
    nent_out: &mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let mut em = EntMonthInfo::default();
        pg_scope_ent_month_info(sc, &mut em);
        let c = &*cube;
        let dset0_ok = if c.shape.ndsets > 0 && !c.dset[0].is_null() {
            let d = &*c.dset[0];
            !d.overflow && d.n <= DIST_FALLBACK_MAX_MEMBERS
        } else {
            false
        };
        let w_ref = w.as_ref();
        let range = map_dim_dist_months(info.by_month, w_ref, grain, bucket);
        if !em.has_entity
            || !em.has_em
            || em.need_summary_excl
            || !dset0_ok
            || range.is_none()
        {
            *ok_out = false;
            return Ok(());
        }
        let (lo, hi) = range.unwrap_or((0, 0));
        *mo_lo = lo;
        *mo_hi = hi;
        pg_scope_dset_ids(cube, 0, nent_out, ids_out)?;
        *ok_out = true;
        Ok(())
    }
}
#[inline]
fn mm_any(m: SiftMeasMaskC) -> bool {
    m.to_wire().any()
}
#[inline]
fn mm_and(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().and(b.to_wire()))
}
#[inline]
fn mm_or(a: SiftMeasMaskC, b: SiftMeasMaskC) -> SiftMeasMaskC {
    SiftMeasMaskC::from_wire(a.to_wire().or(b.to_wire()))
}
fn compute_map_each_dist(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
    info: &ScopeSpecInfo,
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
    unsafe {
        let mut grp_masks = [SiftMeasMaskC::default(); SIFT_SCOPE_LAYOUT_MEAS];
        let mut grp_idx = [0usize; SIFT_SCOPE_LAYOUT_MEAS];
        let (mut ngrps, mut need_mask) = (0usize, SiftMeasMaskC::default());
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for (g, gdist_slot) in grp_dist.iter_mut().enumerate().take(ngroups) {
            let mut gm = SiftMeasMaskC::default();
            let (mut any_zero_nnull, mut nslots_in_g, mut only_attno) = (false, 0usize, -1i32);
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = usize::from(info.map_slots[s]);
                let nnull = (*c.leaf.add(attno)).nnull;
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
                let Some(n) = read_exact_dset_count(c, 0, inexact, &mut *err)? else {
                    return Ok(false);
                };
                *gdist_slot = n;
            } else if nslots_in_g == 1 && c.shape.ndsets >= 2 && only_attno == d1m {
                let Some(n) = read_exact_dset_count(c, 1, inexact, &mut *err)? else {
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
        let prep = crate::f2::scope::exec::map_dim::query_ent_month_dist(
            sp, sc, w, grain, month, c, &mut *err,
        )?;
        let Some(prep) = prep else {
            let mut em = EntMonthInfo::default();
            pg_scope_ent_month_info(sc, &mut em);
            let drange = map_dim_dist_days(info.by_month, w.as_ref(), grain, month);
            let dset0_ok = if c.shape.ndsets > 0 && !c.dset[0].is_null() {
                let d = &*c.dset[0];
                !d.overflow && d.n <= DIST_FALLBACK_MAX_MEMBERS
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
            let (mut ids_ptr, mut nent) = (ptr::null(), 0u32);
            crate::check_status(crate::status_of(
                &mut *err,
                pg_scope_dset_ids(c, 0, &mut nent, &mut ids_ptr),
            ))?;
            let ids = if nent > 0 && !ids_ptr.is_null() {
                slice::from_raw_parts(ids_ptr, nent as usize)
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
                    crate::status_of(
                        &mut *err,
                        pg_scope_em_day_presence(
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
                        ),
                    )
                },
            );
        };
        let mut em = EntMonthInfo::default();
        pg_scope_ent_month_info(sc, &mut em);
        if em.has_live_changes {
            if !crate::f2::scope::exec::map_dim::prepare_gone_checked(sc, prep.span, inexact)
                .map_err(|e| crate::status_of(&mut *err, Err(e)))?
            {
                return Ok(false);
            }
            let nmeas = usize::from(c.shape.nmeas);
            return crate::f2::scope::exec::map_dim::for_each_ent_month_cube(
                sc,
                sp,
                &prep,
                c,
                c"sift map each distinct entity",
                inexact,
                err,
                |_ei, ec, inexact| {
                    let mut present = SiftMeasMaskC::default();
                    for wi in 0..2 {
                        let mut bits = need_mask.w[wi];
                        while bits != 0 {
                            let b = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let attno = wi * 64 + b;
                            if attno >= nmeas {
                                continue;
                            }
                            if crate::f2::scope::exec::map_dim::leaf_is_skipped(ec, attno) {
                                *inexact = true;
                                return Ok(());
                            }
                            if ec.row_count > (*ec.leaf.add(attno)).nnull {
                                present.w[wi] |= 1u64 << b;
                            }
                        }
                    }
                    for k in 0..ngrps {
                        if mm_any(mm_and(present, grp_masks[k])) {
                            grp_dist[grp_idx[k]] = grp_dist[grp_idx[k]].wrapping_add(1);
                        }
                    }
                    Ok(())
                },
            );
        }
        let ids = if prep.nent > 0 && !prep.ids_ptr.is_null() {
            slice::from_raw_parts(prep.ids_ptr, prep.nent as usize)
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
                crate::status_of(
                    &mut *err,
                    pg_scope_em_month_presence(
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
                    ),
                )
            },
        )
    }
}
pub unsafe fn sift_rs_scope_map_each_emit(
    sc: *mut HostScope,
    sp: *const sift_abi::handles::SiftAggSpec,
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
    arg: *mut sift_abi::PgCustomScanState,
    inexact: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut info = ScopeSpecInfo::default();
        read_spec_info(sp.cast(), sc, &mut info);
        let c = &*cube;
        if info.nmap_active == 0 || c.row_count == 0 {
            return crate::status_of(err, emit_empty_map(sp.cast(), key, emit_fn, arg));
        }
        let nmap = (info.nmap_active.max(0) as usize).min(info.map_slots.len());
        for &slot in &info.map_slots[..nmap] {
            let att = usize::from(slot);
            let bad = att >= usize::from(c.shape.nmeas) || c.leaf.is_null() || {
                ((*c.leaf.add(att)).zflags & SIFT_SLA_SKIP) != 0
            };
            if bad {
                *inexact = true;
                return SiftStatus::Ok;
            }
        }
        let mut has_dist = false;
        for j in 0..info.naggs {
            let mut ad = ScopeAggDesc::default();
            read_agg_desc(sp.cast(), j, &mut ad);
            if ad.kind == SAGG_COUNT_DISTINCT {
                has_dist = true;
                break;
            }
        }
        let mut slot_grp = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        let mut grp_rep = [0i32; SIFT_SCOPE_LAYOUT_MEAS];
        let ngroups =
            sift_f2_scope_build_slot_groups(sp, slot_grp.as_mut_ptr(), grp_rep.as_mut_ptr())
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
                    *inexact = inex;
                    return SiftStatus::Ok;
                }
                Err(st) => return st,
            }
        }
        let mut emitted = false;
        for g in 0..ngroups {
            let mut syn_leaf = SiftScopeLeafAggC::default();
            let mut syn = SiftScopeCubeAccC::default();
            syn.leaf = &raw mut syn_leaf;
            let mut use_attno = i32::from(info.map_slots[grp_rep[g] as usize]);
            let (mut nslots_in_g, mut have_rows) = (0i32, false);
            let mut dst_view = leaf_to_merge_view(&syn_leaf);
            for (s, &sg) in slot_grp.iter().enumerate().take(nmap) {
                let attno = usize::from(info.map_slots[s]);
                let src_leaf = &*c.leaf.add(attno);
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
                *inexact = true;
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
            crate::try_status!(crate::status_of(
                err,
                pg_scope_emit_map_each_group(
                    sc,
                    sp.cast(),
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
                    &mut grp_emitted
                )
            ));
            if *inexact {
                return SiftStatus::Ok;
            }
            emitted |= grp_emitted;
        }
        if !emitted && crate::f2::scope::exec::run::abi::spec_is_scalar(sp.cast()) {
            return crate::status_of(err, pg_scope_emit_zero_map(sp.cast(), key, emit_fn, arg));
        }
        SiftStatus::Ok
    })
}
