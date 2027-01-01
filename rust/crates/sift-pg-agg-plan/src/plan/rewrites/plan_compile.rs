//! Rust implementation of core aggregate planning (`plan_core`), replacing
//! `src/host_pg/agg_plan_pl_plan.c`.

#![cfg(feature = "host-pg")]

use crate::ile::{safety, util};
use crate::plan::cte::{cols_api, leaf};
use crate::plan::host::rewrite::{catalog, set};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_C_DATUM, SAGG_C_NONE, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS,
    SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_STDDEV_POP, SAGG_STRING_AGG, SAGG_SUM, SAGG_VAR_SAMP,
};
use sift_abi::pg::{DATEOID, INT4OID, NUMERICOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs::{sorted_expr, unrelabeled};
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg as sys;
use sift_vec::cte_plan::plan::{AffineKeyPrepareArgs, affine_key_prepare};
use sift_vec::cte_plan::plan::{NativeAggPostCheckArgs, native_agg_post_check};
use sift_vec::cte_plan::plan::{XdimKeyIsMapKeyArgs, xdim_key_is_map_key};

use crate::hooks::{sift_agg_col_order_ok, sift_agg_gen_compile, sift_datebin_init, sift_dkey_datum_type};
use crate::plan::ir::shape_refuse::{SiftDateBin, SiftDateBinShape, SiftInterval16, sift_shape_datebin};
use sift_abi::ffi::CSiftInterval16;
use sift_pg_agg_abi::agg::{CSiftAggBin, CSiftAggCall, CSiftAggExt, SIFT_AGG_MAX_DCOLS, SIFT_AGG_MAX_KEYS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::core_tseries_win::CSiftDateBin;

use crate::plan::abi::rewrite::{
    AGG_REFUSE_AGGREGATE, CAggPlan, CSiftAggCompileSnap, CSiftAggFunc, CSiftAggRel, PVC_INCLUDE_AGGREGATES,
    PVC_RECURSE_PLACEHOLDERS, PlanInputs, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_ROW_EXPR as TAG_ROW_EXPR, SAGG_J_INNER_EQUI, SAGG_SRC_ELEM,
    SIFT_AGG_SCALE_DATUM, SVD_PG_EXPR, TAG_FUNC_EXPR, TAG_GROUPING_FUNC, agg_arg_cmp_type, agg_class, agg_col_class,
    agg_kind_distinct, agg_kind_valued, agg_refused_at, zero_col,
};
use crate::plan::bridge::ast_helpers::{base_type_oid, coll_det, mapped_distinct_cells_impl};
use crate::plan::bridge::pg::{
    copy_object, expr_type_mod_coll, list_first, list_len, list_make1, list_nth, pg_equal, tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{AGG_REFUSE_KEY, PG_CATALOG_NAMESPACE, SAGG_E_EACH, SAGG_E_EACH_TEXT, SVD_NUM_EXPR};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::pb::exports::card::sift_agg_score_col;
use crate::plan::pb::exports::{sift_agg_agg_kind_with_constant, sift_agg_kind_takes_col};
use crate::plan::rewrites::offset_sums::{
    affine_of_impl, count_counts_rows_impl, count_present_vars_impl, date_trunc_bin_impl, distinct_key_of_row_impl,
};
use crate::plan::tail::key_push::compile_filter_impl;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::plan::unnest_filter_as_case_impl;

fn piped(x: &CSiftAggExt) -> bool {
    x.ndims > 0 || x.series.lo > 0
}

pub fn plan_rel_impl(ap: &CAggPlan) -> Result<CSiftAggRel, SiftError> {
    ap.relation_input()
}

pub(crate) fn scan_tlist_has(
    tl: PgListRef<'_, sys::TargetEntry>,
    e_r: PgRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    let e: *mut PgNode = e_r.as_ptr().cast();
    if tl.is_empty() {
        return Ok(false);
    }
    let eh = util::node_hash_impl(Some(e_r))?;
    for te in tl.iter().flatten() {
        let cand = crate::pg::opt_abi(te.expr()).as_ptr();
        if cand == e
            || (util::node_hash_impl(te.expr())? == eh
                && pg_equal(crate::pg::planner_node(&cand), crate::pg::planner_node(&e))?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn add_scan_var(ap: &mut CAggPlan, e_r: PgRef<'_, sys::Node>) -> Result<(), SiftError> {
    if scan_tlist_has(ap.scan_targets(), e_r)? {
        return Ok(());
    }
    ap.append_target(e_r)
}

fn push_func(ap: &mut CAggPlan, func: CSiftAggFunc) -> Result<(), SiftError> {
    // SAFETY: as in `push_call`.
    sift_pg_base::pg::mcxt::with_current(|memory| unsafe { ap.spec.funcs.push(memory, func) })
}

fn push_call(ap: &mut CAggPlan, call: CSiftAggCall) -> Result<(), SiftError> {
    // SAFETY: the calls of a plan are made here alone, in the context of the planner, which outlives the plan.
    sift_pg_base::pg::mcxt::with_current(|memory| unsafe { ap.spec.calls.push(memory, call) })
}

fn compile_distinct_row(ap: &mut CAggPlan, row: PgRef<'_, sys::Node>, g: &mut CSiftAggCall) -> Result<bool, SiftError> {
    let args = crate::pg::node_ptr(nodes::arguments(crate::pg::planner_node(&row.as_ptr().cast()))[0]);
    if args.is_null() || list_len(crate::pg::planner_node(&args)) as usize > SIFT_AGG_MAX_DCOLS {
        return Ok(false);
    }
    let mut n = 0usize;
    for &e in leaf::p_list_slice(args) {
        let col = if n == 0 { &mut g.arg } else { &mut g.xcol[n - 1] };
        if !cols_api::plan_column_rs(ptr::from_mut(ap).cast(), e, true, col)?
            || !crate::plan::pb::rules::agg_kind_takes_rs(SAGG_COUNT_DISTINCT, col.typid)?
            || !{
                let arg1 = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e) })?.2;
                unsafe { pg_try_call(|| sift_agg_col_order_ok(col.typid, arg1, false)) }?
            }
        {
            return Ok(false);
        }
        n += 1;
    }
    g.nxcols = (n - 1) as i32;
    Ok(true)
}

fn var_is_map_key(
    element: PgRef<'_, sys::RelOptInfo>,
    dims: PgListRef<'_, sys::RelOptInfo>,
    x: &CSiftAggExt,
    var: PgRef<'_, sys::Var>,
) -> bool {
    if var.varlevelsup() != 0 || !var.varnullingrels().is_empty() {
        return false;
    }
    let varno = var.varno() as u32;
    let varattno = i32::from(var.varattno());
    if varno == element.relid() & 0xffff && varattno == 1 {
        return true;
    }
    for (xd, drel) in x.dim.iter().take(x.ndims.max(0) as usize).zip(dims) {
        let dm = xd.mode == SAGG_J_INNER_EQUI && drel.is_some_and(|r| r.relids().contains(varno));
        for k in 0..xd.nkeys as usize {
            if xdim_key_is_map_key(XdimKeyIsMapKeyArgs {
                dim_matches: dm,
                is_src_elem: xd.fsrc[k] == SAGG_SRC_ELEM,
                fslot: xd.fslot[k],
                kx: xd.kx[k],
                kres: xd.kres[k],
                null_safe_bit: (xd.null_safe >> k) & 1,
                ftype: xd.ftype[k],
                ktype: xd.ktype[k],
                kcol: i32::from(xd.kcol[k]),
                varattno,
                kvarno: xd.kvarno[k],
                varno,
            }) {
                return true;
            }
        }
    }
    false
}

fn distinct_counts_rows(
    ap: &CAggPlan,
    inputs: &PlanInputs<'_>,
    unfiltered_r: PgRef<'_, sys::Aggref>,
) -> Result<bool, SiftError> {
    let (Some(x), Some(rel_r)) = (ap.seed(), inputs.base) else {
        return Ok(false);
    };
    if inputs.series
        || ap.ext_on_keeps_fact
        || (x.ndims > 0 && !ap.ext_no_fanout)
        || !distinct_key_of_row_impl(unfiltered_r, rel_r)?
    {
        return Ok(false);
    }
    let arg = unfiltered_r.args().of::<sys::TargetEntry>().next().and_then(|t| t.expr()).and_then(unrelabeled);
    if !arg.and_then(|e| e.cast::<sys::Var>()).is_some_and(|v| v.varnullingrels().is_empty()) {
        return Ok(false);
    }
    let Some(element) = inputs.element else { return Ok(!x.unnest) };
    if !x.unnest || (x.elem.r#fn != SAGG_E_EACH && x.elem.r#fn != SAGG_E_EACH_TEXT) {
        return Ok(false);
    }
    let Some(root) = inputs.planner else { return Ok(false) };
    let Some(parse) = root.parse() else { return Ok(false) };
    let dims = ap.dimensions();
    for clause in root.processed_group_clause().of::<sys::SortGroupClause>() {
        let Some(e) = sorted_expr(clause, parse.target_list())? else { continue };
        if let Some(var) = unrelabeled(e).and_then(|n| n.cast::<sys::Var>())
            && var_is_map_key(element, dims, x, var)
            && parse.grouping_sets().iter().all(|s| {
                s.and_then(|v| v.cells::<i32>())
                    .is_some_and(|refs| refs.iter().any(|r| r as u32 == clause.tle_sort_group_ref()))
            })
            && clause.eqop() != 0
            && coll_det(expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.as_ptr().cast()) })?.2)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn agg_kind_of(ap: &CAggPlan, unfiltered_r: PgRef<'_, sys::Aggref>, g: &mut CSiftAggCall) -> Result<bool, SiftError> {
    let unfiltered = unfiltered_r.as_ptr().cast::<PgNode>();
    let inputs = ap.inputs();
    if unsafe {
        sift_agg_agg_kind_with_constant(PgRef::from_raw(unfiltered.cast()), PgRef::from_raw(ptr::from_mut(g).cast()))?
    } {
        return Ok(true);
    }
    if !crate::plan::pb::rules::agg_kind_rs(Some(unfiltered_r), &mut g.kind)? {
        return Ok(false);
    }
    if (g.kind == SAGG_COUNT || g.kind == SAGG_COUNT_DISTINCT)
        && (count_counts_rows_impl(inputs.planner, unfiltered_r)?
            || (g.kind == SAGG_COUNT_DISTINCT && distinct_counts_rows(ap, &inputs, unfiltered_r)?))
    {
        g.kind = SAGG_COUNT_STAR;
    } else if g.kind == SAGG_COUNT_DISTINCT
        && inputs.element.is_some()
        && !ap.ext_on_keeps_fact
        && inputs.base.is_some_and(|rr| distinct_key_of_row_impl(unfiltered_r, rr).unwrap_or(false))
        && !mapped_distinct_cells_impl(ap)?
    {
        let a0_e = read::tle_expr(crate::pg::planner_node(
            &list_first(crate::pg::planner_list(&(read::agg_args(crate::pg::planner_node(&unfiltered))).cast()))
                .as_ptr()
                .cast(),
        ))
        .cast::<c_void>();
        let bt =
            base_type_oid(expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a0_e.cast()) })?.0)?;
        if crate::plan::pb::rules::agg_kind_takes_rs(SAGG_COUNT_ROWS, bt)? {
            g.kind = SAGG_COUNT_ROWS;
        }
    }
    Ok(true)
}

