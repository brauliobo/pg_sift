#![cfg(feature = "host-pg")]
use crate::abi::consts::INDEX_MAX_KEYS;
use crate::hooks::{sift_agg_forced, sift_agg_has_numeric_paths, sift_agg_spec_path_avgs};
use crate::ile::host_spec;
use crate::ile::safety::query_aggregates_raise;
use crate::ile::unique_key::{UniqueIndexKey, unique_index_on};
use crate::pg::{
    NodeOpt, borrow_node, node_ptr, opt_abi, planner_list, planner_node, planner_operator, required_node, tagged,
};
use crate::plan::abi::rewrite::{
    RELOPT_UPPER_REL, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PARAM as TAG_PARAM,
    REWRITE_TAG_RELABEL as TAG_RELABEL, REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_SUBPLAN as TAG_SUBPLAN,
    REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_PARAM_ROWS, SIFT_AGG_ROWS_ALL, TAG_COLLATE_EXPR,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, make_query_impl};
use crate::plan::bridge::pg::{
    bms_is_member, copy_node, copy_object, expr_type_mod_coll, lappend, lcons, list_copy_head, list_first, list_len,
    list_make1, list_make1_oid, list_make3, list_nth, list_ptrs, make_ands_explicit, make_int4_const, make_int8_const,
    make_null_test, make_opclause, pg_equal, run_pg, tag_of,
};
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::consts::F_COUNT_ANY;
use crate::plan::cte::leaf::node_list;
use crate::plan::fields::{Child, list_node, required, typed};
use crate::plan::host::client::read;
use crate::plan::host::pg::PathCandidate;
use crate::plan::host::pg::RelationPaths;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{rewrite as nodes, snapshot};
use crate::plan::join::pg::u64_p;
use crate::plan::pb::node_list as nodes_list;
use crate::plan::tail::order_paths::OwnedAggSpec;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID};
use sift_cost::plan_cost::{topk_limit_plus_offset, topk_path_force_skip};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::exec_group_topk::CSiftAggTopKItem;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;

