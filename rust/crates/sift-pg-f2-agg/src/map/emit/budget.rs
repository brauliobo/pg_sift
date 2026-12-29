use super::part::{
    PreopenPrepRsArgs, preopen_prep_rs, sift_pg_map_force_agg, sift_pg_map_index_has_pred,
};
use super::{
    CPreaggGranCount, SIFT_GVIS_PER_ROW, cube_info, map_match_frac_impl, map_time_frac_impl,
    sift_agg_map_mem_exact_keys, sift_pg_map_cell_count_get, sift_pg_map_gran_wire_len,
};
use crate::common::{err_failed, finish_out};
use crate::map::abi::{CMapPreagg, CMapPreaggStored, CMapStoredPartCache};
use crate::preagg::elem::dicts::sift_agg_preagg_fn_map;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::{
    ElemWorkEstArgs, PlanCubeInfo, PreopenEstimateCubePrunedArgs, PreopenMemZoneEvalArgs,
    SAGG_COUNT_DISTINCT, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    budget_dominated_eval, elem_cube_per_cell_masked, elem_live_probe_work, elem_raw_budget,
    elem_work_est_masked, preopen_estimate_cube_pruned, preopen_mem_zone_eval,
};
use sift_f2_agg::map_preagg::emit_cost::{
    MapBudgetDirRejectsArgs, MapBudgetRecRejectsArgs, map_budget_dir_rejects,
    map_budget_rec_rejects,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;
use sift_vec::VEC_LEN;
const STACK_PCOLS_CAP: usize = 64;
pub unsafe fn sift_agg_map_budget_dominated(
    m: *const CMapPreagg,
    stored: *const CMapPreaggStored,
) -> bool {
    let mut res = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        if m.is_null() || stored.is_null() {
            return Ok(());
        }
        unsafe {
            let mr = &*m;
            if !mr.dim_ctx.has_mem_filter || sift_pg_map_force_agg() {
                return Ok(());
            }
            let st = &*stored;
            let nsup = st.plan_layout.ncubes;
            let has_pred = sift_pg_map_index_has_pred(st.index);
            if nsup <= 0 || has_pred {
                return Ok(());
            }
            let sup_ptr = st.plan_layout.cube.as_ptr();
            let sup_infos: Vec<PlanCubeInfo<'_>> = opt_slice(sup_ptr, nsup as usize)
                .iter()
                .map(cube_info)
                .collect();
            let mut sub_infos: Vec<PlanCubeInfo<'_>> = Vec::new();
            for i in 0..(mr.part_cache_n.max(0) as usize) {
                let ce = &*mr.part_cache.add(i);
                if !ce.has_budget_rej || !ce.rej_all_blocks || ce.stored == stored.cast_mut().cast()
                {
                    continue;
                }
                let sub = if !ce.pb.pp.is_null() {
                    ce.pb
                        .pp
                        .add(40)
                        .cast::<CSiftPreaggCubeDesc>()
                        .add(ce.pb.cube as usize)
                } else if !ce.stored.is_null() && ce.rej_cube >= 0 {
                    let cst = &*ce.stored.cast::<CMapPreaggStored>();
                    if ce.rej_cube < cst.plan_layout.ncubes {
                        cst.plan_layout.cube.as_ptr().add(ce.rej_cube as usize)
                    } else {
                        ptr::null()
                    }
                } else {
                    ptr::null()
                };
                if !sub.is_null() {
                    sub_infos.push(cube_info(&*sub));
                }
            }
            let npred = (*mr.u).ps.npred.max(0) as usize;
            if npred <= STACK_PCOLS_CAP {
                let mut pcols = [0i32; STACK_PCOLS_CAP];
                for (k, slot) in pcols.iter_mut().enumerate().take(npred) {
                    *slot = (*(*mr.u).ps.pred.add(k)).col;
                }
                res = budget_dominated_eval(&sup_infos, &sub_infos, &pcols[..npred]);
            } else {
                let pcols: Vec<i32> = (0..npred).map(|k| (*(*mr.u).ps.pred.add(k)).col).collect();
                res = budget_dominated_eval(&sup_infos, &sub_infos, &pcols);
            }
        }
        Ok(())
    })();
    res
}
pub(crate) unsafe fn map_preopen_budget_rejects_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    stored: *mut c_void,
    ce: *mut CMapStoredPartCache,
    rec: *const SiftDerivedRecord,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rejected = false;
        let _ = {
            let _f = || {
                if m.is_null() || o.is_null() || stored.is_null() || ce.is_null() || rec.is_null() {
                    return Ok(());
                }
                {
                    let mr = &mut *m;
                    let or = &*o;
                    let cer = &mut *ce;
                    if or.vis == SIFT_GVIS_PER_ROW as u32 {
                        return Ok(());
                    }
                    let (mut need_live, mut slot, mut cubes_ptr) = (false, 0u32, ptr::null());
                    let mut ncubes: c_int = 0;
                    if !preopen_prep_rs(PreopenPrepRsArgs {
                        m,
                        o,
                        stored_arg: stored,
                        ce,
                        rec,
                        need_live_out: &mut need_live,
                        slot_out: &mut slot,
                        cubes_out: &mut cubes_ptr,
                        ncubes_out: &mut ncubes,
                        err,
                    }) || err_failed(err)
                        || cubes_ptr.is_null()
                        || ncubes <= 0
                    {
                        return Ok(());
                    }
                    let naggs = (*mr.spec).naggs.max(0) as usize;
                    let has_dist =
                        (0..naggs).any(|j| (*(*mr.spec).agg.add(j)).kind == SAGG_COUNT_DISTINCT);
                    let base_rows = or.nrows();
                    let vpb = if !mr.pb.eb.vq.is_null() {
                        ptr::addr_of!(mr.pb)
                    } else {
                        ptr::null()
                    };
                    let (time_frac, time_covers_gran) = map_time_frac_impl(m, vpb, or, true, err);
                    return_on_error!(err, Ok(()));
                    let match_frac = map_match_frac_impl(m, vpb, or, err);
                    return_on_error!(err, Ok(()));
                    let row_elems = crate::map::contract::map_row_elems_for_cache_rs(m, ce, -1, err);
                    return_on_error!(err, Ok(()));
                    let budget = elem_raw_budget(base_rows, match_frac, row_elems);
                    if budget <= 0.0 {
                        return Ok(());
                    }
                    let live_probe = if need_live {
                        elem_live_probe_work(base_rows, !or.dead.is_null() || or.pend_hit)
                    } else {
                        0.0
                    };
                    let want_kind = if sift_agg_preagg_fn_map((*(*mr.spec).ext).elem.r#fn) {
                        SIFT_PCUBE_ELEMENTS
                    } else {
                        SIFT_PCUBE_KIND
                    };
                    let npred = (*mr.u).ps.npred.max(0) as usize;
                    let mut pcols_stack = [0i32; STACK_PCOLS_CAP];
                    let pcols_n = npred.min(STACK_PCOLS_CAP);
                    for (k, slot_c) in pcols_stack.iter_mut().enumerate().take(pcols_n) {
                        *slot_c = (*(*mr.u).ps.pred.add(k)).col;
                    }
                    let mut exact_n = 0u32;
                    let exact_p = sift_agg_map_mem_exact_keys(m, &mut exact_n);
                    let exact_opt = if !exact_p.is_null() && exact_n > 0 {
                        Some(opt_slice(exact_p, exact_n as usize))
                    } else {
                        None
                    };
                    let mut key_eq_leaf = -1i32;
                    if want_kind == SIFT_PCUBE_ELEMENTS
                        && !mr.eev.is_null()
                        && (*(*mr.spec).ext).elem.ncols > 0
                    {
                        let eq_str = super::map_where_eq_str(mr.eev, err);
                        return_on_error!(err, Ok(()));
                        if eq_str.is_some() {
                            key_eq_leaf = (*(*mr.spec).ext).elem.col_leaf[0];
                        }
                    }
                    let cubes = opt_slice(cubes_ptr, ncubes as usize);
                    let (mut any_viable, mut clean_all_over) = (false, true);
                    let (mut best_all_blocks, mut best_cube) = (true, -1i32);
                    let (mut best_bmask, mut best_time_frac) = (0u16, 0.0f64);
                    let mut best_work = 0.0f64;
                    for (k, cd) in cubes.iter().enumerate() {
                        if (cd.flags & SIFT_PCUBE_KIND) != want_kind {
                            continue;
                        }
                        let mut gc = CPreaggGranCount {
                            ncells: 0,
                            min_block_cells: 0,
                            prunable_dim_mask: 0,
                        };
                        if !sift_pg_map_cell_count_get(cer.counts, k as i32, slot, &mut gc)
                            || gc.ncells == 0
                        {
                            continue;
                        }
                        let info = cube_info(cd);
                        let (mut bmask, mut zall) = (0u16, 0u16);
                        if !or.rows_pass {
                            for &pcol in &pcols_stack[..pcols_n] {
                                let phys = if pcol >= 0 { or.offer_leaf(pcol) } else { -1 };
                                let d = if phys >= 0 { info.find_dim(phys) } else { -1 };
                                if (0..16).contains(&d) {
                                    bmask |= 1u16 << (d as u32);
                                }
                            }
                            for p in pcols_n..npred {
                                let pcol = (*(*mr.u).ps.pred.add(p)).col;
                                let phys = if pcol >= 0 { or.offer_leaf(pcol) } else { -1 };
                                let d = if phys >= 0 { info.find_dim(phys) } else { -1 };
                                if (0..16).contains(&d) {
                                    bmask |= 1u16 << (d as u32);
                                }
                            }
                        }
                        if key_eq_leaf >= 0 {
                            let kd = info.find_dim(or.offer_leaf(key_eq_leaf));
                            if (0..16).contains(&kd)
                                && cd.dim_kind[kd as usize] == SIFT_PDIM_DICT32
                            {
                                bmask |= 1u16 << (kd as u32);
                            }
                        }
                        let mut rd = -1i32;
                        if mr.range_dim >= 0 && mr.range_leaf >= 0 {
                            rd = info.find_dim(or.offer_leaf(mr.range_leaf));
                            if (0..16).contains(&rd) {
                                bmask |= 1u16 << (rd as u32);
                                if time_covers_gran {
                                    zall |= 1u16 << (rd as u32);
                                }
                            }
                        }
                        let (mut ld, mut in_zone_keys, mut hull_frac) = (-1i32, 0u32, 0.0f64);
                        let mut key_frac = 0.0f64;
                        if mr.dim_ctx.mem_leaf >= 0 {
                            let lphys = or.offer_leaf(mr.dim_ctx.mem_leaf);
                            ld = info.find_dim(lphys);
                            if (0..16).contains(&ld) && cd.dim_kind[ld as usize] == SIFT_PDIM_INT64
                            {
                                bmask |= 1u16 << (ld as u32);
                                let mut z = SiftZone::default();
                                if mr.dim_ctx.mem_has_bounds
                                    && crate::map_helpers::map_offer_int_zone_at(
                                        m,
                                        o,
                                        lphys,
                                        if (o).is_null() { 0 } else { (*(o)).g },
                                        &mut z,
                                    )
                                {
                                    return_on_error!(err, Ok(()));
                                    let mut in_ov = None;
                                    if exact_opt.is_none() && ld == 0 && mr.dim_ctx.mem_in_pred >= 0
                                    {
                                        let (mut ilo, mut ihi) = (0i64, 0i64);
                                        if crate::map::dim::sift_agg_map_in_zone_bounds(
                                            (*(*(m)).u)
                                                .ps
                                                .pred
                                                .add((mr.dim_ctx.mem_in_pred) as usize),
                                            &z,
                                            &mut ilo,
                                            &mut ihi,
                                        ) {
                                            in_ov = Some((ilo, ihi));
                                        }
                                        return_on_error!(err, Ok(()));
                                    }
                                    let mz = preopen_mem_zone_eval(PreopenMemZoneEvalArgs {
                                        zmin: z.min_bits as i64,
                                        zmax: z.max_bits as i64,
                                        znnull: z.nnull,
                                        mem_min: mr.dim_ctx.mem_min,
                                        mem_max: mr.dim_ctx.mem_max,
                                        mem_nkeys: mr.dim_ctx.mem_nkeys,
                                        exact_vals: exact_opt,
                                        in_ov,
                                    });
                                    if mz.empty_slice {
                                        return Ok(());
                                    }
                                    if mz.all_match {
                                        zall |= 1u16 << (ld as u32);
                                    } else {
                                        in_zone_keys = mz.in_zone_keys;
                                        hull_frac = mz.hull_frac;
                                        key_frac = mz.key_frac;
                                    }
                                }
                            }
                        }
                        let eff_pre = (bmask & !zall) & gc.prunable_dim_mask;
                        let (mut d0_zone, mut d0_ov) = (None, false);
                        let mut dim_ov = [false; 16];
                        if (eff_pre & !1u16) != 0
                            && (gc.prunable_dim_mask & 1u16) != 0
                            && cd.dim_kind[0] == SIFT_PDIM_INT64
                            && ((eff_pre & 1u16) == 0 || (ld == 0 && hull_frac > 0.0))
                        {
                            let mut z0 = SiftZone::default();
                            let est_blocks = gc
                                .ncells
                                .checked_div(u32::from(gc.min_block_cells))
                                .unwrap_or(1)
                                .max(1);
                            if crate::map_helpers::map_offer_int_zone_at(
                                m,
                                o,
                                c_int::from(cd.dim_leaf[0]),
                                if (o).is_null() { 0 } else { (*(o)).g },
                                &mut z0,
                            ) {
                                return_on_error!(err, Ok(()));
                                let (z0_min, z0_max) = (z0.min_bits as i64, z0.max_bits as i64);
                                d0_zone = Some((z0_min, z0_max));
                                if (z0_max.wrapping_sub(z0_min) as u64)
                                    >= u64::from((est_blocks / 2).max(1))
                                {
                                    d0_ov = crate::map_helpers::map_offer_dim_overlap(
                                        m,
                                        o,
                                        c_int::from(cd.dim_leaf[0]),
                                    );
                                    return_on_error!(err, Ok(()));
                                    if !d0_ov {
                                        for (d, ov_s) in dim_ov
                                            .iter_mut()
                                            .enumerate()
                                            .take((cd.ndims as usize).min(16))
                                            .skip(1)
                                        {
                                            if d as i32 != rd && ((eff_pre >> d) & 1) != 0 {
                                                *ov_s = crate::map_helpers::map_offer_dim_overlap(
                                                    m,
                                                    o,
                                                    c_int::from(cd.dim_leaf[d]),
                                                );
                                                return_on_error!(err, Ok(()));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        let (est_cells, all_blocks, cube_tf) =
                            preopen_estimate_cube_pruned(PreopenEstimateCubePrunedArgs {
                                ncells: gc.ncells,
                                min_block_cells: u32::from(gc.min_block_cells),
                                bmask,
                                zall,
                                prunable_dim_mask: gc.prunable_dim_mask,
                                dim0_is_int64: cd.dim_kind[0] == SIFT_PDIM_INT64,
                                ndims: cd.ndims as usize,
                                rd,
                                ld,
                                in_zone_keys,
                                hull_frac,
                                key_frac,
                                time_frac,
                                match_frac,
                                vec_len: VEC_LEN as u32,
                                d0_zone,
                                d0_ov,
                                dim_ov: &dim_ov,
                            });
                        let mut proj_mask = bmask;
                        let nel = (*mr.u).nel.max(0) as usize;
                        let el = &(*(*mr.spec).ext).elem;
                        for c in 0..nel.min(el.col_leaf.len()) {
                            if ((mr.dims >> c) & 1) != 0 {
                                let leaf = el.col_leaf[c];
                                if leaf >= 0 {
                                    let d = info.find_dim(or.offer_leaf(leaf));
                                    if (0..16).contains(&d) {
                                        proj_mask |= 1u16 << (d as u32);
                                    }
                                }
                            }
                        }
                        for i in 0..(mr.dim_ctx.nreq.max(0) as usize).min(mr.dim_ctx.req.len()) {
                            let raw = mr.dim_ctx.req[i].raw_leaf;
                            if raw >= 0 {
                                let d = info.find_dim(or.offer_leaf(raw));
                                if (0..16).contains(&d) {
                                    proj_mask |= 1u16 << (d as u32);
                                }
                            }
                        }
                        if mr.month_leaf >= 0 {
                            let d = info.find_dim(or.offer_leaf(mr.month_leaf));
                            if (0..16).contains(&d) {
                                proj_mask |= 1u16 << (d as u32);
                            }
                        }
                        let filtered = (bmask & !zall) != 0;
                        let (work, exceeds_raw) = elem_work_est_masked(
                            ElemWorkEstArgs {
                                ndims: cd.ndims as usize,
                                dim_kind: &cd.dim_kind,
                                base_rows,
                                match_frac,
                                row_elems,
                                kept_cells: est_cells,
                                matched_cells: if filtered {
                                    Some(f64::from(gc.ncells) * match_frac)
                                } else {
                                    None
                                },
                                has_dist,
                            },
                            proj_mask,
                        );
                        let mut over = exceeds_raw;
                        if !over && need_live && gc.ncells >= 64 {
                            let live_work = f64::from(gc.ncells)
                                * elem_cube_per_cell_masked(
                                    cd.ndims as usize,
                                    &cd.dim_kind,
                                    proj_mask,
                                    has_dist,
                                )
                                + live_probe;
                            over = live_work >= budget;
                        }
                        if !over {
                            return Ok(());
                        }
                        clean_all_over &= exceeds_raw;
                        any_viable = true;
                        if best_cube < 0 || work > best_work {
                            best_cube = k as i32;
                            best_work = work;
                            best_bmask = bmask;
                            best_time_frac = cube_tf;
                        }
                        best_all_blocks &= all_blocks;
                    }
                    if !any_viable {
                        return Ok(());
                    }
                    if clean_all_over {
                        cer.has_budget_rej = true;
                        cer.rej_cube = best_cube;
                        cer.rej_part_nbytes = (*rec).part.nbytes;
                        cer.rej_work = best_work;
                        cer.rej_time_frac = best_time_frac;
                        cer.rej_bound_mask = best_bmask;
                        cer.rej_all_blocks = best_all_blocks;
                        cer.rej_has_dist = has_dist;
                    }
                    rejected = true;
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, rejected)
    }
}
pub(crate) unsafe fn map_budget_rec_rejects_rs(
    m: *const CMapPreagg,
    ce: *const CMapStoredPartCache,
    o: *const CSiftF2GranOffer,
    rec: *const SiftDerivedRecord,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut rej = false;
        let _ = {
            let _f = || {
                if m.is_null() || ce.is_null() || o.is_null() || rec.is_null() {
                    return Ok(());
                }
                {
                    let (mr, or, rr) = (&*m, &*o, &*rec);
                    let (
                        has_rej,
                        rej_part_nbytes,
                        rej_work,
                        rej_all_blocks,
                        rej_time_frac,
                        rej_cube,
                        derived_gen,
                    ) = {
                        let cer = &*ce;
                        (
                            cer.has_budget_rej,
                            cer.rej_part_nbytes,
                            cer.rej_work,
                            cer.rej_all_blocks,
                            cer.rej_time_frac,
                            cer.rej_cube,
                            cer.derived_gen,
                        )
                    };
                    if !has_rej
                        || rej_part_nbytes == 0
                        || rr.part.nbytes == 0
                        || !mr.dim_ctx.has_mem_filter
                        || sift_pg_map_force_agg()
                        || rr.link.derived_gen == derived_gen
                    {
                        return Ok(());
                    }
                    let cur_tf = if rej_all_blocks {
                        1.0
                    } else {
                        map_time_frac_impl(m.cast_mut(), ptr::null(), or, true, err).0
                    };
                    return_on_error!(err, Ok(()));
                    let base_rows = or.nrows();
                    let mf = map_match_frac_impl(m.cast_mut(), ptr::addr_of!((*ce).pb), or, err);
                    return_on_error!(err, Ok(()));
                    let row_elems = crate::map::contract::map_row_elems_for_cache_rs(
                        m,
                        ce.cast_mut(),
                        rej_cube,
                        err,
                    );
                    return_on_error!(err, Ok(()));
                    let budget = elem_raw_budget(base_rows, mf, row_elems);
                    rej = map_budget_rec_rejects(MapBudgetRecRejectsArgs {
                        has_rej,
                        rej_part_nbytes,
                        rej_work,
                        rej_all_blocks,
                        rej_time_frac,
                        cur_time_frac: cur_tf,
                        rec_nbytes: rr.part.nbytes,
                        budget,
                    });
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, rej)
    }
}
pub(crate) struct MapBudgetDirRejectsRsArgs<'a0, 'a1> {
    pub(crate) ce: *const CMapStoredPartCache,
    pub(crate) rel: *mut HostRel,
    pub(crate) pp: *const c_void,
    pub(crate) cube: c_int,
    pub(crate) slot: u32,
    pub(crate) rspec: &'a0 CSiftPreaggReadSpec,
    pub(crate) out: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn map_budget_dir_rejects_rs(
    MapBudgetDirRejectsRsArgs {
        ce,
        rel,
        pp,
        cube,
        slot,
        rspec,
        out,
        err,
    }: MapBudgetDirRejectsRsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let mut rej = false;
        let _ = {
            let _f = || {
                if ce.is_null() {
                    return Ok(());
                }
                {
                    let (cer, rs) = (&*ce, &*rspec);
                    if !cer.has_budget_rej
                        || rs.max_stored_work <= 0.0
                        || cer.rej_wlen == 0
                        || !cer.rej_all_blocks
                        || (rs.bound_mask & !cer.rej_bound_mask) != 0
                    {
                        return Ok(());
                    }
                    let wlen = sift_pg_map_gran_wire_len(rel, pp, cube, slot, err);
                    return_on_error!(err, Ok(()));
                    rej = map_budget_dir_rejects(MapBudgetDirRejectsArgs {
                        has_rej: cer.has_budget_rej,
                        rej_wlen: cer.rej_wlen,
                        rej_work: cer.rej_work,
                        rej_all_blocks: cer.rej_all_blocks,
                        rej_bound_mask: cer.rej_bound_mask,
                        rspec_bound_mask: rs.bound_mask,
                        rspec_max_stored_work: rs.max_stored_work,
                        wlen,
                    });
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, rej)
    }
}