fn distinct_case_as_filter<'pg>(a_r: PgRef<'pg, sys::Node>) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let Some(agg) = a_r.cast::<sys::Aggref>() else { return Ok(crate::pg::opt_abi(Some(a_r))) };
    if agg.aggfilter().is_some() || agg.aggdistinct().is_empty() || agg.args().len() != 1 || !agg.aggorder().is_empty()
    {
        return Ok(crate::pg::opt_abi(Some(a_r)));
    }
    let expr = agg.args().of::<sys::TargetEntry>().next().and_then(|te| te.expr());
    let Some(case) = expr.and_then(|n| n.cast::<sys::CaseExpr>()) else { return Ok(crate::pg::opt_abi(Some(a_r))) };
    if case.arg().is_some()
        || case.args().len() != 1
        || case.defresult().is_some_and(|d| !d.cast::<sys::Const>().is_some_and(|c| c.constisnull()))
    {
        return Ok(crate::pg::opt_abi(Some(a_r)));
    }
    let Some(arm) = case.args().of::<sys::CaseWhen>().next() else { return Ok(crate::pg::opt_abi(Some(a_r))) };
    let test = arm.expr().and_then(unrelabeled).and_then(|e| e.cast::<sys::NullTest>());
    if !test.is_some_and(|t| !t.argisrow() && t.nulltesttype() == sys::NullTestType::IS_NOT_NULL) {
        return Ok(crate::pg::opt_abi(Some(a_r)));
    }
    let out = crate::pg::node_ptr(copy_object(crate::pg::opt_abi(Some(a_r)))?);
    set::agg_filter(crate::pg::required_node(&out)?, copy_object(crate::pg::opt_abi(arm.expr()))?);
    let te = list_first(crate::pg::planner_list(&read::agg_args(crate::pg::planner_node(&out)).cast()))
        .as_ptr()
        .cast::<sift_abi::PgList>();
    set::target_expr(crate::pg::required_node(&te.cast())?, copy_object(crate::pg::opt_abi(arm.result()))?);
    Ok(unsafe { crate::pg::borrow_node(out) })
}

