#![cfg(feature = "host-pg")]
use super::leaf::node_list;
use crate::pg::borrow_node;
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_node, planner_operator, required_node};
use crate::plan::bridge::pg_ast::{node_kind, pg_contain_volatile, pg_equal};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::leaf::{
    NK_BOOL, NK_BOOLTEST, NK_FUNC, NK_GF, NK_NULLTEST, NK_OP, NK_PHV, NK_QUERY, NK_RELABEL, NK_SAOP, NK_SUBLINK,
    NK_VAR, PG_BOOL_AND, PG_BOOL_OR, PG_BTEST_IS_FALSE, PG_BTEST_IS_TRUE, PG_CMD_SELECT, PG_GSET_EMPTY, PG_GSET_SETS,
    PG_GSET_SIMPLE, PG_NTEST_IS_NOT_NULL, PG_RTE_GROUP, PG_SL_ANY, node_tags, p_bms_member,
};
use crate::plan::cte::tree::{WalkCtrl, borrowed_children, postagg_raises};
use crate::plan::fields::{child, field, list_node, required, set_fields, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_plan_ir::gsets_driver::{GsetHost, GsetHostExpr};
use sift_plan_ir::gsets_prune::{GsetBoolOp, GsetTargetIr};
use sift_plan_ir::pg_ast::{PG_NODE_LIST, PG_NODE_VAR};
fn window_clauses_volatile(q: PgRef<'_, PgNode>) -> Result<bool, SiftError> {
    for wc in node_list(child!(Some(q), Query, window_clause)).iter() {
        let node = required::<sys::WindowClause>(wc)?;
        if pg_contain_volatile(opt_abi(node.start_offset()))? || pg_contain_volatile(opt_abi(node.end_offset()))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rtable_has_lateral(q: PgRef<'_, PgNode>) -> bool {
    typed::<sys::Query>(Some(q)).is_some_and(|q| q.rtable().of::<sys::RangeTblEntry>().any(|r| r.lateral()))
}
pub fn window_isolates_key_rs(
    q: Option<PgRef<'_, PgNode>>,
    tref: u32,
    key_ungrouped: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    let Some(q) = q else { return Ok(false) };
    let query = required::<sys::Query>(Some(q))?;
    let wcs = node_list(list_node(query.window_clause()));
    if wcs.is_empty() {
        return Ok(false);
    }
    let tlist = list_node(query.target_list());
    for wc in wcs.iter() {
        let parts = node_list(child!(wc, WindowClause, partition_clause));
        if parts.is_empty() {
            return Ok(false);
        }
        let mut matched = false;
        for sgc in parts.iter() {
            if field!(sgc, SortGroupClause, tle_sort_group_ref) as u32 == tref {
                matched = true;
                break;
            }
            let ex = expressions::sort_expression(sgc, tlist)?;
            let ug = checks::ungroup_expr(Some(q), ex)?;
            if pg_equal(ug, key_ungrouped)? {
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
fn grouping_func_walk(node: Option<PgRef<'_, PgNode>>, depth: i32) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    pg::ast_check_stack()?;
    if expressions::const_list(Some(node))? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(Some(node));
    if k == NK_GF {
        return Ok(required_node::<sys::GroupingFunc>(&node.as_ptr())?.agglevelsup() as i32 == depth);
    }
    let kids = borrowed_children(node, k == NK_QUERY, 0)?;
    let nd = if k == NK_QUERY { depth + 1 } else { depth };
    for c in kids {
        if grouping_func_walk(Some(c), nd)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn strip_nulling(nr: NodeOpt<'_>, group_rti: i32) -> Result<NodeOpt<'_>, SiftError> {
    if p_bms_member(nr, group_rti) {
        expressions::bitmap_delete(expressions::bitmap_copy(nr)?, group_rti as u64)
    } else {
        Ok(nr)
    }
}
fn strip_group_nulling_walk(node: Option<PgRef<'_, PgNode>>, group_rti: i32, depth: i32) -> Result<(), SiftError> {
    let Some(node) = node else { return Ok(()) };
    crate::plan::cte::tree::walk_with_depth(Some(node), depth, 0, &mut |current, d| {
        let n = current.as_ptr();
        let (_, k, _) = node_tags(Some(current));
        if k == NK_VAR {
            if required_node::<sys::Var>(&n)?.varlevelsup() as i32 == d {
                let nr = strip_nulling(child!(Some(current), Var, varnullingrels), group_rti)?;
                set_fields!(n, Var, varnullingrels = nr.as_ptr().cast());
            }
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_PHV {
            if required_node::<sys::PlaceHolderVar>(&n)?.phlevelsup() as i32 == d {
                let nr = strip_nulling(child!(Some(current), PlaceHolderVar, phnullingrels), group_rti)?;
                set_fields!(n, PlaceHolderVar, phnullingrels = nr.as_ptr().cast());
            }
            strip_group_nulling_walk(child!(Some(current), PlaceHolderVar, phexpr), group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl GsetHost for PlannerTree<'_> {
    fn expanded_sets(&self, sets: Self::List) -> Vec<Vec<u32>> {
        sets.iter()
            .map(|item| {
                let refs = item.map_or(PgIntList::NIL, |n| unsafe { PgIntList::from_raw(n.as_ptr().cast()) });
                refs.iter().map(|id| id as u32).collect()
            })
            .collect()
    }

    fn query_props(
        &mut self,
        q: Self::Node,
        want_quals_pass: bool,
        want_prune: bool,
    ) -> Result<(bool, bool, bool), SiftError> {
        let p = q.as_ptr();
        let query = required_node::<sys::Query>(&p)?;
        let tl = list_node(query.target_list());
        let (mut qs, mut ps, mut pe) = (false, false, false);
        let jt = opt_abi(query.jointree());
        if want_quals_pass
            && !rtable_has_lateral(q)
            && (jt.is_none() || (!pg_contain_volatile(jt)? && checks::query_qual_raises(Some(q), jt)? == 0))
        {
            qs = true;

            if query.limit_count().is_none()
                && query.limit_offset().is_none()
                && query.row_marks().is_empty()
                && !query.has_modifying_cte()
                && !query.has_target_srfs()
                && !query.has_aggs()
                && query.group_clause().is_empty()
                && query.grouping_sets().is_empty()
                && query.having_qual().is_none()
                && query.distinct_clause().is_empty()
                && !query.has_distinct_on()
                && !pg_contain_volatile(tl)?
                && !(query.has_window_funcs() && window_clauses_volatile(q)?)
                && checks::sorts_raise(Some(q))? == 0
            {
                let stripped = checks::strip_arithmetic(Some(q), tl)?;
                ps = checks::query_expr_raises(Some(q), stripped)? == 0;
            }
        }
        if want_prune
            && query.command_type().0 as u64 == PG_CMD_SELECT
            && query.set_operations().is_none()
            && query.limit_count().is_none()
            && query.limit_offset().is_none()
            && query.row_marks().is_empty()
            && !query.has_modifying_cte()
            && !query.has_target_srfs()
            && query.distinct_clause().is_empty()
            && !query.has_distinct_on()
            && checks::having_safe(Some(q))? != 0
            && !pg_contain_volatile(tl)?
            && !(query.has_window_funcs() && window_clauses_volatile(q)?)
            && checks::sorts_raise(Some(q))? == 0
        {
            let chk_copy = expressions::shallow_query(Some(q))?;
            let chk = chk_copy.as_ptr();
            set_fields!(
                chk,
                Query,
                targetList = checks::strip_arithmetic(Some(q), tl)?.as_ptr().cast(),
                havingQual = expressions::copy_node(opt_abi(query.having_qual()))?.as_ptr().cast(),
            );
            pe = !postagg_raises(Some(chk_copy), false, false, true)?;
            pg::free(chk)?;
        }
        Ok((qs, ps, pe))
    }
    fn expr_step(&mut self, n: Self::Node) -> Result<GsetHostExpr<Self::Node, Self::List>, SiftError> {
        let p = n.as_ptr();
        match node_kind(Some(n)) {
            PG_NODE_VAR => {
                let v = crate::plan::bridge::pg_ast::var_snapshot(n);
                return Ok(if v.levelsup == 0 && v.varattno > 0 {
                    GsetHostExpr::Var { rti: v.varno, attno: v.varattno }
                } else {
                    GsetHostExpr::Opaque
                });
            }
            PG_NODE_LIST => {
                return Ok(GsetHostExpr::BoolOp { op: GsetBoolOp::And, args_list: node_list(Some(n)) });
            }
            _ => {}
        }
        let (_, k, _) = node_tags(unsafe { borrow_node(p) });

        let node = planner_node::<sys::NullTest>(&p);
        let link = planner_node::<sys::SubLink>(&p);
        Ok(match k {
            NK_RELABEL => GsetHostExpr::Relabel(child!(Some(n), RelabelType, arg)),
            NK_OP | NK_FUNC => {
                let is_op = k == NK_OP;
                let fid = if is_op {
                    let f = planner_operator(&p).map_or(0, |v| v.opfuncid() as u64);
                    if f != 0 { f } else { expressions::operator_function(read::op_no(p))? }
                } else {
                    read::func_id(planner_node(&p))
                };
                if fid != 0 && (cte::procedure_flags(fid)? & 1) != 0 {
                    GsetHostExpr::StrictCall(if is_op {
                        node_list(
                            crate::pg::tagged(Some(n))
                                .and_then(|n| n.operator())
                                .map(|(_, op)| op)
                                .and_then(|v| list_node(v.args())),
                        )
                    } else {
                        node_list(child!(Some(n), FuncExpr, args))
                    })
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_NULLTEST if !node.is_some_and(|v| v.argisrow()) => GsetHostExpr::NullTest {
                is_not_null: node.map_or(0, |v| v.nulltesttype().0 as u64) == PG_NTEST_IS_NOT_NULL,
                arg: child!(Some(n), NullTest, arg),
            },
            NK_BOOL => {
                let op = match required_node::<sys::BoolExpr>(&p)?.boolop().0 as u64 {
                    PG_BOOL_AND => GsetBoolOp::And,
                    PG_BOOL_OR => GsetBoolOp::Or,
                    _ => GsetBoolOp::Not,
                };
                GsetHostExpr::BoolOp { op, args_list: node_list(child!(Some(n), BoolExpr, args)) }
            }
            NK_BOOLTEST => {
                let bt = required_node::<sys::BooleanTest>(&p)?.booltesttype().0 as u64;
                if bt == PG_BTEST_IS_TRUE || bt == PG_BTEST_IS_FALSE {
                    GsetHostExpr::BoolTestTrueFalse(child!(Some(n), BooleanTest, arg))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SAOP => {
                let args = node_list(child!(Some(n), ScalarArrayOpExpr, args));
                let node = planner_node::<sys::ScalarArrayOpExpr>(&p);
                let mut fid = node.map_or(0, |v| v.opfuncid() as u64);
                if fid == 0 {
                    fid = expressions::operator_function(required_node::<sys::ScalarArrayOpExpr>(&p)?.opno() as u64)?;
                }
                if node.is_some_and(|v| v.use_or())
                    && args.len() == 2
                    && fid != 0
                    && (cte::procedure_flags(fid)? & 1) != 0
                {
                    GsetHostExpr::SaopAnyStrict(args.get(0))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SUBLINK
                if link.map_or(0, |v| v.sub_link_type().0 as u64) == PG_SL_ANY
                    && link.is_some_and(|v| v.testexpr().is_some()) =>
            {
                GsetHostExpr::SubLinkAny(child!(Some(n), SubLink, testexpr))
            }
            _ => GsetHostExpr::Opaque,
        })
    }
    fn target_info(
        &mut self,
        q: Self::Node,
        te: Self::Node,
        want_plain: bool,
        want_group: bool,
    ) -> Result<GsetTargetIr, SiftError> {
        let p = q.as_ptr();
        let t = te.as_ptr();
        let resno = read::tle_resno(planner_node(&t)) as i16;
        let resjunk = read::tle_resjunk(planner_node(&t)) != 0;
        let mut out = GsetTargetIr { resno, resjunk, plain_var_rti: 0, plain_var_attno: 0, group_ref: 0 };
        if resjunk {
            return Ok(out);
        }
        let expr = child!(Some(te), TargetEntry, expr);
        if want_plain {
            let v = node_ptr(checks::plain_var(planner_node(&expr.as_ptr().cast()))?);
            if !v.is_null() {
                let att = read::var_attno(v) as i16;
                if att > 0 {
                    out.plain_var_rti = read::var_no(v) as u32;
                    out.plain_var_attno = att;
                }
            }
        }
        if want_group {
            let sgref = required_node::<sys::TargetEntry>(&t)?.ressortgroupref() as u32;
            let ku = checks::ungroup_expr(Some(q), expr)?;
            let query = required::<sys::Query>(Some(q))?;
            let tl = list_node(query.target_list());
            let mut mref = 0u32;
            for sgc in node_list(list_node(query.group_clause())).iter() {
                let r = field!(sgc, SortGroupClause, tle_sort_group_ref) as u32;
                if (sgref != 0 && r == sgref)
                    || pg_equal(ku, checks::ungroup_expr(Some(q), expressions::sort_expression(sgc, tl)?)?)?
                {
                    mref = r;
                    break;
                }
            }
            if mref != 0
                && (!planner_node::<sys::Query>(&p).is_some_and(|v| v.has_window_funcs())
                    || window_isolates_key_rs(Some(q), mref, ku)?)
            {
                out.group_ref = mref;
            }
        }
        Ok(out)
    }
    fn window_plain_var(&mut self, q: Self::Node, sgc: Self::Node) -> Result<(u32, i16), SiftError> {
        let ex =
            expressions::sort_expression(Some(sgc), child!(Some(q), Query, target_list))?.as_ptr().cast::<PgNode>();
        let v = node_ptr(checks::plain_var(planner_node(&ex.cast()))?);
        if !v.is_null() {
            let att = read::var_attno(v) as i16;
            if att > 0 {
                return Ok((read::var_no(v) as u32, att));
            }
        }
        Ok((0, 0))
    }
    fn asks_grouping(&mut self, q: Self::Node) -> Result<bool, SiftError> {
        let kids = borrowed_children(q, true, 0)?;
        for c in kids {
            if grouping_func_walk(Some(c), 0)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn expand_sets(&mut self, q: Self::Node, max_sets: i32) -> Result<Self::List, SiftError> {
        let sets = expressions::group_sets(Some(q), max_sets as i64 as u64)?;
        Ok(node_list(sets))
    }
    fn clear_plain_gsets(&mut self, q: Self::Node) -> Result<(), SiftError> {
        let query = crate::plan::fields::required::<sys::Query>(Some(q))?;
        crate::plan::fields::write_fields!(query, groupingSets = core::ptr::null_mut(), groupDistinct = false);
        if crate::plan::fields::has_group_rte(query) {
            for (idx, rte) in crate::plan::cte::leaf::node_list(crate::plan::fields::list_node(query.rtable()))
                .iter()
                .map(PgRefOpt::as_ptr)
                .enumerate()
            {
                if read::rte_kind(planner_node(&rte)) == PG_RTE_GROUP {
                    let group_rti = (idx + 1) as i32;
                    for c in borrowed_children(q, true, 0)? {
                        strip_group_nulling_walk(Some(c), group_rti, 0)?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    fn apply_kept_sets(&mut self, q: Self::Node, sets_list: Self::List, kept_indices: &[u32]) -> Result<(), SiftError> {
        let mut out = None;
        for &idx in kept_indices {
            let set = sets_list.get(idx as usize);
            let kind = if set.is_none() { PG_GSET_EMPTY } else { PG_GSET_SIMPLE };
            let gs = expressions::grouping_set(kind, expressions::copy_list(set)?)?;
            out = expressions::append(out, gs)?;
        }
        if kept_indices.len() != 1 {
            out = expressions::append(None, expressions::grouping_set(PG_GSET_SETS, out)?)?;
        }
        let query = crate::plan::fields::required::<sys::Query>(Some(q))?;
        crate::plan::fields::write_fields!(query, groupingSets = out.as_ptr().cast(), groupDistinct = false);
        Ok(())
    }
}
