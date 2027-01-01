#![cfg(feature = "host-pg")]
use crate::hooks::{sift_col_numeric_key_fits, xtime_pair};
use crate::hooks::{store_table_operand_exact, xtime_bound};
use crate::ile::periodic_text::{sift_agg_text_clause, text_branches};
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::{
    BOOLEAN_EQUAL_OP, CAggPlan, COL_STRAT_LIKE, COL_STRAT_NOT_LIKE, DATEVAL_NOBEGIN, DT_NOBEGIN,
    PVC_RECURSE_PLACEHOLDERS, RELOPT_BASEREL, REWRITE_TAG_ALT_SUBPLAN as TAG_ALT_SUBPLAN,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_SAOP as TAG_SAOP,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_BQ_RELID, SIFT_AGG_JHELD_VATT,
    SIFT_BQ_HEAP, SIFT_BQ_SCAN, TAG_FUNC_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR, agg_class, agg_vatt_is_json, zero_col,
};
use crate::plan::bridge::ast_helpers::base_type_oid;
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll, lappend, list_concat,
    list_first, list_len, list_make1, list_make2, list_nth, make_bool_const, make_const, make_opclause, make_var,
    tag_of,
};
use crate::plan::bridge::rewrite::u2p;
use crate::plan::bridge::shells_spill::sift_agg_unnest_length_vars;
use crate::plan::consts::{AGG_REFUSE_WHERE, INDEX_VAR};
use crate::plan::cte::cols_api;
use crate::plan::fuse::show::json_length_qual;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{fields, rewrite as nodes};
use crate::plan::pb::exports::card::{sift_agg_compile_text, sift_agg_text_qual};
use crate::plan::pb::exports::sift_agg_tid_qual;
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::qual::predicate_map::sift_agg_numeric_typmod_scale;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::tail::key_push::{implied_qual_impl, tests_bool_qual_impl};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{BOOLOID, BTLESS_STRATEGY_NUMBER, DATEOID, INT8OID, JSONBOID, NUMERICOID, TIMESTAMPOID, VARHDRSZ};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
fn batch_input(plan: &CAggPlan) -> Result<crate::plan::expr::lower::CSiftAggInput, SiftError> {
    use crate::plan::expr::lower::{CSiftAggInput, sift_agg_input_init_info};
    use sift_pg_base::zero::FromZeros;
    let mut input = CSiftAggInput {
        indexoid: plan.relid,
        is_table: plan.is_table,
        nkeys: if plan.is_table { plan.sch.natts } else { 0 },
        part_att: plan.tab_att,
        ..FromZeros::new_zeroed()
    };
    if !plan.is_table && !plan.index.is_null() {
        unsafe {
            pg_try_call(|| sift_agg_input_init_info(&raw mut input, plan.index))?;
        }
    }
    Ok(input)
}
pub(super) fn has_unnest_seed(plan: &CAggPlan) -> bool {
    unsafe { plan.xseed.as_ref() }.is_some_and(|seed| seed.unnest)
}
fn stable_op_rs(node: Option<PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError> {
    let n = crate::pg::opt_abi(node).as_ptr();
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_CONST || t == TAG_PARAM {
        return Ok(false);
    }
    Ok(throwing::has_vars(n)? == 0
        && throwing::volatile(n)? == 0
        && throwing::subplans(n)? == 0
        && throwing::returns_set(n)? == 0
        && !crate::ile::safety::node_has_extern_param_impl(node)?)
}
pub fn idx_var_rs(expr: Option<PgRef<'_, sift_pg_sys::pg::Node>>, col: i32) -> Result<u64, SiftError> {
    let e = crate::pg::opt_abi(expr).as_ptr();
    let att = if tag_of(crate::pg::planner_node(&e)) == TAG_VAR {
        let va = read::var_attno(e) as i32;
        if agg_vatt_is_json(va) { va } else { col + 1 }
    } else {
        col + 1
    };
    let (et, tm, cl) = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e) })?;
    make_var(INDEX_VAR, att as i16, base_type_oid(et)?, tm, cl, 0)
}
pub fn present_leaf_rs(ap: &CAggPlan, att: i32) -> Result<i32, SiftError> {
    let sch = if !ap.colrel.is_null() {
        crate::pg::node_ptr(nodes::column_relation(ap.colrel.cast())[0])
    } else {
        let rel = plan_rel_impl(ap)?;
        crate::plan::qual::jsonb::rel_leaves_schema(Some(&rel))?
            .map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast::<PgNode>())
    };
    if sch.is_null() {
        return Ok(-1);
    }
    let si = nodes::schema(sch);
    let ncols = si[0] as usize;
    if ncols == 0 || si[2] == 0 {
        return Ok(-1);
    }
    // SAFETY: `si[2]` points to `ncols` `SiftColDef` entries in the live schema `sch`.
    unsafe {
        let cols = crate::guard::opt_slice(u2p::<SiftColDef>(si[2]), ncols);
        for (c, d) in cols.iter().enumerate() {
            if i32::from(d.attno) == att && d.is_present() {
                return Ok(c as i32);
            }
        }
    }
    Ok(-1)
}
fn doc_pres_of(
    ap: &CAggPlan,
    nt: Option<PgRef<'_, sift_pg_sys::pg::NullTest>>,
) -> Result<Option<(i32, i32)>, SiftError> {
    if ap.is_table || ap.colrel.is_null() || ap.ops.is_null() {
        return Ok(None);
    }
    let ops0 = nodes::store_ops(ap.ops.cast());
    if ops0[2] == 0 {
        return Ok(None);
    }
    let jbits = nodes::features(ap.ops.cast())[2];
    let exact_vals = (jbits & 1) != 0;
    let doc_pres = ((jbits >> 1) & 1) != 0;
    let is_unnest = has_unnest_seed(ap);
    let nt0 = nodes::null_test(nt);
    let arg = crate::pg::node_ptr(nt0[1]);
    if !doc_pres || (!exact_vals && is_unnest) || nt0[2] != 0 || tag_of(crate::pg::planner_node(&arg)) != TAG_VAR {
        return Ok(None);
    }
    let v0 = nodes::var(crate::pg::planner_node(&arg));
    if (v0[2] >> 32) as u32 == JSONBOID {
        let rel = plan_rel_impl(ap)?;
        if let Some(att) = crate::plan::qual::jsonb::doc_of(
            Some(&rel),
            crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&arg)),
        )? {
            let leaf = present_leaf_rs(ap, att)?;
            if leaf >= 0 {
                return Ok(Some((att, leaf)));
            }
        }
        return Ok(None);
    }
    let va = v0[1] as i64 as i32;
    let leaf = va - SIFT_AGG_JHELD_VATT;
    let sch = crate::pg::node_ptr(nodes::column_relation(ap.colrel.cast())[0]);
    let si = nodes::schema(sch);
    let ncols = si[0] as i32;
    if va < SIFT_AGG_JHELD_VATT || leaf >= ncols {
        return Ok(None);
    }
    // SAFETY: `si[2]` points to `ncols` `SiftColDef` entries in `sch`.
    let (attno, present) = unsafe {
        let cols = crate::guard::opt_slice(u2p::<SiftColDef>(si[2]), ncols as usize);
        let d = &cols[leaf as usize];
        (i32::from(d.attno), d.is_present())
    };
    if !present {
        return Ok(None);
    }
    Ok(Some((attno, leaf)))
}
fn chosen_alts_mut(n: NodeOpt<'_>, rows: f64) -> Result<u64, SiftError> {
    if n.is_none() {
        return Ok(0);
    }
    if tag_of(crate::pg::planner_node(&n.as_ptr())) != TAG_ALT_SUBPLAN {
        let kids = expr_kids(n, true)?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids
                .push(chosen_alts_mut(crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&k)), rows)?);
        }
        return expr_replace_kids(n, &mut nkids);
    }
    let mut best = ptr::null_mut::<PgNode>();
    let mut best_cost = f64::INFINITY;
    for subplan in nodes::alternative_plans(n).iter().flatten() {
        let sp = subplan.as_ptr();
        let st = f64::from_bits(nodes::subplan_inputs(crate::plan::join::pg::u64_p(sp))[3]);
        let pc = f64::from_bits(nodes::subplan_cost(crate::pg::planner_node(&sp))[0]);
        let c = st + rows * pc;
        if best.is_null() || c < best_cost {
            best = sp;
            best_cost = c;
        }
    }
    copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(best.cast()) })
}
fn unsafe_initplan_walk(
    node: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    root: Option<PgRef<'_, sift_pg_sys::pg::PlannerInfo>>,
) -> Result<bool, SiftError> {
    let Some(node) = node else {
        return Ok(false);
    };
    let n = node.as_ptr().cast();
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_SUBPLAN {
        return unsafe_initplan_walk(
            crate::pg::planner_node(&crate::pg::node_ptr(nodes::subplan_inputs(n as usize as u64)[1])),
            root,
        );
    }
    if t == TAG_PARAM {
        let pm = nodes::parameter(node.cast());
        if pm[0] == 1 {
            let pid = pm[1] as i64 as i32;
            let ancestors = core::iter::successors(root, |planner| planner.parent_root());
            for planner in ancestors.clone() {
                if planner
                    .init_plans()
                    .of::<sift_pg_sys::pg::SubPlan>()
                    .any(|plan| plan.set_param().iter().any(|id| id == pid))
                {
                    return Ok(!crate::ile::safety::initplan_ok_impl(planner, crate::pg::planner_node(&n))?);
                }
            }
            for planner in ancestors.skip(1) {
                if planner.plan_params().iter().flatten().any(|item| {
                    crate::plan::host::client::fd_get(item.as_ptr().cast(), fields::FD_PLANNERPARAMITEM_PARAMID) as i32
                        == pid
                }) {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
    }
    for k in expr_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(n) }, false)? {
        if unsafe_initplan_walk(crate::pg::planner_node(&k), root)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn ql_ext_tail(
    op: u32,
    ap: &mut CAggPlan,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    out: &mut [u64; 4],
) -> Result<(), SiftError> {
    let p_ptr: *mut CAggPlan = ap;
    let a_p = p_ptr.cast::<PgNode>();
    let b_p = crate::pg::node_ptr(b);
    match op {
        914 => {
            if c == 0 {
                let iq_len = list_len(crate::pg::planner_node(&ap.spec.indexqual.cast()))
                    + list_len(crate::pg::planner_node(&ap.spec.jsonqual.cast()));
                let vq_len = list_len(crate::pg::planner_node(&ap.spec.vqual.cast()));
                out[1] = u64::from(iq_len as u32) | (u64::from(vq_len as u32) << 32);
                out[2] = list_len(crate::pg::planner_node(&ap.batch_quals.cast())) as u32 as u64;
                out[3] = u64::from(list_len(crate::pg::planner_node(&ap.text_quals.cast())) as u32)
                    | (u64::from(ap.spec.tid_range) << 32);
                let cl = crate::pg::node_ptr(nodes::restriction(b)[0]);
                let pc = (nodes::restriction(b)[1] & 1) != 0;
                let indpred = if !ap.index.is_null() {
                    crate::pg::node_ptr(nodes::index(crate::pg::planner_node(&ap.index.cast()))[3])
                } else {
                    ptr::null_mut()
                };
                if unsafe {
                    crate::plan::unnest::exists::plan::unnest_test_ri_inner(&*a_p.cast(), PgRef::from_raw(b_p))
                }? || (!indpred.is_null() && crate::plan::host::pg::ast_implied(list_make1(cl)?, indpred, 0)? != 0)
                {
                    out[0] = 1;
                } else if unsafe {
                    crate::plan::pb::rollup_markers::marker_take_rs(
                        PgRef::from_raw(a_p.cast()),
                        PgRef::from_raw(b_p.cast()),
                    )
                }? {
                    out[0] = 2;
                } else if !pc
                    && (unsafe { sift_agg_tid_qual(PgRef::from_raw(a_p.cast()), PgRef::from_raw(b_p.cast())) }?
                        || unsafe { sift_agg_text_qual(PgRef::from_raw(a_p.cast()), PgRef::from_raw(b_p.cast())) }?)
                {
                    out[0] = 3;
                }
            } else if c == 1 {
                let (ib, imp, vb, bb, bqs) = (in_i32[0], in_i32[1], in_i32[2], in_i32[3], in_i32[4]);
                let tb = b as u32 as i32;
                let va = list_len(crate::pg::planner_node(&ap.spec.vqual.cast()));
                let sc = list_len(crate::pg::planner_node(&ap.batch_quals.cast())) <= bb
                    && (list_len(crate::pg::planner_node(&ap.spec.indexqual.cast()))
                        + list_len(crate::pg::planner_node(&ap.spec.jsonqual.cast()))
                        - imp
                        > ib
                        || list_len(crate::pg::planner_node(&ap.text_quals.cast())) > tb
                        || ((b >> 32) == 0 && ap.spec.tid_range));
                let mut mn = if sc { SIFT_BQ_SCAN } else { SIFT_BQ_HEAP };
                let mut mx = mn;
                for (idx, vq) in crate::plan::host::client::list_ptrs(ap.spec.vqual.cast())
                    .skip(vb.max(0) as usize)
                    .take((va - vb).max(0) as usize)
                    .enumerate()
                {
                    let sk = if bqs >= 0 && va == vb + 1 {
                        bqs
                    } else {
                        super::batch::bq_clause_stage_impl(&batch_input(ap)?, crate::pg::p2u(vq))?
                    };
                    mn = if sc {
                        SIFT_BQ_SCAN
                    } else if idx == 0 {
                        sk
                    } else {
                        mn.min(sk)
                    };
                    mx = if idx == 0 && !sc { sk } else { mx.max(sk) };
                }
                out[0] = mn as u32 as u64;
                out[1] = mx as u32 as u64;
            } else {
                let rf = nodes::restriction(b);
                let rf0 = crate::pg::node_ptr(rf[0]);
                let pc = (rf[1] & 1) != 0;
                let rs = !pc
                    && crate::ile::safety::planned_expr_may_raise_after_impl(
                        crate::pg::required_node(&ap.root.cast())?,
                        crate::pg::planner_node(&rf0.cast()),
                        None,
                    )?;
                let ct = tag_of(crate::pg::planner_node(&rf0));
                let ar = if ct == TAG_OPER_EXPR {
                    read::op_args(rf0).cast::<PgList>()
                } else if ct == TAG_FUNC_EXPR {
                    read::func_args(crate::pg::planner_node(&rf0)).cast::<PgList>()
                } else {
                    ptr::null_mut()
                };
                let mut hd = false;
                let vq_len = list_len(crate::pg::planner_node(&ap.spec.vqual.cast()));
                if vq_len > c - 2 {
                    for x in crate::plan::host::client::list_ptrs(ar.cast()) {
                        if tag_of(crate::pg::planner_node(&x)) == TAG_VAR
                            && (nodes::var(crate::pg::planner_node(&x))[2] >> 32) as u32 == JSONBOID
                        {
                            hd = true;
                        }
                    }
                }
                out[0] = u64::from(rs) | ((vq_len as u64) << 32);
                out[1] = if hd { rf[0] } else { 0 };
            }
        }
        915 => {
            if c < 0 {
                ap.why = AGG_REFUSE_WHERE;
                ap.why_at = u2p(nodes::restriction(b)[0]);
            } else {
                ap.spec.vqual_ordered = c != 0;
                ap.spec.vqual_prune_n = in_i32[0];
                let mut ok = true;
                if ap.spec.vqual_ordered {
                    if b != 0 {
                        ap.why = AGG_REFUSE_WHERE;
                        ap.why_at = b_p.cast();
                        ok = false;
                    } else {
                        for q in crate::plan::host::client::list_ptrs(ap.spec.vqual.cast()) {
                            if !super::batch::pgqual_plan_ok(
                                crate::pg::opt_abi(ap.inputs().planner),
                                &batch_input(ap)?,
                                crate::pg::p2u(q),
                            )? {
                                ap.why = AGG_REFUSE_WHERE;
                                ap.why_at = q.cast();
                                ok = false;
                                break;
                            }
                        }
                    }
                }
                if ok
                    && in_i32[1] >= 0
                    && !ap.spec.vqual_ordered
                    && !ap.spec.vqual.is_null()
                    && !super::batch::bq_vx_stable(&batch_input(ap)?, unsafe {
                        sift_pg_base::pg::borrow::PgListRef::from_raw(ap.spec.vqual.cast())
                    })?
                {
                    ap.why = AGG_REFUSE_WHERE;
                    ok = false;
                }
                if ok {
                    let (fits, vars) =
                        crate::plan::expr::compile::pgexpr_vars(ap.spec.vqual.cast(), SIFT_AGG_BQ_RELID, 0)?;
                    let _ = crate::plan::host::pg::free_deep(vars.cast())?;
                    if !fits {
                        ap.why = AGG_REFUSE_WHERE;
                        ok = false;
                    }
                }
                if ok {
                    crate::plan::pb::scope::marker_joins_rs(unsafe { PgRef::from_raw(a_p) })?;
                    ok = unsafe { sift_agg_compile_text(PgRef::from_raw(a_p.cast())) }?
                        && !(ap.spec.tid_range && !ap.text.is_null());
                }
                out[0] = u64::from(ok);
            }
        }
        916 => match c {
            0 => {
                let hz = !ap.ops.is_null() && nodes::store_ops(ap.ops.cast())[0] != 0;
                let pc = (nodes::restriction(b)[1] & 1) != 0;
                *out = [(ap.root) as usize as u64, (ap.rel) as usize as u64, u64::from(pc) | (u64::from(hz) << 1), 0];
            }
            1 => out[0] = (tests_bool_qual_impl(ap, b)?).as_ptr() as usize as u64,
            2 => {
                let qt = tag_of(crate::pg::planner_node(&b_p));
                let arg = if qt == TAG_NULL_TEST {
                    read::null_arg(crate::pg::planner_node(&b_p))
                } else if qt == TAG_OPER_EXPR {
                    list_first(crate::pg::planner_list(&(read::op_args(b_p)).cast())).as_ptr().cast::<c_void>()
                } else if qt == TAG_SAOP {
                    list_first(crate::pg::planner_list(&crate::pg::node_ptr(
                        nodes::comparison(crate::pg::planner_node(&b_p))[2],
                    )))
                    .as_ptr()
                    .cast::<sift_abi::PgList>()
                    .cast::<c_void>()
                } else {
                    ptr::null_mut()
                };
                if !ap.index.is_null() && !arg.is_null() && tag_of(crate::pg::planner_node(&arg.cast())) == TAG_VAR {
                    let va = read::var_attno(arg) as i64 as i32;
                    let nk = ((nodes::index(crate::pg::planner_node(&ap.index.cast()))[1] >> 16) & 0xFFFF) as i32;
                    if va >= 1 && va <= nk {
                        ap.key_quals = crate::pg::node_raw(lappend(
                            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.key_quals.cast()) },
                            in_u64[0],
                        )?)
                        .cast();
                    }
                }
                ap.spec.indexqual = (list_concat(ap.spec.indexqual.cast(), crate::pg::node_ptr(in_u64[1]))?).cast();
            }
            3 | 4 => {
                let is_u = has_unnest_seed(ap);
                let hd = ap.is_table
                    && is_u
                    && throwing::subplans(b_p)? == 0
                    && !crate::ile::safety::has_any_param_impl(crate::pg::planner_node(&b_p.cast()))?;
                let tjson = !ap.ops.is_null() && ((nodes::features(ap.ops.cast())[0] >> 2) & 1) != 0;
                let skip = c == 4 || hd || (ap.is_table && !tjson) || crate::plan::cte::cols::plan_unnest_keys_rs(a_p)?;
                if !skip {
                    let rel = plan_rel_impl(ap)?;
                    out[0] = (crate::plan::qual::jsonb::eval::json_qual(
                        Some(&rel),
                        crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&b_p)),
                    )?
                    .as_ptr()) as usize as u64;
                }
                out[1] = u64::from(hd);
            }
            5 => {
                ap.spec.jsonqual = crate::pg::node_raw(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.spec.jsonqual.cast()) },
                    b,
                )?)
                .cast()
            }
            6 => {
                // SAFETY: the planner keeps the relation and the restriction.
                let (rel, ri) =
                    unsafe { (sift_pg_base::pg::planner::live(ap.rel)?, sift_pg_base::pg::planner::live(b_p)?) };
                out[0] = u64::from(sift_agg_text_clause(rel, ri)?)
            }
            7 => {
                ap.batch_quals = crate::pg::node_raw(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.batch_quals.cast()) },
                    b,
                )?)
                .cast()
            }
            8 => ap.heap_rows = true,
            9 => {
                let mut rest = None;
                let quals = unsafe {
                    crate::plan::pb::join_star::tests_contains_quals_rs(
                        PgRef::from_raw(a_p.cast()),
                        PgRef::from_raw(b_p.cast()),
                        &mut rest,
                    )
                }?;
                out[0] = quals.map_or(0, |r| r.as_ptr() as u64);
                out[1] = rest.map_or(0, |r| r.as_ptr() as u64);
            }
            10 => {
                let rel = plan_rel_impl(ap)?;
                let ts =
                    crate::plan::qual::contains::contains_quals(Some(&rel), crate::pg::planner_node(&b_p))?.as_ptr();
                out[0] = (ts) as usize as u64;
                if ts.is_null() {
                    out[1] = cols_api::plan_json_vars_or_test_rs(a_p, b, true, true)?;
                }
            }
            11 => ap.spec.indexqual = (list_concat(ap.spec.indexqual.cast(), b_p)?).cast(),
            12 => {
                ap.spec.indexqual = crate::pg::node_raw(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ap.spec.indexqual.cast()) },
                    b,
                )?)
                .cast()
            }
            _ => {}
        },
        917 => {
            if ap.batch_ok {
                let rows = f64::from_bits(nodes::relation_cost(ap.inputs().base)[1]).max(1.0);
                let jt = cols_api::plan_json_vars_or_test_rs(a_p, b, true, true)?;
                let dn = crate::pg::node_ptr(cols_api::doc_nulls_as_presence_rs(a_p, jt)?);
                let ul = unsafe {
                    sift_pg_base::pg::pg_try_call(|| {
                        sift_agg_unnest_length_vars(&mut *a_p.cast(), sift_pg_base::pg::borrow::PgRef::from_raw(dn))
                    })
                }?
                .as_ptr()
                .cast::<PgNode>();
                let cl = crate::pg::node_ptr(chosen_alts_mut(
                    crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&ul)),
                    rows,
                )?);
                let relid = nodes::relation(ap.inputs().base)[0] & 0xFFFF;
                let _ = crate::plan::host::pg::ast_change_vars(cl, relid, 1, 0)?;
                let mut jb = false;
                if has_unnest_seed(ap) {
                    let vs = crate::plan::host::pg::ast_var_clause(cl, (PVC_RECURSE_PLACEHOLDERS as u64) as i64)?;
                    for v in crate::plan::host::client::list_ptrs(vs.cast()) {
                        jb |= (nodes::var(crate::pg::planner_node(&v))[2] >> 32) as u32 == JSONBOID;
                    }
                }
                if !jb {
                    let st2 = super::batch::bq_plan_stage_rs(
                        crate::pg::opt_abi(ap.inputs().planner),
                        &batch_input(ap)?,
                        crate::pg::p2u(cl),
                    )?;
                    if st2 >= 0 {
                        let mut imp = 0i32;
                        ap.spec.vqual = crate::plan::host::pg::append(ap.spec.vqual.cast(), cl.cast())?.cast();
                        let hz = !ap.ops.is_null() && nodes::store_ops(ap.ops.cast())[0] != 0;
                        if c != 0 && hz {
                            let rel = plan_rel_impl(ap)?;
                            let im = implied_qual_impl(unsafe { crate::pg::borrow_node(ap.root) }, b)?;
                            let iq = if im != 0 { index_qual_impl(ap, im)?.as_ptr() } else { ptr::null_mut() };
                            let uk = crate::plan::cte::cols::plan_unnest_keys_rs(a_p)?;
                            let ln = if uk {
                                ptr::null_mut::<PgNode>()
                            } else {
                                let clause = crate::pg::planner_node::<sift_pg_sys::pg::Node>(&b_p);
                                json_length_qual(&rel, clause.and_then(|n| n.cast()))?.as_ptr()
                            };
                            if !iq.is_null() {
                                ap.spec.indexqual =
                                    crate::plan::host::pg::append(ap.spec.indexqual.cast(), iq.cast())?.cast();
                                imp += 1;
                            }
                            if !ln.is_null() {
                                ap.spec.jsonqual =
                                    crate::plan::host::pg::append(ap.spec.jsonqual.cast(), ln.cast())?.cast();
                                imp += 1;
                            }
                        }
                        *out = [1, st2 as u32 as u64, imp as u32 as u64, 0];
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn ql_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    _io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p_ptr = u2p::<CAggPlan>(a);
    let a_p = p_ptr.cast::<PgNode>();
    let b_p = crate::pg::node_ptr(b);
    match op {
        900 => {
            if c == 1 {
                out[0] = u64::from(cols_api::plan_opfamily_rs(a_p, b as i32));
            } else {
                let ap = unsafe { &*p_ptr };
                let amsearch =
                    ap.index.is_null() || ((nodes::index(crate::pg::planner_node(&ap.index.cast()))[1] >> 36) & 1) != 0;
                let is_u = has_unnest_seed(ap);
                let exact_v = !ap.ops.is_null() && (nodes::features(ap.ops.cast())[2] & 1) != 0;
                out[0] = u64::from(ap.is_table)
                    | (u64::from(ap.in_filter) << 1)
                    | (u64::from(amsearch) << 2)
                    | (u64::from(is_u) << 3)
                    | (u64::from(exact_v) << 4);
                out[1] = nodes::relation(ap.inputs().base)[0] & 0xFFFF;
                out[2] = ap.sch.natts as u64;
            }
        }
        901 => match c {
            0 => {
                let t = tag_of(crate::pg::planner_node(&b_p));
                out[0] = u64::from(t == TAG_CONST || t == TAG_PARAM || stable_op_rs(crate::pg::planner_node(&b_p))?);
            }
            2 => {
                out[0] = u64::from(
                    tag_of(crate::pg::planner_node(&b_p)) == TAG_PARAM
                        && nodes::parameter(crate::pg::planner_node(&b_p))[0] == 0,
                )
            }
            3 => out[0] = u64::from(tag_of(crate::pg::planner_node(&b_p)) == TAG_PARAM),
            _ => {
                let inf = unsafe { (&*p_ptr).in_filter };
                let sb = stable_op_rs(crate::pg::planner_node(&b_p))?;
                let t = tag_of(crate::pg::planner_node(&b_p));
                let ok = if t == TAG_PARAM {
                    let pk = nodes::parameter(crate::pg::planner_node(&b_p))[0];
                    pk == 0 || (!inf && pk == 1)
                } else if sb {
                    !inf
                } else {
                    t == TAG_CONST && ((nodes::constant(crate::pg::planner_node(&b_p))[2] >> 32) & 1) == 0
                };
                out[0] = u64::from(ok);
                out[1] = u64::from(sb);
            }
        },
        902 => {
            let mut col = zero_col();
            let inf = unsafe { (&*p_ptr).in_filter };
            let ok = (cols_api::plan_column_rs(a_p, b_p, c != 0, &mut col)? && (col.jmember == 0 || inf))
                || (inf
                    && expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(b_p) })?.0 == BOOLOID
                    && cols_api::plan_expr_column_rs(a_p, b, &mut col)?);
            out[0] = u64::from(ok);
            out[1] = u64::from(col.attno as u32) | (u64::from(col.typid) << 32);
            out[2] = u64::from(col.scale as u32) | (u64::from(col.jleaf as u32) << 32);
        }
        903 => {
            if in_u64.len() == 1 {
                out[0] =
                    u64::from(unsafe { store_table_operand_exact(b as u32, c as i32, a_p.cast(), in_u64[0] != 0) }?);
            } else {
                let (opno, fam, ct, sc, cn, on) = (
                    in_u64[0] as u32,
                    in_u64[1] as u32,
                    in_u64[2] as u32,
                    in_u64[3] as i32,
                    crate::pg::node_ptr(in_u64[4]),
                    crate::pg::node_ptr(in_u64[5]),
                );
                let tm = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(cn) })?.1;
                let ps =
                    if fam != 0 { catalog::operator_strategy(u64::from(opno), u64::from(fam), 0)?.0 as i32 } else { 0 };
                let pr = if fam != 0 { crate::plan::qual::batch::qual_private_strategy_rs(opno, fam)? } else { 0 };
                let eff = if ps != 0 { ps } else { pr };
                let on_const_nn = tag_of(crate::pg::planner_node(&on)) == TAG_CONST
                    && ((nodes::constant(crate::pg::planner_node(&on))[2] >> 32) & 1) == 0;
                let lk = (eff == COL_STRAT_LIKE || eff == COL_STRAT_NOT_LIKE)
                    && agg_class(ct) == SAGG_C_TEXT
                    && on_const_nn
                    && match crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&on)) {
                        Some(r) => crate::plan::qual::batch::qual_like_exact(r)?,
                        None => false,
                    };
                let nf = ct == NUMERICOID && tm >= VARHDRSZ && sift_agg_numeric_typmod_scale(tm) == sc;
                let nk = ct == NUMERICOID
                    && on_const_nn
                    && sift_col_numeric_key_fits(sc, read::const_value(crate::pg::planner_node(&on)) as usize);
                let icoll = if tag_of(crate::pg::planner_node(&b_p)) == TAG_OPER_EXPR {
                    nodes::operator(crate::pg::planner_operator(&b_p))[2] >> 32
                } else {
                    0
                };
                out[0] = u64::from(ps as u32) | (u64::from(pr as u32) << 32);
                out[1] = icoll | (u64::from(lk) << 32);
                out[2] = u64::from(nf) | (u64::from(nk) << 1);
            }
        }
        904 => {
            let q = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a_p) })?;
            let (ct, fam) = (in_u64[3] as u32, in_u64[4] as u32);
            let mut args = if in_u64[5] != 0 {
                crate::pg::node_raw(list_make2(b, in_u64[0])?).cast::<PgList>()
            } else {
                read::op_args(crate::pg::node_ptr(q))
            };
            let iv = crate::pg::node_ptr(idx_var_rs(crate::pg::planner_node(&b_p), in_u64[2] as i32 - 1)?);
            crate::plan::host::client::list_replace(args, 0, iv);
            set::operator_args(
                crate::pg::planner_operator(&crate::pg::node_ptr(q))
                    .ok_or_else(|| sift_host::SiftError::invariant("expected operator"))?,
                crate::pg::planner_list(&args.cast()),
                in_u64[1],
            );
            set::operator_function(q, catalog::operator_info(in_u64[1])?[0]);
            let a1 = list_nth(crate::pg::planner_list(&args.cast()), 1).as_ptr().cast::<sift_abi::PgList>();
            if tag_of(crate::pg::planner_node(&a1.cast())) == TAG_CONST
                && ((nodes::constant(crate::pg::planner_node(&a1.cast()))[2] >> 32) & 1) == 0
            {
                let kc = nodes::constant(crate::pg::planner_node(&a1.cast()));
                let rt = base_type_oid(kc[0] as u32)?;
                if (ct == DATEOID && rt == TIMESTAMPOID) || (ct == TIMESTAMPOID && rt == DATEOID) {
                    let mut st2: c_int = c;
                    let mut v = 0i64;
                    let rc = unsafe {
                        pg_try_call(|| xtime_bound(ct, rt, kc[3] as usize, (&raw mut st2).cast(), (&raw mut v).cast()))
                    }?;
                    if rc == 3 {
                        st2 = BTLESS_STRATEGY_NUMBER;
                        v = if ct == DATEOID { DATEVAL_NOBEGIN } else { DT_NOBEGIN };
                    }
                    if rc == 1 || rc == 3 {
                        let op2 = crate::plan::host::pg::family_member(
                            u64::from(fam),
                            u64::from(ct),
                            u64::from(ct),
                            st2 as i64,
                        )? as u32;
                        if op2 != 0 {
                            set::operator_args(
                                crate::pg::planner_operator(&crate::pg::node_ptr(q))
                                    .ok_or_else(|| sift_host::SiftError::invariant("expected operator"))?,
                                crate::pg::planner_list(&args.cast()),
                                u64::from(op2),
                            );
                            set::operator_function(q, catalog::operator_info(u64::from(op2))?[0]);
                            let nc = if ct == DATEOID {
                                make_const(DATEOID, -1, 0, 4, v as i32 as i64 as u64, false, true)?
                            } else {
                                make_const(TIMESTAMPOID, -1, 0, 8, v as u64, false, true)?
                            };
                            crate::plan::host::client::list_replace(args, 1, nc as *mut _);
                        }
                    }
                }
            }
            let _ = &mut args;
            out[0] = q;
        }
        905 => match c {
            -1 => out[0] = u64::from(tag_of(crate::pg::planner_node(&a_p)) == TAG_SAOP),
            -2 => out[0] = u64::from(xtime_pair(a as u32, b as u32)),
            0 => {
                let s = nodes::comparison(crate::pg::planner_node(&a_p));
                out = [s[3], s[0], s[1], s[2]];
            }
            _ => {
                let q = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a_p) })?;
                let args = crate::pg::u64_ptr::<PgList>(
                    nodes::comparison(crate::pg::planner_node(&crate::pg::node_ptr(q)))[2],
                );
                let iv = crate::pg::node_ptr(idx_var_rs(crate::pg::planner_node(&b_p), c - 1)?);
                crate::plan::host::client::list_replace(args, 0, iv);
                out[0] = q;
            }
        },
        906 => out[0] = u64::from(doc_pres_of(unsafe { &*p_ptr }, crate::pg::planner_node(&b_p))?.is_some()),
        907 => {
            if c == -1 {
                let ap = unsafe { &*p_ptr };
                if let Some((att, leaf)) = doc_pres_of(ap, crate::pg::planner_node(&b_p))? {
                    let q = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(b_p) })?;
                    let relid = (nodes::relation(ap.inputs().base)[0] & 0xFFFF) as u32;
                    let pr =
                        crate::pg::node_ptr(make_var(relid, (SIFT_AGG_JHELD_VATT + leaf) as i16, INT8OID, -1, 0, 0)?);
                    let mut col = zero_col();
                    if !ap.in_filter || cols_api::plan_column_rs(a_p, pr, false, &mut col)? {
                        let arg = if ap.in_filter {
                            idx_var_rs(crate::pg::planner_node(&pr), att - 1)?
                        } else {
                            make_var(INDEX_VAR, att as i16, JSONBOID, -1, 0, 0)?
                        };
                        set::null_arg(crate::pg::required_node(&crate::pg::node_ptr(q))?, arg);
                        out[0] = q;
                    }
                }
            } else {
                let q = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a_p) })?;
                set::null_arg(
                    crate::pg::required_node(&crate::pg::node_ptr(q))?,
                    idx_var_rs(crate::pg::planner_node(&b_p), c - 1)?,
                );
                out[0] = q;
            }
        }
        908 => {
            let ap = unsafe { &*p_ptr };
            let is_u = has_unnest_seed(ap);
            if is_u && !ap.is_table {
                let rel = plan_rel_impl(ap)?;
                out[0] = (crate::plan::qual::jsonb::eval::json_text_qual(
                    Some(&rel),
                    crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&b_p)),
                )?
                .as_ptr()) as usize as u64;
            }
        }
        909 => {
            out[0] = make_opclause(BOOLEAN_EQUAL_OP, BOOLOID, a, make_bool_const(b != 0, false)?, 0)?;
        }
        911 => {
            if c == 2 {
                out[0] = u64::from(crate::ile::safety::planned_expr_may_raise_after_impl(
                    crate::pg::required_node(&a_p.cast())?,
                    crate::pg::planner_node(&b_p.cast()),
                    None,
                )?);
            } else {
                let ri = nodes::restriction(a);
                out[0] = if c == 0 { ri[0] } else { ri[1] & 1 };
                out[1] = ri[1] >> 8;
                out[2] = if c == 0 {
                    crate::plan::host::client::fd_get(b_p, fields::FD_RELOPTINFO_BASERESTRICTINFO)
                } else {
                    ri[0]
                };
            }
        }
        912 => {
            let root = unsafe { (&*p_ptr).inputs().planner };
            out[0] = u64::from(unsafe_initplan_walk(
                crate::pg::planner_node(&crate::pg::node_ptr(nodes::restriction(b)[0])),
                root,
            )?);
        }
        913 => {
            let ap = unsafe { &mut *p_ptr };
            let root = ap.root;
            let r0 = nodes::relation(ap.inputs().base);
            let relid = r0[0] & 0xFFFF;
            let reloptkind = (r0[0] >> 16) & 0xFF;
            let mut gt = !ap.xseed.is_null() && (nodes::planner_global(ap.inputs().planner)[1] & 1) != 0;
            let (mut cl, mut fq) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
            let bri = crate::pg::node_ptr(r0[3]);
            for ri in crate::plan::host::client::list_ptrs(bri.cast()) {
                let rf = nodes::restriction(crate::plan::join::pg::u64_p(ri));
                let pc = (rf[1] & 1) != 0;
                gt |= pc;
                cl = crate::pg::node_raw(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((cl.cast::<sift_abi::PgList>()).cast()) },
                    rf[0],
                )?);
                if !pc
                    && bms_is_empty(rf[2])
                    && bms_equal(rf[3], r0[1])?
                    && !unsafe {
                        crate::plan::unnest::exists::plan::unnest_test_ri_inner(&*a_p.cast(), PgRef::from_raw(ri))
                    }?
                {
                    fq = (lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(fq.cast()) },
                        copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(rf[0])) })?,
                    )?)
                    .as_ptr();
                }
            }
            let _ = crate::plan::host::pg::ast_change_vars(fq.cast(), relid, 1, 0)?;
            ap.spec.fact_quals = fq.cast();
            ap.spec.marker = ptr::null_mut();
            ap.spec.vqual_ordered = false;
            ap.spec.vqual_prune_n = 0;
            ap.batch_quals = ptr::null_mut();
            if gt
                && crate::ile::safety::planned_expr_may_raise_after_impl(
                    crate::pg::required_node(&root.cast())?,
                    crate::pg::planner_node(&cl.cast()),
                    None,
                )?
            {
                ap.why = AGG_REFUSE_WHERE;
            } else {
                let inputs = ap.inputs();
                let base = inputs.base.ok_or_else(|| SiftError::invariant("missing fact relation"))?;
                let ord = crate::plan::unnest::plan::quals_in_order_inner(inputs.planner, base.baserestrictinfo())?;
                let (mut tx, mut rs) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                for (ri, clause) in ord {
                    let pc = ri.pseudoconstant();
                    if !pc && reloptkind == u64::from(RELOPT_BASEREL) && text_branches(base, clause)?.is_some() {
                        tx = crate::plan::host::pg::append(tx, ri.as_ptr().cast())?;
                    } else {
                        rs = crate::plan::host::pg::append(rs, ri.as_ptr().cast())?;
                    }
                }
                out[0] = 1;
                out[1] = (list_concat(tx.cast(), rs.cast())?) as usize as u64;
            }
        }
        914..=917 => ql_ext_tail(op, unsafe { &mut *p_ptr }, b, c, in_u64, in_i32, &mut out)?,
        _ => {}
    }
    Ok(out)
}