pub fn compile_agg_native_impl(ap: &mut CAggPlan, agg_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let agg: *mut PgNode = agg_r.as_ptr().cast();
    let snap = CSiftAggCompileSnap::take(ap);
    let fc = unsafe { unnest_filter_as_case_impl(ap, PgRef::from_raw(agg))? };
    unsafe {
        let Some(fc_r) = PgRef::from_raw(fc.as_ptr().cast()) else {
            return Ok(false);
        };
        let a = distinct_case_as_filter(fc_r)?.as_ptr();
        let a0 = nodes::aggregate(sift_pg_base::pg::borrow::PgRef::from_raw(a.cast()));
        let mut g: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        g.restype = (a0[0] >> 32) as u32;
        let unfiltered = crate::pg::node_ptr(copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(a))?);
        set::agg_filter(crate::pg::required_node(&unfiltered)?, 0);
        let (ph_ok, new_args) = placeholder_values_impl(Some(ap), a0[2])?;
        set::agg_args(sift_pg_base::pg::planner::live(unfiltered)?, crate::pg::node_ptr(new_args));
        let Some(unfiltered_r) = PgRef::<sys::Aggref>::from_raw(unfiltered.cast()) else {
            return Ok(false);
        };
        if !ph_ok || !agg_kind_of(ap, unfiltered_r, &mut g)? {
            return Ok(false);
        }
        if a0[3] != 0 {
            match compile_filter_impl(ap, a0[3])? {
                Some(fcl) => g.fclause = fcl,
                None => {
                    let folded = crate::plan::qual::clause::filter_as_case(PgRef::from_raw(a))?;
                    snap.restore(ap)?;
                    return Ok(match PgRef::from_raw(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(folded).cast()) {
                        Some(fr) => compile_agg_native_impl(ap, fr)?,
                        None => false,
                    });
                }
            }
        }
        let args = unfiltered_r.args();
        let expr = |i| args.get(i)?.cast::<sys::TargetEntry>()?.expr();
        if g.kind == SAGG_COUNT_DISTINCT
            && args.len() == 1
            && let Some(row) = expr(0).filter(|n| tag_of(crate::pg::planner_node(&n.as_ptr().cast())) == TAG_ROW_EXPR)
        {
            if !compile_distinct_row(ap, row, &mut g)? {
                snap.restore(ap)?;
                return Ok(false);
            }
            push_call(ap, g)?;
            return Ok(true);
        }
        if g.kind != SAGG_COUNT_STAR {
            let two = g.kind == SAGG_ARG_MAX || g.kind == SAGG_ARG_MIN;
            let string_agg = g.kind == SAGG_STRING_AGG;
            let mut arg = if let Some(e0) = expr(0) {
                crate::pg::node_ptr(cols_api::plan_json_vars_or_test_rs(
                    ptr::from_mut(ap).cast(),
                    e0.as_ptr() as usize as u64,
                    true,
                    false,
                )?)
            } else {
                ptr::null_mut()
            };
            let prev_fc = ap.in_filter_case;
            if g.kind == SAGG_COUNT {
                let pvs = count_present_vars_impl(ap.inputs().planner, unfiltered_r)?;
                for y in pvs.iter().flatten() {
                    arg = y.as_ptr().cast();
                    if cols_api::read_of_rs(ptr::from_mut(ap).cast(), arg, true, &mut g.arg)? {
                        break;
                    }
                }
            }
            let score = !two
                && !string_agg
                && !agg_kind_distinct(g.kind)
                && sift_agg_score_col(
                    PgRef::from_raw(ptr::from_mut(ap).cast()),
                    PgRef::from_raw((arg).cast()),
                    PgRef::from_raw((&raw mut g.arg).cast()),
                )
                .map(u64::from)?
                    != 0;
            let arg_raises = if let Some(root) = ap.inputs().planner {
                safety::planned_expression_raises(root, crate::pg::planner_node(&arg))?
            } else {
                safety::node_may_raise_impl(crate::pg::planner_node(&arg))?
            };
            let derived_ok =
                !two && !agg_kind_valued(g.kind) && !(g.fclause != 0 && ap.seed().is_some_and(piped) && arg_raises);
            ap.in_filter_case = a != agg;
            let check_pavg = ap.check_path_avg;
            let arg_r = PgRef::from_raw(arg.cast());
            let arg_ok = args.len() == if two || string_agg { 2 } else { 1 }
                && (score
                    || ((cols_api::read_of_rs(ptr::from_mut(ap).cast(), arg, !two, &mut g.arg)?
                        || cols_api::read_numeric_path_rs(ap, arg_r, &mut g.arg)?
                        || (derived_ok
                            && (cols_api::derived_col_rs(ap, arg_r, false, &mut g.arg)?
                                || cols_api::pg_derived_col_rs(ptr::from_mut(ap).cast(), arg, false, &mut g.arg)?)))
                        && sift_agg_kind_takes_col(PgRef::from_raw((&raw const g).cast_mut().cast()), check_pavg)?))
                && !(agg_col_class(&g.arg) == SAGG_C_DATUM
                    && !(g.kind == SAGG_COUNT_DISTINCT && sift_dkey_datum_type(g.arg.typid)));
            ap.in_filter_case = prev_fc;
            let arg2_ok = if arg_ok && two {
                let e1 = expr(1).as_ptr().cast::<sift_abi::PgNode>();
                cols_api::plan_column_rs(ptr::from_mut(ap).cast(), e1.cast(), false, &mut g.arg2)?
                    && agg_arg_cmp_type(g.arg2.typid)
            } else {
                true
            };
            let coll_ok = if arg_ok && !string_agg {
                let coll = expr_type_mod_coll(crate::pg::opt_abi(expr(0)))?.2;
                pg_try_call(|| sift_agg_col_order_ok(g.arg.typid, coll, g.kind == SAGG_MIN || g.kind == SAGG_MAX))?
            } else {
                true
            };
            let d_pg = arg_ok && g.arg.derive > 0 && ap.spec.derive[(g.arg.derive - 1) as usize].kind == SVD_PG_EXPR;
            let d_num = arg_ok && g.arg.derive > 0 && ap.spec.derive[(g.arg.derive - 1) as usize].kind == SVD_NUM_EXPR;
            let (ok, set_datum_scale) = native_agg_post_check(NativeAggPostCheckArgs {
                arg_ok,
                class_is_none: arg_ok && agg_class(g.arg.typid) == SAGG_C_NONE,
                derive_is_pg_expr: d_pg,
                derive_is_num_expr: d_num,
                is_moment_kind: (SAGG_STDDEV_POP..=SAGG_VAR_SAMP).contains(&g.kind),
                is_sum_avg_count: matches!(g.kind, SAGG_SUM | SAGG_AVG | SAGG_COUNT),
                two,
                arg2_ok,
                string_agg,
                coll_order_ok: coll_ok,
            });
            if !ok {
                snap.restore(ap)?;
                return Ok(false);
            }
            if set_datum_scale {
                g.arg.scale = SIFT_AGG_SCALE_DATUM;
            }
        }
        push_call(ap, g)?;
        Ok(true)
    }
}