fn limit_plus_offset(q: NodeOpt<'_>, max_k: i64, with_ties: bool) -> Result<u32, SiftError> {
    let f = nodes::query(tagged(q).and_then(PgRef::cast))[0];
    let q_query = typed::<pg_type::Query>(q);
    let limit_count = q_query.and_then(|v| Child::node_opt(v.limit_count()));
    let offset_count = q_query.and_then(|v| Child::node_opt(v.limit_offset()));
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    let (lim_p, off_p) = (limit_count.as_ptr(), offset_count.as_ptr());
    if b(12)
        || b(4)
        || (!with_ties && !b(18))
        || lim_p.is_null()
        || tag_of(planner_node(&lim_p)) != TAG_CONST
        || ((nodes::constant(planner_node(&lim_p))[2] >> 32) & 1) != 0
    {
        return Ok(0);
    }
    let limit = read::const_value(planner_node(&lim_p)) as i64;
    let mut offset = 0i64;
    if !off_p.is_null() {
        if tag_of(planner_node(&off_p)) != TAG_CONST || ((nodes::constant(planner_node(&off_p))[2] >> 32) & 1) != 0 {
            return Ok(0);
        }
        offset = read::const_value(planner_node(&off_p)) as i64;
    }
    Ok(topk_limit_plus_offset(limit, offset, max_k))
}
fn not_given_walk(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    let t = tag_of(typed(n));
    if t == TAG_PARAM {
        return Ok(nodes::parameter(typed(n))[0] != 0);
    }
    if t == TAG_VAR || t == TAG_SUBLINK || t == TAG_SUBPLAN {
        return Ok(true);
    }
    super::any_expr_kid(n, &mut not_given_walk)
}
fn given_count(n: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(n.is_none() || tag_of(typed(n)) == TAG_CONST || (!not_given_walk(n)? && throwing::volatile(n.as_ptr())? == 0))
}
pub(crate) fn rows_count_of_impl<'pg>(q: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let f = nodes::query(tagged(q).and_then(PgRef::cast))[0];
    let q_query = typed::<pg_type::Query>(q);
    let limit_count = q_query.and_then(|v| Child::node_opt(v.limit_count()));
    let offset_count = q_query.and_then(|v| Child::node_opt(v.limit_offset()));
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if !b(13) || b(12) || b(4) || !b(18) || limit_count.is_none() {
        return Ok(None);
    }
    let pair = pg_list_from([limit_count, offset_count])?;
    if !crate::ile::safety::node_has_extern_param_impl(typed(pair))?
        || !given_count(limit_count)?
        || !given_count(offset_count)?
    {
        return Ok(None);
    }
    Ok(pair)
}
pub(crate) fn topk_of_impl(q: NodeOpt<'_>) -> Result<u32, SiftError> {
    let f = nodes::query(tagged(q).and_then(PgRef::cast))[0];
    if ((f >> 13) & 1) == 0 || ((f >> 3) & 1) != 0 {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().topk_k as i64;
    let k = limit_plus_offset(q, lim, false)?;
    Ok(if k == 0 && !rows_count_of_impl(q)?.is_none() { SIFT_AGG_PARAM_ROWS } else { k })
}
pub(crate) fn rows_k_of_impl(q: NodeOpt<'_>) -> Result<u32, SiftError> {
    let f = nodes::query(tagged(q).and_then(PgRef::cast))[0];
    let k = if ((f >> 13) & 1) == 0 { 0 } else { limit_plus_offset(q, i64::from(SIFT_AGG_ROWS_ALL - 1), true)? };
    Ok(if k == 0 && !rows_count_of_impl(q)?.is_none() { SIFT_AGG_PARAM_ROWS } else { k })
}
pub fn limit_of_impl(q: NodeOpt<'_>) -> Result<u32, SiftError> {
    let f = nodes::query(tagged(q).and_then(PgRef::cast))[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    if b(13) || b(3) || !b(9) || b(10) || b(11) || b(5) || b(8) || b(17) || query_aggregates_raise(required(q)?)? {
        return Ok(0);
    }
    let lim = snapshot::expression_limits().lock_k as i64;
    limit_plus_offset(q, lim, false)
}
pub(crate) fn order_items_impl(
    q: NodeOpt<'_>,
    clauses: NodeOpt<'_>,
    scan_tlist: NodeOpt<'_>,
    sp: &mut CSiftAggSpec,
) -> Result<bool, SiftError> {
    let max_items = snapshot::expression_limits().topk_items as i32;
    if list_len(typed(clauses)) > max_items {
        return Ok(false);
    }
    let tl = read::query_target_list(typed(q)).cast::<c_void>();
    for sg in nodes_list(clauses).of::<sys::SortGroupClause>() {
        let expression = crate::plan::host::pg::sort_expression(sg.as_ptr().cast(), tl.cast())?;
        let e = planner_node::<sys::Node>(&expression);
        let arg = match tag_of(e) {
            TAG_COLLATE_EXPR => e.and_then(PgRef::cast::<sys::CollateExpr>).and_then(|x| x.arg()),
            TAG_RELABEL => e.and_then(PgRef::cast::<sys::RelabelType>).and_then(|x| x.arg()),
            _ => None,
        };
        let (ty, _, collid) = expr_type_mod_coll(opt_abi(e))?;
        let ce = match arg {
            Some(arg) if expr_type_mod_coll(opt_abi(Some(arg)))?.0 == ty => Some(arg.node()),
            _ => e,
        };
        let mut pos = -1i32;
        for (i, te) in nodes_list(scan_tlist).indexed::<sys::TargetEntry>() {
            if pg_equal(te.expr().map(|x| x.node()), ce)? {
                pos = i as i32;
                break;
            }
        }
        let sortop = sg.sortop();
        if pos < 0 || sortop == 0 {
            return Ok(false);
        }
        if pos < sp.keys.count() && crate::plan::node::datum::key_is_generic(sp, &sp.keys[pos as usize])? {
            return Ok(false);
        }
        let idx = sp.ntopk as usize;
        sp.topk_item[idx] = CSiftAggTopKItem { pos, sortop, collid, nulls_first: sg.nulls_first() };
        sp.ntopk += 1;
    }
    Ok(true)
}
pub fn topk_paths_impl(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    input_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
    output_rel: PgRef<'_, sift_pg_sys::pg::RelOptInfo>,
) -> Result<(), SiftError> {
    let parse = opt_abi(root.parse());
    let root = root.as_ptr().cast::<PgNode>();
    let k = topk_of_impl(parse)?;
    let target = nodes::upper_target(root, snapshot::planner_constants().ordered);
    let kind = input_rel.reloptkind().0;
    if k == 0 || target == 0 || kind != RELOPT_UPPER_REL {
        return Ok(());
    }
    let force = snapshot::planner_settings().flags & 2 != 0;
    let group_methods = snapshot::plan_methods().group;
    let inputs = RelationPaths::new(input_rel);
    let paths: Vec<_> = inputs.paths().of::<sys::CustomPath>().collect();
    let mut cheapest = f64::MAX;
    if force {
        for p in &paths {
            let tc = p.path().total_cost();
            if tc < cheapest {
                cheapest = tc;
            }
        }
    }
    let target_exprs = read::target_exprs(planner_node(&node_ptr(target))).cast::<c_void>();
    let sort_clause = crate::plan::fields::child!(parse, Query, sort_clause);
    let sort_pks = read::planner_sort_keys(planner_node(&root)).cast::<c_void>();
    let mut to_add = Vec::new();
    for cp in paths {
        let path = cp.as_ptr().cast::<PgNode>();
        let candidate = Some(cp.path());
        let p1 = nodes::path_cost(candidate);
        let tc = f64::from_bits(p1[2]);
        if topk_path_force_skip(force, tc, cheapest) {
            continue;
        }
        let p0 = nodes::path(candidate);
        let p2 = nodes::path_children(candidate);
        let pt_exprs = read::target_exprs(planner_node(&node_ptr(p0[2]))).cast::<c_void>();
        if node_ptr(p2[1]) != group_methods.cast()
            || !pg_equal(planner_node(&pt_exprs.cast()), planner_node(&target_exprs.cast()))?
        {
            continue;
        }
        let cpriv = node_list(opt_abi(cp.custom_private()));
        let Some(mut sp) = OwnedAggSpec::unpack(unsafe { PgListRef::from_raw(cpriv.get(0).as_ptr().cast()) })? else {
            continue;
        };
        let par_aware = ((p0[0] >> 16) & 1) != 0;
        // SAFETY: `sp` owns a live unpacked `CSiftAggSpec`.
        let (pavgs, hnum) = (sift_agg_spec_path_avgs(&sp), sift_agg_has_numeric_paths(Some(&sp)));
        if sp.sets.count() == 0
            && sp.topk == 0
            && sp.nord == 0
            && sp.parts.is_empty()
            && !par_aware
            && pavgs == 0
            && !hnum
            && order_items_impl(parse, sort_clause, cpriv.get(1), &mut sp)?
        {
            sp.topk = k;
            sp.topk_count = rows_count_of_impl(parse)?.as_ptr().cast();
            sp.having = cpriv.get(2).is_some();
            let top = catalog::copy_custom(path)?;
            // SAFETY: copy_custom returns a live path for this planner's ordered relation.
            let (base, target) =
                unsafe { (sift_pg_base::pg::planner::live(top)?, PgRef::from_raw(node_ptr(target).cast())) };
            set::path_parent(base, Some(output_rel), target);
            let rows_in = f64::from_bits(p1[0]);
            let clamped = f64::from_bits(catalog::clamp_rows(rows_in.to_bits())?);
            set::path_keys(base, crate::pg::planner_list(&sort_pks.cast()), clamped.min(f64::from(k)).to_bits());
            let new_tc = tc + sift_agg_forced(0.0001 * rows_in);
            sift_pg_base::pg::planner::set_costs(base, f64::from_bits(p1[1]), new_tc);
            let pk = host_spec::pack_spec(&*sp)?.as_ptr().cast();
            let priv_l = list_make3(pk, cpriv.get(1).as_ptr().cast(), cpriv.get(2).as_ptr().cast())?;
            set::custom_private(required_node(&top)?, crate::pg::planner_list(&priv_l));
            // SAFETY: only this batch owns the freshly copied path.
            to_add.push(unsafe { PathCandidate::new(top)? });
        }
        sp.free()?;
    }
    let mut lists = RelationPaths::new(output_rel);
    for top in to_add {
        top.publish(&mut lists)?;
    }
    Ok(())
}
fn constant_for(rel: NodeOpt<'_>, pk: NodeOpt<'_>, rti: u32) -> Result<bool, SiftError> {
    let ec = node_ptr(nodes::pathkey(typed(pk))[3]);
    let members = crate::plan::host::pg::equivalent_members(unsafe { PgRef::from_raw(ec) }, u64::from(rti) as i64)?;
    let subroot = read::relopt_subroot(typed(rel));
    let sub_tl = read::query_target_list(planner_node(&read::planner_parse(planner_node(&subroot.cast())).cast()))
        .cast::<c_void>();
    let sub_tl_len = list_len(planner_node(&sub_tl.cast()));
    for em in list_ptrs(members.cast()) {
        let e = nodes::member(planner_node(&em));
        let x = crate::plan::host::pg::ast_strip_relabel(node_ptr(e[0]));
        let xt = tag_of(planner_node(&x));
        if xt == TAG_CONST && bms_is_member(rti as i32, unsafe { PgSet::from_raw(crate::pg::u64_ptr(e[3])) })? {
            return Ok(true);
        }
        if xt == TAG_VAR {
            let v0 = nodes::var(planner_node(&x));
            let att = v0[1] as i64 as i32;
            if (v0[0] as u32) == rti && (v0[2] as u32) == 0 && att > 0 && att <= sub_tl_len {
                let te_e = read::tle_expr(planner_node(
                    &list_nth(planner_list(&sub_tl.cast()), att - 1).as_ptr().cast::<c_void>().cast(),
                ))
                .cast::<c_void>();
                if tag_of(planner_node(&crate::plan::host::pg::ast_strip_relabel(te_e.cast()))) == TAG_CONST {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}
fn make_zero_or_one(is_zero: u64, loc: i32) -> Result<u64, SiftError> {
    let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut())?;
    let ce = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
    set::when_results(required_node(&w)?, is_zero, make_int8_const(0)?);
    let node = required_node(&ce)?;
    set::case_type(node, u64::from(INT8OID), (loc as u32 as u64) << 32);
    set::case_args(node, crate::pg::planner_list(&list_make1(w)?));
    set::case_results(node, 0, make_int8_const(1)?);
    Ok(ce as usize as u64)
}
fn pg_hooks_ext(
    _op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    _in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (ap, bp, cp) = (node_ptr(a), node_ptr(b), node_ptr(c));
    match d {
        8 => {
            let eo = nodes::operator(planner_operator(&cp));
            let key = UniqueIndexKey {
                expr: planner_node(&bp),
                opno: eo[0] as u32,
                collid: (eo[2] >> 32) as u32,
                null_safe: false,
            };
            out[0] = u64::from(unique_index_on(a as u32, 1, 1, 0, &[key], PgListRef::NIL, INDEX_MAX_KEYS as i32)?);
        }
        9 => {
            let (cnt, eqc, ckey, prest, crest) = (
                in_u64[0],
                copy_node(unsafe { PgRef::from_raw(node_ptr(in_u64[1])) })?,
                unsafe { PgRef::from_raw(node_ptr(in_u64[2])) },
                unsafe { PgRef::from_raw(node_ptr(in_u64[3])) },
                unsafe { PgRef::from_raw(node_ptr(in_u64[4])) },
            );
            let e_args = (read::op_args((eqc).as_ptr())).cast::<c_void>();
            let l = crate::plan::host::pg::ast_strip_relabel(list_first(planner_list(&e_args.cast())).as_ptr().cast());
            let r = crate::plan::host::pg::ast_strip_relabel(list_nth(planner_list(&e_args.cast()), 1).as_ptr().cast());
            let l_lvl = 1u64.wrapping_sub(nodes::var(planner_node(&l))[2] & 0xFFFF_FFFF);
            let r_lvl = 1u64.wrapping_sub(nodes::var(planner_node(&r))[2] & 0xFFFF_FFFF);
            set::var_level(required_node(&l)?, l_lvl, read::var_location(planner_node(&l)));
            set::var_level(required_node(&r)?, r_lvl, read::var_location(planner_node(&r)));
            let parent = required_node::<sys::Query>(&ap)?;
            let can_set_tag = u64::from(parent.can_set_tag());
            let mut targets = PgListRef::NIL;
            crate::plan::bridge::pg::tlist_add(&mut targets, make_int4_const(1)?, None, false)?;
            let parents = make_query_impl(
                nodes_list(copy_node(list_node(parent.rtable()))?),
                copy_object(list_node(parent.rteperminfos()))?,
                copy_node(parent.jointree().and_then(|j| list_node(j.fromlist())))?,
                make_ands_explicit(lcons(eqc, copy_object(prest)?)?)?,
                targets,
            )?;
            set::can_set_tag(parents, can_set_tag);
            let esl = (crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?) as usize as u64;
            set::sublink_type(esl, 0);
            set::sublink_body(
                crate::pg::required_node(&crate::pg::node_ptr(esl))?,
                crate::pg::planner_node(&parents.as_ptr().cast()),
                None,
            );
            set::sublink_location(esl, (-1i64) as u64);
            let cd = crate::plan::host::pg::make_or_copy(20, ptr::null_mut())?;
            let mut args = PgListRef::NIL;
            let arg = crate::plan::bridge::pg::tlist_add(&mut args, copy_object(ckey)?, None, false)?;
            let ctype = required::<sys::Var>(ckey)?.vartype();
            let distinct = add_sort_clause_impl(arg, args, true)?;
            let agg = required_node(&cd)?;
            set::agg_function(agg, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            set::agg_types(agg, list_make1_oid(ctype)?, list_make1(node_ptr(distinct))? as usize as u64);
            set::agg_args(agg, crate::pg::planner_list(&args.as_ptr().cast()));
            set::agg_location(agg, 0, (-1i64) as u64);
            set::agg_numbers(agg, (-1i64) as u64, (-1i64) as u64);
            let source = required_node::<sys::Query>(&bp)?;
            let cnt_entry = required::<sys::TargetEntry>(unsafe { borrow_node(node_ptr(cnt)) })?;
            let mut targets = PgListRef::NIL;
            crate::plan::bridge::pg::tlist_add(
                &mut targets,
                cd as usize as u64,
                cnt_entry.resname().node_opt(),
                false,
            )?;
            let keys = make_query_impl(
                nodes_list(copy_node(list_node(source.rtable()))?),
                copy_object(list_node(source.rteperminfos()))?,
                copy_node(source.jointree().and_then(|j| list_node(j.fromlist())))?,
                make_ands_explicit(lappend(nodes_list(copy_node(crest)?), esl)?)?,
                targets,
            )?;
            set::can_set_tag(keys, can_set_tag);
            set::has_aggs(keys, 1);
            set::has_sublinks(keys, 1);
            if c != 0 {
                let minus = crate::plan::host::pg::lookup_operator(
                    u64::from(INT8OID),
                    u64::from(INT8OID),
                    u64::from(1 != 0),
                    b"-\0".as_ptr().cast_mut().cast(),
                )? as u32;
                let xsl = (crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?) as usize as u64;
                set::sublink_type(xsl, 3);
                set::sublink_body(
                    crate::pg::required_node(&crate::pg::node_ptr(xsl))?,
                    crate::pg::planner_node(&keys.as_ptr().cast()),
                    None,
                );
                set::sublink_location(xsl, (-1i64) as u64);
                let ne = make_opclause(minus, INT8OID, crate::pg::p2u(cnt_entry.expr().as_ptr()), xsl, 0)?;
                set::operator_function(ne, catalog::operator_info(u64::from(minus))?[0]);
                set::target_expr(cnt_entry, ne);
                set::query_quals(parent, make_ands_explicit(prest)?);
            } else {
                set::statement(
                    keys,
                    parent.query_id() as u64,
                    u64::from(parent.stmt_location() as u32) | ((parent.stmt_len() as u64) << 32),
                );
                set::replace_query(parent, crate::pg::required_node(&keys.as_ptr().cast())?);
            }
            out[0] = 1;
        }
        10 => {
            let gd = u64::from(required_node::<sys::Query>(&ap)?.group_distinct());
            let gs = read::query_grouping_sets(planner_node(&ap)).cast::<c_void>();
            out[0] = (crate::plan::host::pg::group_sets(gs.cast(), gd, 256)?) as usize as u64;
        }
        11 => {
            let a0 = nodes::aggregate(planner_node(&ap));
            let loc = nodes::aggregate_position(planner_node(&ap))[1] as i64 as i32;
            let expr = opt_abi(planner_node::<sys::Node>(&bp));
            let gt = expr_type_mod_coll(expr)?.0;
            let is_row = catalog::type_base(u64::from(gt))?.3 != 0;
            if a0[3] == 0 && !is_row {
                let nt = make_null_test(copy_object(expr)?, false, loc)?;
                out[0] = make_zero_or_one(nt, loc)?;
            } else {
                let cnt = copy_node(opt_abi(planner_node::<sys::Aggref>(&ap)))?;
                set::agg_types(required(cnt)?, nodes::aggregate_options(typed(cnt))[0], 0);
                let agg = required::<sys::Aggref>(cnt)?;
                let te = required::<sys::TargetEntry>(opt_abi(agg.args().get(0)))?;
                crate::plan::fields::write_fields!(te, ressortgroupref = 0);
                set::agg_numbers(required(cnt)?, (-1i64) as u64, (-1i64) as u64);
                let iz = crate::plan::bridge::pg::make_named_binop(
                    false,
                    b"=\0",
                    INT8OID,
                    INT8OID,
                    BOOLOID,
                    crate::plan::join::pg::u64_p((cnt).as_ptr()),
                    make_int8_const(0)?,
                )?;
                out[0] = make_zero_or_one(iz, loc)?;
            }
        }
        _ => {}
    }
    Ok(out)
}
pub unsafe fn sift_agg_rows_count_of(q: NodeOpt<'_>) -> NodeOpt<'_> {
    unsafe { run_pg(None, || rows_count_of_impl(q)) }
}
pub unsafe fn sift_agg_topk_of(q: NodeOpt<'_>) -> u32 {
    unsafe { run_pg(0, || topk_of_impl(q)) }
}
pub unsafe extern "C" fn sift_agg_limit_of(q: *mut c_void) -> u32 {
    unsafe { run_pg(0, || limit_of_impl(PgRef::from_raw(q.cast()))) }
}
pub unsafe fn sift_agg_topk_items(
    q: Option<PgRef<'_, sys::Query>>,
    scan_tlist: PgListRef<'_, sys::TargetEntry>,
    s: &mut CSiftAggSpec,
) -> bool {
    unsafe {
        run_pg(false, || {
            let sc = read::query_sort_clause(q);
            order_items_impl(opt_abi(q), borrow_node(sc), borrow_node(scan_tlist.as_ptr()), s)
        })
    }
}
pub fn sift_agg_subquery_ordered(root: PgRef<'_, sys::PlannerInfo>, rel: PgRef<'_, sys::RelOptInfo>, rti: u32) {
    let qpks = root.query_pathkeys();
    if qpks.is_empty() || rel.subroot().is_none() {
        return;
    }
    unsafe {
        run_pg((), || {
            let mut pending = Vec::new();
            let mut lists = RelationPaths::new(rel);
            for scan in lists.paths().of::<sys::SubqueryScanPath>() {
                let Some(mut child) = scan.subpath() else { continue };
                if let Some(projection) = child.cast::<sys::ProjectionPath>() {
                    let Some(inner) = projection.subpath() else { continue };
                    child = inner;
                }
                let Some(custom) = child.cast::<sys::CustomPath>() else { continue };
                let keys = scan.path().pathkeys();
                if custom.methods().cast_mut().cast::<PgNode>() != snapshot::plan_methods().group.cast()
                    || keys.is_empty()
                {
                    continue;
                }
                let (mut own, mut n) = (0, 0);
                for key in qpks.iter().flatten() {
                    if keys.get(own) == Some(key) {
                        own += 1;
                    } else if !constant_for(opt_abi(Some(rel)), opt_abi(Some(key)), rti)? {
                        break;
                    }
                    n += 1;
                }
                if own == keys.len() && n > own {
                    let copy = crate::plan::host::pg::make_or_copy(24, scan.as_ptr().cast())?;
                    set::path_keys(
                        sift_pg_base::pg::planner::live(copy)?,
                        crate::pg::planner_list(
                            &(list_copy_head(PgRef::from_raw(qpks.as_ptr().cast()), n as i32)?).as_ptr(),
                        ),
                        0,
                    );
                    pending.push(PathCandidate::new(copy)?);
                }
            }
            for path in pending {
                path.publish(&mut lists)?;
            }
            Ok(())
        });
    }
}
pub fn sift_agg_invert_parents(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&pg_hooks_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(35, &host, &[u64_p(q.as_ptr())], &mut out)?;
    Ok(out[0] != 0)
}
pub fn sift_agg_distinct_key_presence(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&pg_hooks_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(36, &host, &[u64_p(q.as_ptr())], &mut out)?;
    Ok(out[0] != 0)
}

use sift_pg_sys::pg as pg_type;
