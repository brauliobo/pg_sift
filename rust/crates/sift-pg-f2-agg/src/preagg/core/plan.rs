use super::abi::{
    ACCESS_SHARE_LOCK, AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_DETACHED, AGG_REFUSE_PREDICATE,
    CSiftDerivedPreaggCost, CSiftRefusalCandidate, NO_LOCK,
};
use super::cost::{
    catalog_def_inner, derived_map_preagg_cost_inner, derived_preagg_cost_inner,
    derived_preagg_list_cost_inner,
};
use super::host::{
    pg_env, pg_ix_info, pg_list_append_ptr, pg_list_len, pg_list_nth, plan_rel_info,
    pp_get_rel_name, pp_index_close, pp_index_open, pp_table_close, pp_table_open, pred_implied,
    refuse_preagg_cand_rs, rel_info, rel_schema, run_pg_res, sift_agg_preagg_star_ok,
    sift_agg_two_filter_dims_ok, sift_f2agg_mcxt_create, sift_host_current_mcxt,
    sift_preagg_plan_is_month_only, spec_range_days_rs, veto_append,
};
use super::plan_lookup::{
    CSiftAggAggPrice, CSiftAggScopeRoute, load_cand_lookup, lookup_dims_cover, lookup_rels_match,
    plan_cand_get, save_cand, spec_uses_no_lookup_elem_keys,
};
use crate::common::{call_eb, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_f2_agg::preagg::source_rank::{
    preagg_base_scan_rows, preagg_cand_beats_best, preagg_cand_matches_query,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_base::pg::error::pg_try;
pub unsafe extern "C" fn sift_agg_preagg_base_scan_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    baserel: u32,
    spec: *const CSiftAggSpec,
    scan: *const CSiftAggAggPrice,
) -> f64 {
    unsafe {
        run_pg_res(0.0, || {
            let (sr, mut prune) = (&*spec, 1.0f64);
            if sr.is_table {
                let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::AggTablePrune::new(
                    baserel,
                    root.cast(),
                    rel.cast(),
                );
                pg_try(|eb| a.call(eb))?;
                prune = a.cost0;
            }
            let ri = plan_rel_info(root.cast(), rel.cast())?;
            let rows_in_units = scan.as_ref().map_or(0.0, |s| s.rows_in_units);
            Ok(preagg_base_scan_rows(
                sr.is_table,
                ri.rows,
                ri.tuples,
                prune,
                f64::from(pg_env().gran_rows),
                !scan.is_null(),
                rows_in_units,
            ))
        })
    }
}
unsafe fn refuse_oid_by_name(
    cand: &CSiftRefusalCandidate,
    oid: u32,
    why: u32,
    of_shape: bool,
) -> Result<(), SiftError> {
    unsafe {
        let nm = call_eb(|eb| pp_get_rel_name(oid, eb))?.cast::<c_char>();
        refuse_preagg_cand_rs(cand, why, nm, of_shape)
    }
}
unsafe fn check_month_only_refuse(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    spec: &CSiftAggSpec,
    range_days: &mut Option<(bool, [f64; 3])>,
) -> Result<bool, SiftError> {
    unsafe {
        let (ok_d, days) = match *range_days {
            Some(v) => v,
            None => {
                let base_idx = if spec.is_table { ptr::null_mut() } else { base };
                let v = spec_range_days_rs(
                    root.cast(),
                    rel.cast(),
                    heap.cast(),
                    base_idx.cast(),
                    ptr::from_ref(spec).cast(),
                )?;
                *range_days = Some(v);
                v
            }
        };
        Ok(ok_d && days[1] > 0.0 && days[0] <= 0.0)
    }
}
unsafe fn refuse_month_only_cand(
    sr: &mut CSiftAggSpec,
    elem_unnest: bool,
    ix_oid: u32,
    cand: &CSiftRefusalCandidate,
    relname: usize,
) -> Result<(), SiftError> {
    unsafe {
        if elem_unnest {
            sr.derived_list_veto = call_eb(|eb| {
                veto_append(sr.derived_list_veto, ix_oid, c"derived_shape".as_ptr(), eb)
            })?;
        }
        refuse_preagg_cand_rs(
            cand,
            AGG_REFUSE_DERIVED_SHAPE,
            relname as *const c_char,
            true,
        )
    }
}
unsafe fn price_plan_cand(
    cand: &CSiftRefusalCandidate,
    cand_cost: f64,
    normal: f64,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        sift_pg_f2_storage::storage::leaf::preaggregate::agg_arm_candidate_priced(
            ptr::null_mut(),
            ptr::from_ref(cand).cast_mut().cast(),
            cand_cost,
            normal,
            eb,
        )
    })
}
pub unsafe extern "C" fn sift_agg_preagg_choose(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    baserel: u32,
    spec: *mut CSiftAggSpec,
    groups: f64,
    rows: f64,
    normal: f64,
    emit: f64,
) -> f64 {
    unsafe {
        run_pg_res(rows, || {
            let env = pg_env();
            let am = env.preagg_am;
            let sr = &mut *spec;
            sr.derived_list_veto = ptr::null_mut();
            if !env.enable_scan || am == 0 {
                return Ok(rows);
            }
            let rinfo = plan_rel_info(root.cast(), rel.cast())?;
            let mut indexes: *mut c_void = ptr::null_mut();
            let mut ix_vec: Vec<(*mut c_void, u32, bool, bool)> = Vec::new();
            for i in 0..pg_list_len(rinfo.indexlist.cast()) {
                let ix = pg_list_nth(rinfo.indexlist.cast(), i);
                let (ix_oid, ix_am, hyp, has_pred, pred_ok) = pg_ix_info(ix);
                if ix_am == am && !hyp {
                    indexes = pg_list_append_ptr(indexes.cast(), ix).cast();
                    ix_vec.push((ix, ix_oid, has_pred, pred_ok));
                }
            }
            if ix_vec.is_empty() {
                return Ok(rows);
            }
            let elem_unnest = sr
                .ext
                .as_ref()
                .is_some_and(|e| e.unnest && e.elem.group_leaf >= 0);
            let star_ok = !elem_unnest && sift_agg_preagg_star_ok(spec.cast());
            let early_exit = sr.nparts != 0
                || (!elem_unnest
                    && (rinfo.limit_of != 0
                        || sr.tid_range
                        || (!star_ok && (!sr.ext.is_null() || !rinfo.all_baserels_eq))
                        || rinfo.has_pseudoconst_quals));
            if early_exit {
                if elem_unnest {
                    for &(_, ix_oid, _, _) in &ix_vec {
                        let idx = call_eb(|eb| pp_index_open(ix_oid, ACCESS_SHARE_LOCK, eb))?;
                        let info_res = rel_info(idx.cast(), false);
                        let _ = call_eb(|eb| pp_index_close(idx.cast(), ACCESS_SHARE_LOCK, eb));
                        if info_res?.has_list_lookup {
                            sr.derived_list_veto = call_eb(|eb| {
                                veto_append(
                                    sr.derived_list_veto,
                                    ix_oid,
                                    c"derived_shape".as_ptr(),
                                    eb,
                                )
                            })?;
                        }
                    }
                }
                if env.arms_noted {
                    for &(_, ix_oid, _, _) in &ix_vec {
                        let cand = CSiftRefusalCandidate {
                            indexoid: ix_oid,
                            amoid: am,
                            cube_ordinal: -1,
                            _pad0: 0,
                            coverage: -1.0,
                            linked_ratio: -1.0,
                        };
                        refuse_oid_by_name(&cand, ix_oid, AGG_REFUSE_DERIVED_SHAPE, true)?;
                    }
                }
                return Ok(rows);
            }
            let clauses = sr.fact_quals;
            let heap = call_eb(|eb| pp_table_open(rinfo.heap_oid, NO_LOCK, eb))?;
            let base = if sr.is_table {
                heap
            } else {
                match call_eb(|eb| pp_index_open(baserel, NO_LOCK, eb)) {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = call_eb(|eb| pp_table_close(heap.cast(), NO_LOCK, eb));
                        return Err(e);
                    }
                }
            };
            let mut scratch: *mut sift_abi::HostMemCtx = ptr::null_mut();
            let body = (|| -> Result<f64, SiftError> {
                let mut best = CSiftDerivedPreaggCost {
                    rows,
                    rank: 0.0,
                    cube: -1,
                    cube_ordinal: -1,
                    coverage: -1.0,
                    linked_ratio: -1.0,
                    cost_veto: false,
                    shape_veto: false,
                    _pad0: [0; 6],
                };
                let mut best_lookup_cost = f64::MAX;
                let old_cx = sift_host_current_mcxt();
                let single_key_gl = if !elem_unnest {
                    let sc = rel_schema(heap.cast(), base.cast())?.0;
                    if !sc.is_null() {
                        call_eb(|eb| {
                            crate::map::contract::plan::detect_single_key_map_spec(
                                spec,
                                sc.cast(),
                                eb,
                            )
                        })?
                        .map_or(-1, |sk| sk.group_leaf)
                    } else {
                        -1
                    }
                } else {
                    -1
                };
                let query_gl = if elem_unnest {
                    (*sr.ext).elem.group_leaf
                } else {
                    single_key_gl
                };
                let mut range_days: Option<(bool, [f64; 3])> = None;
                for &(_, ix_oid, has_pred, pred_ok) in &ix_vec {
                    let (mut pc, slot_opt, key, use_memo, plan_epoch) = plan_cand_get(
                        root.cast(),
                        heap.cast(),
                        base.cast(),
                        ix_oid,
                        has_pred,
                        elem_unnest || single_key_gl >= 0,
                    )?;
                    if !pc.base_resolved {
                        continue;
                    }
                    let mut cand = CSiftRefusalCandidate {
                        indexoid: ix_oid,
                        amoid: am,
                        cube_ordinal: -1,
                        _pad0: 0,
                        coverage: -1.0,
                        linked_ratio: -1.0,
                    };
                    if pc.resolved_base_oid == 0 {
                        if env.arms_noted {
                            refuse_oid_by_name(&cand, ix_oid, AGG_REFUSE_DETACHED, false)?;
                        }
                        continue;
                    }
                    if pc.resolved_base_oid != baserel {
                        continue;
                    }
                    if !preagg_cand_matches_query(
                        pc.is_list_lookup,
                        pc.has_unnest,
                        pc.group_leaf,
                        elem_unnest,
                        query_gl,
                    ) {
                        if elem_unnest && pc.is_list_lookup {
                            sr.derived_list_veto = call_eb(|eb| {
                                veto_append(
                                    sr.derived_list_veto,
                                    ix_oid,
                                    c"derived_shape".as_ptr(),
                                    eb,
                                )
                            })?;
                        }
                        if env.arms_noted {
                            refuse_preagg_cand_rs(
                                &cand,
                                AGG_REFUSE_DERIVED_SHAPE,
                                pc.relname as *const c_char,
                                elem_unnest && pc.is_list_lookup,
                            )?;
                        }
                        continue;
                    }
                    if !elem_unnest && has_pred && !pred_ok {
                        if env.arms_noted {
                            refuse_preagg_cand_rs(
                                &cand,
                                AGG_REFUSE_PREDICATE,
                                pc.relname as *const c_char,
                                false,
                            )?;
                        }
                        continue;
                    }
                    if scratch.is_null() {
                        scratch = call_eb(|eb| {
                            sift_f2agg_mcxt_create(old_cx, c"sift preagg plan".as_ptr(), eb)
                        })?;
                    } else {
                        pg_try(|eb| sift_host_pg_mcxt_reset(scratch, eb))?;
                    }
                    let mut scratch_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch));
                    let mut probe = *sr;
                    if elem_unnest {
                        if has_pred
                            && !pred_ok
                            && !pred_implied((pc.indpred as *mut u8).cast(), clauses.cast(), false)?
                        {
                            drop(scratch_mcxt.take());
                            if env.arms_noted {
                                refuse_preagg_cand_rs(
                                    &cand,
                                    AGG_REFUSE_PREDICATE,
                                    pc.relname as *const c_char,
                                    false,
                                )?;
                            }
                            continue;
                        }
                        if pc.is_list_lookup {
                            let index = call_eb(|eb| pp_index_open(ix_oid, ACCESS_SHARE_LOCK, eb))?;
                            let list_res =
                                (|| -> Result<Option<CSiftDerivedPreaggCost>, SiftError> {
                                    load_cand_lookup(
                                        &mut pc,
                                        heap.cast(),
                                        base.cast(),
                                        index.cast(),
                                    )?;
                                    save_cand(use_memo, plan_epoch, slot_opt, key, &pc);
                                    if pc.lookup_ready && pc.group_leaf == query_gl {
                                        let rels_ok = (pc.has_overall_rollup
                                            && spec_uses_no_lookup_elem_keys(sr, &pc)?)
                                            || lookup_rels_match(
                                                root.cast(),
                                                pc.lookup_relid[0],
                                                pc.lookup_relid[1],
                                            )?;
                                        if rels_ok {
                                            let sc = rel_schema(heap.cast(), base.cast())?.0;
                                            if lookup_dims_cover(sr, &pc, sc)? {
                                                let sel =
                                                    (rinfo.rows / rinfo.tuples.max(1.0)).min(1.0);
                                                let cost = derived_preagg_list_cost_inner(
                                                    root.cast(),
                                                    rel.cast(),
                                                    heap.cast(),
                                                    index.cast(),
                                                    base.cast(),
                                                    sr,
                                                    groups,
                                                    rows,
                                                    sel,
                                                )?;
                                                if cost.cube >= 0 {
                                                    return Ok(Some(cost));
                                                }
                                            }
                                        }
                                    }
                                    Ok(None)
                                })();
                            let _ =
                                call_eb(|eb| pp_index_close(index.cast(), ACCESS_SHARE_LOCK, eb));
                            drop(scratch_mcxt.take());
                            if let Some(cost) = list_res? {
                                let cscale = if rows > 0.0 { cost.rows / rows } else { 1.0 };
                                let cand_cost = (normal - emit).max(0.0) * cscale + emit;
                                if cost.rank < best_lookup_cost {
                                    best_lookup_cost = cost.rank;
                                    sr.derived_list_preagg = ix_oid;
                                    sr.derived_list_uncovered_share = if cost.coverage >= 0.0 {
                                        (1.0 - cost.coverage).max(0.0)
                                    } else {
                                        1.0
                                    };
                                    sr.derived_dead_left_dim1 = 0;
                                    let mut ext = core::mem::MaybeUninit::<
                                        sift_pg_agg_plan::plan::abi::unnest::CSiftTwoExtPlan,
                                    >::zeroed();
                                    let (mut ld, mut dl, mut mr) = (0u32, -1, -1);
                                    if sift_agg_two_filter_dims_ok(
                                        spec.cast(),
                                        -1,
                                        ext.as_mut_ptr().cast(),
                                        &mut ld,
                                        &mut dl,
                                        &mut mr,
                                    ) && dl >= 0
                                    {
                                        sr.derived_dead_left_dim1 = (dl + 1) as i8;
                                    }
                                }
                                plan_op_note_oid(root, ix_oid)?;
                                cand.cube_ordinal = cost.cube_ordinal;
                                cand.coverage = cost.coverage;
                                cand.linked_ratio = cost.linked_ratio;
                                price_plan_cand(&cand, cand_cost, normal)?;
                            } else {
                                sr.derived_list_veto = call_eb(|eb| {
                                    veto_append(
                                        sr.derived_list_veto,
                                        ix_oid,
                                        c"derived_shape".as_ptr(),
                                        eb,
                                    )
                                })?;
                                refuse_preagg_cand_rs(
                                    &cand,
                                    AGG_REFUSE_DERIVED_SHAPE,
                                    pc.relname as *const c_char,
                                    true,
                                )?;
                            }
                            continue;
                        }
                    }
                    if !env.agg_force && pc.month_only_checked && pc.is_month_only {
                        let refuse_mo = check_month_only_refuse(
                            root,
                            rel,
                            heap.cast(),
                            base.cast(),
                            sr,
                            &mut range_days,
                        );
                        drop(scratch_mcxt.take());
                        if refuse_mo? {
                            refuse_month_only_cand(sr, elem_unnest, ix_oid, &cand, pc.relname)?;
                            continue;
                        }
                        scratch_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch));
                    }
                    let index = call_eb(|eb| pp_index_open(ix_oid, ACCESS_SHARE_LOCK, eb))?;
                    let eval_res = (|| -> Result<Option<CSiftDerivedPreaggCost>, SiftError> {
                        if !env.agg_force && !pc.month_only_checked {
                            let def = catalog_def_inner(heap.cast(), index.cast(), base.cast())?;
                            let is_mo =
                                !def.is_null() && sift_preagg_plan_is_month_only(def.cast());
                            pc.month_only_checked = true;
                            pc.is_month_only = is_mo;
                            save_cand(use_memo, plan_epoch, slot_opt, key, &pc);
                            if is_mo
                                && check_month_only_refuse(
                                    root,
                                    rel,
                                    heap.cast(),
                                    base.cast(),
                                    sr,
                                    &mut range_days,
                                )?
                            {
                                return Ok(None);
                            }
                        }
                        probe.derived_preagg = ix_oid;
                        probe.derived_quals_implied = has_pred
                            && pred_implied(clauses, (pc.indpred as *mut u8).cast(), false)?;
                        let base_sel = (rinfo.rows / rinfo.tuples.max(1.0)).min(1.0);
                        let route_sel = sr
                            .route
                            .cast::<CSiftAggScopeRoute>()
                            .as_ref()
                            .map(|r| r.share)
                            .filter(|&sh| sh > 0.0 && sh < 1.0)
                            .or_else(|| {
                                (sr.key_share > 0.0 && sr.key_share < 1.0).then_some(sr.key_share)
                            })
                            .unwrap_or(1.0);
                        let use_map_cost = elem_unnest || (pc.has_unnest && single_key_gl >= 0);
                        let cost = if use_map_cost {
                            derived_map_preagg_cost_inner(
                                heap.cast(),
                                index.cast(),
                                base.cast(),
                                &probe,
                                groups,
                                rows,
                                base_sel,
                            )?
                        } else {
                            derived_preagg_cost_inner(
                                heap.cast(),
                                index.cast(),
                                base.cast(),
                                &probe,
                                groups,
                                rows,
                                (base_sel * route_sel).min(1.0),
                            )?
                        };
                        Ok(Some(cost))
                    })();
                    drop(scratch_mcxt.take());
                    let _ = call_eb(|eb| pp_index_close(index.cast(), ACCESS_SHARE_LOCK, eb));
                    let Some(mut cost) = eval_res? else {
                        refuse_month_only_cand(sr, elem_unnest, ix_oid, &cand, pc.relname)?;
                        continue;
                    };
                    if elem_unnest && !env.agg_force {
                        let veto_msg = if cost.cost_veto {
                            Some(c"cube_cost_exceeds_raw".as_ptr())
                        } else if cost.shape_veto {
                            Some(c"derived_shape".as_ptr())
                        } else {
                            None
                        };
                        if let Some(msg) = veto_msg {
                            sr.derived_list_veto =
                                call_eb(|eb| veto_append(sr.derived_list_veto, ix_oid, msg, eb))?;
                        }
                    }
                    if env.agg_force && cost.cube >= 0 && cost.rows >= rows {
                        cost.rows = rows * 0.99;
                    }
                    if cost.rows < rows {
                        let cscale = if rows > 0.0 { cost.rows / rows } else { 1.0 };
                        let cand_cost = (normal - emit).max(0.0) * cscale + emit;
                        cand.cube_ordinal = cost.cube_ordinal;
                        cand.coverage = cost.coverage;
                        cand.linked_ratio = cost.linked_ratio;
                        price_plan_cand(&cand, cand_cost, normal)?;
                    }
                    if preagg_cand_beats_best(
                        rows,
                        cost.rows,
                        cost.coverage,
                        cost.rank,
                        ix_oid,
                        best.rows,
                        best.coverage,
                        best.rank,
                        sr.derived_preagg,
                    ) {
                        best = cost;
                        sr.derived_preagg = ix_oid;
                        sr.derived_preagg_cube1 = if cost.cube >= 0 { cost.cube + 1 } else { 0 };
                        sr.derived_quals_implied = probe.derived_quals_implied;
                    }
                }
                if elem_unnest && !env.agg_force {
                    let (mut cs, mut m_oid) = (0.0f64, 0u32);
                    call_eb(|eb| {
                        let _ = crate::leaf::ops::granule_filter::sift_rs_map_month_day_pair(
                            root.cast(),
                            rel.cast(),
                            heap.cast(),
                            base.cast(),
                            spec.cast(),
                            indexes.cast(),
                            rows,
                            ptr::addr_of_mut!(sr.derived_list_veto).cast(),
                            &mut cs,
                            &mut m_oid,
                            eb,
                        );
                    })?;
                    if m_oid != 0 && sr.derived_preagg == 0 {
                        sr.derived_preagg = m_oid;
                    }
                }
                Ok(best.rows)
            })();
            if !scratch.is_null() {
                let _ = pg_try(|eb| sift_host_pg_mcxt_delete(scratch, eb));
            }
            if base != heap {
                let _ = call_eb(|eb| pp_index_close(base.cast(), NO_LOCK, eb));
            }
            let _ = call_eb(|eb| pp_table_close(heap.cast(), NO_LOCK, eb));
            let best_rows = body?;
            for &oid in &[sr.derived_preagg, sr.derived_list_preagg] {
                if oid != 0 {
                    plan_op_note_oid(root, oid)?;
                }
            }
            Ok(best_rows)
        })
    }
}
unsafe fn plan_op_note_oid(
    root: *mut sift_abi::HostPlannerInfo,
    oid_v: u32,
) -> Result<(), SiftError> {
    let mut a = sift_pg_f2_storage::storage::leaf::preaggregate::ListAppendUniqueOid::new(
        oid_v,
        root.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}