fn compile_agg_gen(ap: &mut CAggPlan, a_r: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let a: *mut PgNode = a_r.as_ptr().cast();
    let mut g: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
    let unfiltered = crate::pg::node_ptr(copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a) })?);
    set::agg_filter(crate::pg::required_node(&unfiltered)?, 0);
    let seed = ap.seed();
    let xseed_jexpr = seed.map_or(ptr::null_mut(), |x| x.jexpr);
    let piped_clash = seed.is_some_and(piped)
        && cols_api::gen_raises_rs(list_make1(a)?)?
        && (ap.derive_raises
            || (!xseed_jexpr.is_null()
                && safety::planned_virtual_opt_impl(
                    crate::pg::planner_node(&crate::pg::opt_abi(ap.inputs().planner).as_ptr().cast()),
                    crate::pg::planner_node(&xseed_jexpr.cast()),
                    false,
                )?)
            || cols_api::gen_raises_rs(ap.spec.gen_written.cast())?);
    if piped_clash {
        return Ok(false);
    }
    let a0 = nodes::aggregate(crate::pg::planner_node(&a));
    let (ok1, na) = placeholder_values_impl(Some(ap), a0[2])?;
    if !ok1 {
        return Ok(false);
    }
    set::agg_args(crate::pg::required_node(&unfiltered)?, crate::pg::node_ptr(na));
    let da = nodes::aggregate_position(crate::pg::planner_node(&a))[0];
    let (ok2, nda) = placeholder_values_impl(Some(ap), da)?;
    if !ok2 {
        return Ok(false);
    }
    set::direct_args(crate::pg::required_node(&unfiltered)?, nda);
    let ref_p = unsafe {
        pg_try_call(|| sift_agg_gen_compile(ptr::from_mut(ap).cast(), unfiltered.cast(), (&raw mut g).cast()))
    }?
    .cast::<PgNode>();
    if ref_p.is_null() {
        return Ok(false);
    }
    if a0[3] != 0 {
        match compile_filter_impl(ap, a0[3])? {
            Some(fc) => g.fclause = fc,
            None => return Ok(false),
        }
    }
    ap.spec.genref = leaf::p_lappend(ap.spec.genref.cast(), ref_p.cast())?.cast();
    ap.spec.gen_written = leaf::p_lappend(ap.spec.gen_written.cast(), a)?.cast();
    push_call(ap, g)?;
    Ok(true)
}

