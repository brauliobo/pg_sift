use super::abi::{
    ACCESS_SHARE_LOCK, AGG_REFUSE_DERIVED_SHAPE, AGG_REFUSE_DETACHED, AGG_REFUSE_PREDICATE,
    CSiftDerivedPreaggCost, CSiftRefusalCandidate, NO_LOCK,
};
use super::cost::{
    catalog_def_inner, derived_map_preagg_cost_inner, derived_preagg_cost_inner,
    derived_preagg_list_cost_inner,
};
use super::host::{
    has_err, pg_env, pg_ix_info, pg_list_append_ptr, pg_list_len, pg_list_nth, pg_mcxt_switch,
    pg_plan_rel_info, pg_pred_implied, pg_rel_info, refuse_preagg_cand, run_pg_ret,
    sift_agg_preagg_star_ok, sift_agg_two_filter_dims_ok, sift_f2agg_mcxt_create,
    sift_host_current_mcxt, sift_pg_pp_plan_op, sift_pg_pp_rel_op, sift_pg_pp_rel_schema,
    sift_preagg_plan_is_month_only, spec_range_days_inner, veto_append,
};
use super::plan_lookup::{
    CSiftAggAggPrice, CSiftAggScopeRoute, load_cand_lookup, lookup_dims_cover, lookup_rels_match,
    plan_cand_get, save_cand, spec_uses_no_lookup_elem_keys,
};
use crate::common::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_f2_agg::preagg::source_rank::{
    preagg_base_scan_rows, preagg_cand_beats_best, preagg_cand_matches_query,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
unsafe fn rel_schema_only(
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    err: *mut SiftErrBuf,
) -> *const sift_pg_agg_abi::f1_core_wide::SiftColSchema {
    let mut sc = ptr::null();
    unsafe {
        sift_pg_pp_rel_schema(
            heap.cast(),
            base.cast(),
            &mut sc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
    }
    sc
}
pub unsafe extern "C" fn sift_agg_preagg_base_scan_rows(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    baserel: u32,
    spec: *const CSiftAggSpec,
    scan: *const CSiftAggAggPrice,
) -> f64 {
    unsafe {
        run_pg_ret(ptr::null_mut(), 0.0, |err| {
            let (sr, mut prune) = (&*spec, 1.0f64);
            if sr.is_table {
                let mut br = baserel;
                sift_pg_pp_plan_op(
                    5,
                    root,
                    rel.cast(),
                    ptr::addr_of_mut!(br).cast(),
                    ptr::null_mut(),
                    ptr::addr_of_mut!(prune).cast(),
                    0.0,
                    0.0,
                    err,
                );
                return_on_error!(err, 0.0);
            }
            let ri = pg_plan_rel_info(root.cast(), rel.cast(), err);
            return_on_error!(err, 0.0);
            let rows_in_units = if !scan.is_null() {
                (*scan).rows_in_units
            } else {
                0.0
            };
            preagg_base_scan_rows(
                sr.is_table,
                ri.rows,
                ri.tuples,
                prune,
                f64::from(pg_env().gran_rows),
                !scan.is_null(),
                rows_in_units,
            )
        })
    }
}
unsafe fn refuse_plan_cand(
    cand: &CSiftRefusalCandidate,
    why: u32,
    name: *const c_char,
    of_shape: bool,
    err: &mut SiftErrBuf,
) {
    unsafe { refuse_preagg_cand(cand, why, name, of_shape, err) };
}
unsafe fn refuse_oid_by_name(
    cand: &CSiftRefusalCandidate,
    oid: u32,
    why: u32,
    of_shape: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let nm = sift_pg_pp_rel_op(6, oid, ptr::null_mut(), 0, ptr::null(), ptr::null(), err)
            .cast::<c_char>();
        if !has_err(err) {
            refuse_plan_cand(cand, why, nm, of_shape, &mut *err);
        }
    }
}
unsafe fn check_month_only_refuse(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    heap: *mut sift_abi::HostRel,
    base: *mut sift_abi::HostRel,
    spec: *mut CSiftAggSpec,
    range_days: &mut Option<(bool, [f64; 3])>,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let sr = &*spec;
        let (ok_d, days) = *range_days.get_or_insert_with(|| {
            let base_idx = if sr.is_table { ptr::null_mut() } else { base };
            spec_range_days_inner(
                root.cast(),
                rel.cast(),
                heap.cast(),
                base_idx.cast(),
                spec.cast(),
                &mut *err,
            )
        });
        !has_err(err) && ok_d && days[1] > 0.0 && days[0] <= 0.0
    }
}
unsafe fn refuse_month_only_cand(
    sr: &mut CSiftAggSpec,
    elem_unnest: bool,
    ix_oid: u32,
    cand: &CSiftRefusalCandidate,
    relname: usize,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if elem_unnest {
            sr.derived_list_veto = veto_append(
                sr.derived_list_veto,
                ix_oid,
                c"derived_shape".as_ptr(),
                err,
            );
        }
        refuse_plan_cand(
            cand,
            AGG_REFUSE_DERIVED_SHAPE,
            relname as *const c_char,
            true,
            &mut *err,
        );
    }
}
unsafe fn price_plan_cand(
    cand: &CSiftRefusalCandidate,
    cand_cost: f64,
    normal: f64,
    err: &mut SiftErrBuf,
) {
    unsafe {
        sift_pg_pp_plan_op(
            3,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::from_ref(cand).cast_mut().cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            cand_cost,
            normal,
            err,
        );
    }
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
        run_pg_ret(ptr::null_mut(), rows, |err| {
            let env = pg_env();
            let am = env.preagg_am;
            let sr = &mut *spec;
            sr.derived_list_veto = ptr::null_mut();
            if !env.enable_scan || am == 0 {
                return rows;
            }
            let rinfo = pg_plan_rel_info(root.cast(), rel.cast(), err);
            return_on_error!(err, rows);
            let mut indexes: *mut c_void = ptr::null_mut();
            let mut ix_vec: Vec<(*mut c_void, u32, bool, bool)> = Vec::new();
            let n_ix = pg_list_len(rinfo.indexlist.cast());
            for i in 0..n_ix {
                let ix = pg_list_nth(rinfo.indexlist.cast(), i);
                let (ix_oid, ix_am, hyp, has_pred, pred_ok) = pg_ix_info(ix);
                if ix_am == am && !hyp {
                    indexes = pg_list_append_ptr(indexes.cast(), ix, err).cast();
                    return_on_error!(err, rows);
                    ix_vec.push((ix, ix_oid, has_pred, pred_ok));
                }
            }
            if ix_vec.is_empty() {
                return rows;
            }
            let elem_unnest =
                !sr.ext.is_null() && (*sr.ext).unnest && (*sr.ext).elem.group_leaf >= 0;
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
                        let idx = sift_pg_pp_rel_op(
                            1,
                            ix_oid,
                            ptr::null_mut(),
                            ACCESS_SHARE_LOCK,
                            ptr::null(),
                            ptr::null(),
                            err,
                        );
                        return_on_error!(err, rows);
                        let has_ll = pg_rel_info(idx.cast(), false, err).has_list_lookup;
                        let mut ce = SiftErrBuf::default();
                        sift_pg_pp_rel_op(
                            3,
                            0,
                            idx.cast(),
                            100 + ACCESS_SHARE_LOCK,
                            ptr::null(),
                            ptr::null(),
                            &mut ce,
                        );
                        return_on_error!(err, rows);
                        if has_ll {
                            sr.derived_list_veto = veto_append(
                                sr.derived_list_veto,
                                ix_oid,
                                c"derived_shape".as_ptr(),
                                err,
                            );
                            return_on_error!(err, rows);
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
                        refuse_oid_by_name(&cand, ix_oid, AGG_REFUSE_DERIVED_SHAPE, true, err);
                    }
                }
                return rows;
            }
            let clauses = sr.fact_quals;
            let heap = sift_pg_pp_rel_op(
                0,
                rinfo.heap_oid,
                ptr::null_mut(),
                NO_LOCK,
                ptr::null(),
                ptr::null(),
                err,
            );
            return_on_error!(err, rows);
            let base = if sr.is_table {
                heap
            } else {
                sift_pg_pp_rel_op(
                    1,
                    baserel,
                    ptr::null_mut(),
                    NO_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                )
            };
            if has_err(err) {
                let mut ce = SiftErrBuf::default();
                sift_pg_pp_rel_op(
                    3,
                    0,
                    heap.cast(),
                    NO_LOCK,
                    ptr::null(),
                    ptr::null(),
                    &mut ce,
                );
                return rows;
            }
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
            let mut scratch: *mut sift_abi::HostMemCtx = ptr::null_mut();
            let single_key_gl = if !elem_unnest {
                let sc = rel_schema_only(heap.cast(), base.cast(), err);
                if !has_err(err) && !sc.is_null() {
                    crate::map::contract::plan::detect_single_key_map_spec(spec, sc.cast(), err)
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
                if has_err(err) {
                    break;
                }
                let (mut pc, slot_opt, key, use_memo, plan_epoch) = plan_cand_get(
                    root.cast(),
                    heap.cast(),
                    base.cast(),
                    ix_oid,
                    has_pred,
                    elem_unnest || single_key_gl >= 0,
                    err,
                );
                if has_err(err) || !pc.base_resolved {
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
                        refuse_oid_by_name(&cand, ix_oid, AGG_REFUSE_DETACHED, false, err);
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
                        sr.derived_list_veto = veto_append(
                            sr.derived_list_veto,
                            ix_oid,
                            c"derived_shape".as_ptr(),
                            err,
                        );
                    }
                    if env.arms_noted && !has_err(err) {
                        refuse_plan_cand(
                            &cand,
                            AGG_REFUSE_DERIVED_SHAPE,
                            pc.relname as *const c_char,
                            elem_unnest && pc.is_list_lookup,
                            err,
                        );
                    }
                    continue;
                }
                if !elem_unnest && has_pred && !pred_ok {
                    if env.arms_noted {
                        refuse_plan_cand(
                            &cand,
                            AGG_REFUSE_PREDICATE,
                            pc.relname as *const c_char,
                            false,
                            err,
                        );
                    }
                    continue;
                }
                if scratch.is_null() {
                    scratch = sift_f2agg_mcxt_create(old_cx, c"sift preagg plan".as_ptr(), err);
                } else {
                    sift_host_pg_mcxt_reset(scratch, err);
                }
                if has_err(err) {
                    break;
                }
                pg_mcxt_switch(scratch);
                let mut probe = *sr;
                if elem_unnest {
                    if has_pred
                        && !pred_ok
                        && !pg_pred_implied(
                            (pc.indpred as *mut u8).cast(),
                            clauses.cast(),
                            false,
                            err,
                        )
                    {
                        pg_mcxt_switch(old_cx);
                        if !has_err(err) && env.arms_noted {
                            refuse_plan_cand(
                                &cand,
                                AGG_REFUSE_PREDICATE,
                                pc.relname as *const c_char,
                                false,
                                err,
                            );
                        }
                        continue;
                    }
                    if has_err(err) {
                        pg_mcxt_switch(old_cx);
                        break;
                    }
                    if pc.is_list_lookup {
                        let index = sift_pg_pp_rel_op(
                            1,
                            ix_oid,
                            ptr::null_mut(),
                            ACCESS_SHARE_LOCK,
                            ptr::null(),
                            ptr::null(),
                            err,
                        );
                        if has_err(err) {
                            pg_mcxt_switch(old_cx);
                            break;
                        }
                        load_cand_lookup(&mut pc, heap.cast(), base.cast(), index.cast(), err);
                        save_cand(use_memo, plan_epoch, slot_opt, key, &pc);
                        let mut matched = false;
                        let mut cost = CSiftDerivedPreaggCost::default();
                        if !has_err(err) && pc.lookup_ready && pc.group_leaf == query_gl {
                            let rels_ok = (pc.has_overall_rollup
                                && spec_uses_no_lookup_elem_keys(sr, &pc, err))
                                || (!has_err(err)
                                    && lookup_rels_match(
                                        root.cast(),
                                        pc.lookup_relid[0],
                                        pc.lookup_relid[1],
                                        err,
                                    ));
                            let sc = if rels_ok && !has_err(err) {
                                rel_schema_only(heap.cast(), base.cast(), err)
                            } else {
                                ptr::null()
                            };
                            if rels_ok
                                && !has_err(err)
                                && lookup_dims_cover(sr, &pc, sc, err)
                                && !has_err(err)
                            {
                                let sel = (rinfo.rows / rinfo.tuples.max(1.0)).min(1.0);
                                cost = derived_preagg_list_cost_inner(
                                    root.cast(),
                                    rel.cast(),
                                    heap.cast(),
                                    index.cast(),
                                    base.cast(),
                                    spec,
                                    groups,
                                    rows,
                                    sel,
                                    err,
                                );
                                matched = !has_err(err) && cost.cube >= 0;
                            }
                        }
                        let mut ce = SiftErrBuf::default();
                        sift_pg_pp_rel_op(
                            3,
                            0,
                            index.cast(),
                            100 + ACCESS_SHARE_LOCK,
                            ptr::null(),
                            ptr::null(),
                            &mut ce,
                        );
                        if has_err(err) {
                            pg_mcxt_switch(old_cx);
                            break;
                        }
                        if matched {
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
                                let mut ext: sift_pg_agg_plan::plan::abi::unnest::CSiftTwoExtPlan =
                                    core::mem::zeroed();
                                let mut ld = 0u32;
                                let mut dl = -1;
                                let mut mr = -1;
                                if sift_agg_two_filter_dims_ok(
                                    spec.cast(),
                                    -1,
                                    (&raw mut ext).cast(),
                                    &mut ld,
                                    &mut dl,
                                    &mut mr,
                                ) && dl >= 0
                                {
                                    sr.derived_dead_left_dim1 = (dl + 1) as i8;
                                }
                            }
                            pg_mcxt_switch(old_cx);
                            plan_op_note_oid(root, ix_oid, err);
                            cand.cube_ordinal = cost.cube_ordinal;
                            cand.coverage = cost.coverage;
                            cand.linked_ratio = cost.linked_ratio;
                            price_plan_cand(&cand, cand_cost, normal, err);
                            continue;
                        }
                        pg_mcxt_switch(old_cx);
                        sr.derived_list_veto = veto_append(
                            sr.derived_list_veto,
                            ix_oid,
                            c"derived_shape".as_ptr(),
                            err,
                        );
                        refuse_plan_cand(
                            &cand,
                            AGG_REFUSE_DERIVED_SHAPE,
                            pc.relname as *const c_char,
                            true,
                            err,
                        );
                        continue;
                    }
                }
                if !env.agg_force && pc.month_only_checked && pc.is_month_only {
                    let refuse_mo = check_month_only_refuse(
                        root,
                        rel,
                        heap.cast(),
                        base.cast(),
                        spec,
                        &mut range_days,
                        err,
                    );
                    if has_err(err) {
                        pg_mcxt_switch(old_cx);
                        break;
                    }
                    if refuse_mo {
                        pg_mcxt_switch(old_cx);
                        refuse_month_only_cand(sr, elem_unnest, ix_oid, &cand, pc.relname, err);
                        continue;
                    }
                }
                let index = sift_pg_pp_rel_op(
                    1,
                    ix_oid,
                    ptr::null_mut(),
                    ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    err,
                );
                if has_err(err) {
                    pg_mcxt_switch(old_cx);
                    break;
                }
                if !env.agg_force && !pc.month_only_checked {
                    let def = catalog_def_inner(heap.cast(), index.cast(), base.cast(), err);
                    let is_mo = !has_err(err)
                        && !def.is_null()
                        && sift_preagg_plan_is_month_only(def.cast());
                    if !has_err(err) {
                        pc.month_only_checked = true;
                        pc.is_month_only = is_mo;
                        save_cand(use_memo, plan_epoch, slot_opt, key, &pc);
                    }
                    if is_mo
                        && check_month_only_refuse(
                            root,
                            rel,
                            heap.cast(),
                            base.cast(),
                            spec,
                            &mut range_days,
                            err,
                        )
                    {
                        pg_mcxt_switch(old_cx);
                        refuse_month_only_cand(sr, elem_unnest, ix_oid, &cand, pc.relname, err);
                        let mut ce = SiftErrBuf::default();
                        sift_pg_pp_rel_op(
                            3,
                            0,
                            index.cast(),
                            100 + ACCESS_SHARE_LOCK,
                            ptr::null(),
                            ptr::null(),
                            &mut ce,
                        );
                        continue;
                    }
                }
                probe.derived_preagg = ix_oid;
                probe.derived_quals_implied = has_pred
                    && pg_pred_implied(clauses, (pc.indpred as *mut u8).cast(), false, err);
                let base_sel = (rinfo.rows / rinfo.tuples.max(1.0)).min(1.0);
                let route_sel = if !sr.route.is_null() {
                    let sh = (*sr.route.cast::<CSiftAggScopeRoute>()).share;
                    if sh > 0.0 && sh < 1.0 {
                        sh
                    } else if sr.key_share > 0.0 && sr.key_share < 1.0 {
                        sr.key_share
                    } else {
                        1.0
                    }
                } else if sr.key_share > 0.0 && sr.key_share < 1.0 {
                    sr.key_share
                } else {
                    1.0
                };
                let use_map_cost = elem_unnest || (pc.has_unnest && single_key_gl >= 0);
                let mut cost = if has_err(err) {
                    CSiftDerivedPreaggCost::default()
                } else if use_map_cost {
                    derived_map_preagg_cost_inner(
                        heap.cast(),
                        index.cast(),
                        base.cast(),
                        &probe,
                        groups,
                        rows,
                        base_sel,
                        err,
                    )
                } else {
                    derived_preagg_cost_inner(
                        heap.cast(),
                        index.cast(),
                        base.cast(),
                        &probe,
                        groups,
                        rows,
                        (base_sel * route_sel).min(1.0),
                        err,
                    )
                };
                pg_mcxt_switch(old_cx);
                let mut ce = SiftErrBuf::default();
                sift_pg_pp_rel_op(
                    3,
                    0,
                    index.cast(),
                    100 + ACCESS_SHARE_LOCK,
                    ptr::null(),
                    ptr::null(),
                    &mut ce,
                );
                if has_err(err) {
                    break;
                }
                if elem_unnest && !env.agg_force {
                    if cost.cost_veto {
                        sr.derived_list_veto = veto_append(
                            sr.derived_list_veto,
                            ix_oid,
                            c"cube_cost_exceeds_raw".as_ptr(),
                            err,
                        );
                    } else if cost.shape_veto {
                        sr.derived_list_veto = veto_append(
                            sr.derived_list_veto,
                            ix_oid,
                            c"derived_shape".as_ptr(),
                            err,
                        );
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
                    price_plan_cand(&cand, cand_cost, normal, err);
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
            if !scratch.is_null() {
                let mut de = SiftErrBuf::default();
                sift_host_pg_mcxt_delete(scratch, &mut de);
            }
            if !has_err(err) && elem_unnest && !env.agg_force {
                let args = [heap, base, spec.cast(), indexes];
                let mut m_oid = 0u32;
                sift_pg_pp_plan_op(
                    7,
                    root,
                    rel.cast(),
                    args.as_ptr().cast_mut().cast(),
                    ptr::addr_of_mut!(sr.derived_list_veto).cast(),
                    ptr::addr_of_mut!(m_oid).cast(),
                    rows,
                    0.0,
                    err,
                );
                if !has_err(err) && m_oid != 0 && sr.derived_preagg == 0 {
                    sr.derived_preagg = m_oid;
                }
            }
            let mut ce = SiftErrBuf::default();
            if base != heap {
                sift_pg_pp_rel_op(
                    3,
                    0,
                    base.cast(),
                    100 + NO_LOCK,
                    ptr::null(),
                    ptr::null(),
                    &mut ce,
                );
            }
            sift_pg_pp_rel_op(
                3,
                0,
                heap.cast(),
                NO_LOCK,
                ptr::null(),
                ptr::null(),
                &mut ce,
            );
            if !has_err(err) {
                for &oid in &[sr.derived_preagg, sr.derived_list_preagg] {
                    if oid != 0 {
                        plan_op_note_oid(root, oid, err);
                    }
                }
            }
            best.rows
        })
    }
}
unsafe fn plan_op_note_oid(
    root: *mut sift_abi::HostPlannerInfo,
    mut oid_v: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        sift_pg_pp_plan_op(
            2,
            root,
            ptr::null_mut(),
            ptr::addr_of_mut!(oid_v).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0.0,
            0.0,
            err,
        );
    }
}