fn compile_grouping(ap: &mut CAggPlan, gf: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let Some(group) = gf.cast::<sys::GroupingFunc>() else { return Ok(false) };
    let refs = group.refs();
    if refs.len() > SIFT_AGG_MAX_KEYS || group.agglevelsup() != 0 {
        return Ok(false);
    }
    let mut f = CSiftAggFunc { nargs: refs.len() as i32, key: [0; SIFT_AGG_MAX_KEYS] };
    for (dst, r) in f.key.iter_mut().zip(refs) {
        let Some(k) = ap.key_index(r as u32) else { return Ok(false) };
        *dst = k;
    }
    let mut call: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
    call.kind = SAGG_GROUPING;
    call.arg.attno = ap.spec.funcs.count();
    call.restype = INT4OID;
    push_func(ap, f)?;
    push_call(ap, call)?;
    Ok(true)
}

pub fn compile_aggs(ap: &mut CAggPlan, e: PgRef<'_, sys::Node>, order: i32) -> Result<bool, SiftError> {
    ap.jexpr_order = order;
    let nonempty = ap
        .inputs()
        .planner
        .and_then(|r| r.parse())
        .is_some_and(|q| !q.group_clause().is_empty() && q.grouping_sets().is_empty());
    let vs = crate::plan::host::pg::ast_var_clause(
        e.as_ptr().cast(),
        ((PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS) as u64) as i64,
    )?;
    unsafe {
        for &n in leaf::p_list_slice(vs) {
            let mut n = n;
            let t = tag_of(crate::pg::planner_node(&n));
            if t != TAG_AGGREF && t != TAG_GROUPING_FUNC {
                continue;
            }
            if t == TAG_AGGREF {
                n = crate::plan::pb::misc::cut_find_rs(ap.cut_list(), crate::pg::required_node(&n)?)?.as_ptr().cast();
            }
            let Some(n_r) = PgRef::from_raw(n.cast()) else {
                continue;
            };
            if scan_tlist_has(ap.scan_targets(), n_r)? {
                if t == TAG_GROUPING_FUNC
                    && !crate::plan::pb::rules_cte::const_grouping_ok_rs(
                        PgRef::from_raw(ptr::from_mut(ap).cast()),
                        PgRef::from_raw(n),
                    )?
                {
                    return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, PgRef::from_raw(n.cast())));
                }
                continue;
            }
            if t == TAG_AGGREF {
                let norm = crate::plan::expr::compile::sift_vn_bind_agg_rs(PgRef::from_raw(n), nonempty)?;
                let (c0, c1) = if !norm.is_null() {
                    (norm, n)
                } else {
                    (n, crate::plan::expr::compile::sift_vn_filter_to_case_rs(PgRef::from_raw(n))?)
                };
                let mut native = |candidate| compile_agg_native_impl(ap, candidate);
                if !PgRef::from_raw(c0.cast()).map_or(Ok(false), &mut native)?
                    && !PgRef::from_raw(c1.cast()).map_or(Ok(false), native)?
                    && !compile_agg_gen(ap, n_r)?
                {
                    return Ok(agg_refused_at(ap, AGG_REFUSE_AGGREGATE, PgRef::from_raw(n.cast())));
                }
            } else if !compile_grouping(ap, n_r)? {
                return Ok(agg_refused_at(ap, AGG_REFUSE_KEY, PgRef::from_raw(n.cast())));
            }
            add_scan_var(ap, n_r)?;
        }
    }
    Ok(true)
}

fn compile_bin(ap: &mut CAggPlan, e_r: PgRef<'_, sys::Node>, k: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let e: *mut PgNode = e_r.as_ptr().cast();
    let rs = crate::plan::host::pg::plan_resolver(ptr::from_mut(ap).cast())?;
    let (ok_dt, trunc_us, date_source) = date_trunc_bin_impl(&rs, e_r, k)?;
    if ok_dt {
        let idx = ap.spec.nbins as usize;
        ap.spec.bin[idx] = CSiftAggBin {
            key: ap.spec.keys.count(),
            stride_us: trunc_us,
            origin: 0,
            date_source,
            out_date: expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e) })?.0 == DATEOID,
            status: 0,
        };
        ap.spec.nbins += 1;
        return Ok(true);
    }
    if tag_of(crate::pg::planner_node(&e)) != TAG_FUNC_EXPR {
        return Ok(false);
    }
    let f = nodes::function(crate::pg::planner_node(&e));
    let fi = catalog::function_info(f[0])?;
    if fi.1 as u32 != PG_CATALOG_NAMESPACE || list_len(crate::pg::planner_node(&crate::pg::node_ptr(f[3]))) != 3 {
        return Ok(false);
    }
    if fi.0 == 0 || unsafe { sift_pg_base::cstr::cstr_bytes(u2p::<c_char>(fi.0)) } != b"date_bin" {
        return Ok(false);
    }
    let stride = list_first(crate::pg::planner_list(&crate::pg::node_ptr(f[3]))).as_ptr().cast::<c_void>();
    let origin = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(f[3])), 2).as_ptr().cast::<c_void>();
    let mut shape = SiftDateBinShape::default();
    shape.stride_const = tag_of(crate::pg::planner_node(&stride.cast())) == TAG_CONST;
    shape.origin_const = tag_of(crate::pg::planner_node(&origin.cast())) == TAG_CONST;
    if shape.stride_const && shape.origin_const {
        let sk = nodes::constant(crate::pg::planner_node(&stride.cast()));
        let ok_c = nodes::constant(crate::pg::planner_node(&origin.cast()));
        shape.stride_null = ((sk[2] >> 32) & 1) != 0;
        shape.origin_null = ((ok_c[2] >> 32) & 1) != 0;
        if !shape.stride_null {
            let iv = nodes::interval(stride.cast());
            shape.stride = SiftInterval16 { time: iv[3] as i64, day: iv[2] as i64 as i32, month: iv[1] as i64 as i32 };
        }
        shape.origin = if shape.origin_null { 0 } else { ok_c[3] as i64 };
        let arg1 = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(f[3])), 1).as_ptr().cast::<c_void>();
        let col_ok = cols_api::plan_column_rs(ptr::from_mut(ap).cast(), arg1.cast(), false, k)?;
        let kt = k.typid;
        shape.source_ok = col_ok && (kt == TIMESTAMPOID || kt == TIMESTAMPTZOID) && ok_c[0] as u32 == kt;
    }
    let mut bin = SiftDateBin::default();
    let verdict = sift_shape_datebin(&shape, &mut bin);
    // SSV_OK=0, SSV_DATEBIN_MONTHS=5, SSV_DATEBIN_STRIDE=6, SSV_DATEBIN_ORIGIN=7
    if !matches!(verdict, 0 | 5 | 6 | 7) {
        return Ok(false);
    }
    let (stride_us, origin, status) = if verdict == 6 {
        let mut cbin = CSiftDateBin::default();
        let stride = CSiftInterval16 { time: shape.stride.time, day: shape.stride.day, month: shape.stride.month };
        sift_datebin_init(&mut cbin, &stride, shape.origin);
        (cbin.stride_us, cbin.origin, cbin.stride_status)
    } else {
        (bin.stride_us, bin.origin, bin.stride_status as u32)
    };
    let idx = ap.spec.nbins as usize;
    ap.spec.bin[idx] =
        CSiftAggBin { key: ap.spec.keys.count(), stride_us, origin, date_source: false, out_date: false, status };
    ap.spec.nbins += 1;
    Ok(true)
}

pub fn affine_key(ap: &mut CAggPlan, e: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let (v, delta, typid) = affine_of_impl(e)?;
    let mut base = zero_col();
    let has_sets = ap.inputs().planner.and_then(|r| r.parse()).is_some_and(|q| !q.grouping_sets().is_empty());
    let base_ok = v.is_some()
        && ap.spec.keys.count() > 0
        && !has_sets
        && cols_api::plan_column_rs(ptr::from_mut(ap).cast(), v.as_ptr().cast::<sift_abi::PgNode>(), false, &mut base)?;
    let (k0_att, k0_der, k0_typ) = if ap.spec.keys.count() > 0 {
        let k0 = ap.spec.keys[0];
        (k0.attno, k0.derive, k0.typid)
    } else {
        (0, 0, 0)
    };
    let (ok, lo, hi) = affine_key_prepare(AffineKeyPrepareArgs {
        has_var: v.is_some(),
        nkeys: ap.spec.keys.count(),
        has_sets,
        base_ok,
        base_attno: base.attno,
        key0_attno: k0_att,
        key0_derive: k0_der,
        key0_typid: k0_typ,
        typid,
        is_int4: typid == INT4OID,
        already_affine: ap.spec.affine,
        aff_lo: ap.spec.aff_lo,
        aff_hi: ap.spec.aff_hi,
    });
    if !ok {
        return Ok(false);
    }
    ap.spec.aff_lo = lo;
    ap.spec.aff_hi = hi;
    if !ap.spec.affine {
        ap.spec.affine = true;
        ap.spec.aff_type = typid;
    }
    let (nlo, nhi) = sift_planner::plan_rewrites::rewrite::affine_range(typid, delta, ap.spec.aff_lo, ap.spec.aff_hi);
    ap.spec.aff_lo = nlo;
    ap.spec.aff_hi = nhi;
    Ok(true)
}

pub fn compile_sort_key_impl(
    ap: &mut CAggPlan,
    source_r: PgRef<'_, sys::Node>,
    k: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let source: *mut PgNode = source_r.as_ptr().cast();
    let mut value = source;
    while tag_of(crate::pg::planner_node(&value)) == TAG_RELABEL {
        let rl = nodes::relabel(crate::pg::planner_node(&value));
        let (at, atm, _) =
            expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(rl[0])) })?;
        if rl[1] as u32 != at || (rl[2] as i64 as i32) != atm {
            break;
        }
        value = crate::pg::node_ptr(rl[0]);
    }
    let p_raw = ptr::from_mut(ap).cast::<PgNode>();
    let e = crate::pg::node_ptr(cols_api::plan_json_vars_or_test_rs(p_raw, value as usize as u64, true, false)?);
    let (score_hit, e_r) = unsafe {
        (
            sift_agg_score_col(
                PgRef::from_raw(p_raw.cast()),
                PgRef::from_raw((e).cast()),
                PgRef::from_raw(ptr::from_mut(k).cast()),
            )
            .map(u64::from)?,
            PgRef::from_raw(e.cast()),
        )
    };
    if score_hit != 0 {
        return Ok(true);
    }
    let rel = plan_rel_impl(ap)?;
    let no_xseed = ap.seed().is_none();
    let json_col = if no_xseed {
        crate::plan::qual::jsonb::eval::bind_json_column(5, Some(&rel), unsafe { PgRef::from_raw(e) })?
    } else {
        None
    };
    let ok = if let Some(col) = json_col {
        *k = col;
        true
    } else {
        cols_api::read_of_rs(p_raw, e, false, k)?
            || e_r.map_or(Ok(false), |er| compile_bin(ap, er, k))?
            || cols_api::derived_col_rs(ap, e_r, true, k)?
            || cols_api::pg_derived_col_rs(ptr::from_mut(ap).cast(), e, true, k)?
            || (base_type_oid(expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e) })?.0)?
                == NUMERICOID
                && cols_api::plan_column_rs(ptr::from_mut(ap).cast(), e, true, k)?)
    };
    if ok {
        let cs = if value != source { source } else { e };
        k.collid = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(cs) })?.2;
        return Ok(true);
    }
    Ok(false)
}
