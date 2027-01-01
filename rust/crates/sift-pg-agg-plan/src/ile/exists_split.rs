use super::key_rels::{Clause, Expr, Rel, Root, clauses};
use super::native;
use super::safety::{node_may_raise_impl, node_quiet_impl};
use crate::ile::pg::{MutAction, TAG_SUBPLAN, node_tag, nodes_equal, tree_mutate, u64_ptr};
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::star::star_preserves_dim;
use crate::plan::qual::filter::guarded_qual_impl;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_ht::exists_driver::{ex_run_extend, main_dims_unique};
use sift_ht::exists_plan::ex_star_preserves_dim;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    planner, tree,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::{Node, pg};
pub(crate) const SAGG_TEST_ROW_FILTER: u32 = 0;
const SAGG_TEST_AGG_FILTER: u32 = 1;
const SAGG_TEST_BOOL_EXPR: u32 = 2;
use super::exists_plan::*;

fn test_plan(mut node: PgRef<'_, Node>) -> Option<PgRef<'_, pg::SubPlan>> {
    if let Some(test) = node.cast::<pg::BooleanTest>()
        && test.booltesttype() == pg::BoolTestType::IS_TRUE
    {
        node = test.arg()?;
    }
    if let Some(neg) = node.cast::<pg::BoolExpr>()
        && neg.boolop() == pg::BoolExprType::NOT_EXPR
    {
        node = neg.args().get(0)?;
    }
    exists_plan(node)
}
fn guarded<'a>(root: Root<'a>, sh: &CSiftAggJoinShape, ri: Clause<'a>) -> Result<Expr<'a>, SiftError> {
    Ok(crate::pg::tagged(guarded_qual_impl(Some(root), unsafe { PgRef::from_raw(sh.fact.cast()) }, Some(ri))?))
}
pub(crate) fn exists_test_subplan_impl<'a>(
    root: Root<'a>,
    sh: &CSiftAggJoinShape,
    ri: Clause<'a>,
) -> Result<Option<PgRef<'a, pg::SubPlan>>, SiftError> {
    let expr = guarded(root, sh, ri)?;
    Ok(if ri.outer_relids().is_empty() { expr.and_then(test_plan) } else { expr.and_then(exists_plan) })
}
fn extend(
    root: Root<'_>,
    sh: &mut CSiftAggJoinShape,
    ri: Option<Clause<'_>>,
    sp: PgRef<'_, pg::SubPlan>,
    mode: Option<u32>,
) -> Result<bool, SiftError> {
    let mut host = IleExHost {
        root,
        sub: None,
        sh,
        ri,
        sp,
        mode: mode.unwrap_or_default(),
        td: ptr::null_mut(),
        map: Vec::new(),
        outer_resid_len: 0,
    };
    ex_run_extend(&mut host, mode.is_some())
}
pub(crate) fn run_test_dim(root: Root<'_>, sh: &mut CSiftAggJoinShape, ri: Clause<'_>) -> Result<bool, SiftError> {
    let Some(plan) = exists_test_subplan_impl(root, sh, ri)? else { return Ok(false) };
    apply_test(root, sh, Some(ri), plan, SAGG_TEST_ROW_FILTER)
}
fn apply_test(
    root: Root<'_>,
    sh: &mut CSiftAggJoinShape,
    ri: Option<Clause<'_>>,
    plan: PgRef<'_, pg::SubPlan>,
    mode: u32,
) -> Result<bool, SiftError> {
    let mut trial = *sh;
    let ok = extend(root, &mut trial, ri, plan, Some(mode))?;
    if ok {
        *sh = trial;
    }
    Ok(ok)
}
pub(crate) fn exists_test_dim_of_impl<'a>(
    tests: PgListRef<'a, CSiftAggExistsTestDim>,
    clause: Clause<'_>,
) -> Option<PgRef<'a, CSiftAggExistsTestDim>> {
    tests.iter().flatten().find(|td| unsafe { ptr::eq((*td.as_ptr()).ri, clause.as_ptr()) })
}
fn closing_dimension(shape: &CSiftAggJoinShape) -> i32 {
    let main = if shape.semi || !shape.test_dims.is_null() { shape.nmain } else { shape.nd };
    let keeps = |dim: &CSiftAggJoinDim| dim.closing && star_preserves_dim(dim.mode);
    shape.dim[..main.max(0) as usize].iter().rposition(keeps).map_or(-1, |at| at as i32)
}
pub(crate) fn test_dim_of_sp_impl<'a>(
    tests: PgListRef<'a, CSiftAggExistsTestDim>,
    plan: PgRef<'_, pg::SubPlan>,
) -> Option<PgRef<'a, CSiftAggExistsTestDim>> {
    tests.iter().flatten().find(|td| unsafe { ptr::eq((*td.as_ptr()).sp, plan.as_ptr()) })
}
fn contains_exists(expr: Expr<'_>) -> Result<bool, SiftError> {
    tree::finds(expr, false, &mut |node| Ok(exists_plan(node).map(|_| true)))
}
fn target_exprs(rel: Option<Rel<'_>>) -> Expr<'_> {
    rel?.reltarget()?.exprs().node()
}
/// # Safety
/// `rel` and `out` are relations of the planner, `extra` is its grouping data.
pub unsafe fn sift_agg_exists_in_stmt(
    rel: PgRef<'_, Node>,
    out: Option<PgRef<'_, Node>>,
    extra: Option<PgRef<'_, Node>>,
) -> Result<bool, SiftError> {
    // SAFETY: both relation inputs belong to the planner invocation.
    let (rel, out) = unsafe {
        let out = out.and_then(|out| PgRef::from_raw(out.as_ptr().cast()));
        (planner::live::<pg::RelOptInfo, _>(rel.as_ptr())?, out)
    };
    if clauses(rel.baserestrictinfo()).any(|ri| ri.clause().and_then(exists_plan).is_some())
        || contains_exists(target_exprs(out))?
    {
        return Ok(true);
    }
    let Some(extra) = extra else { return Ok(false) };
    let having = native::having_ptr(extra.as_ptr().cast())?;
    // SAFETY: the HAVING clause belongs to the grouping planner.
    contains_exists(unsafe { PgRef::from_raw(having.cast()) })
}
fn collect_clause_filter_dims(
    root: Root<'_>,
    sh: &mut CSiftAggJoinShape,
    mode: u32,
    node: PgRef<'_, Node>,
) -> Result<(), SiftError> {
    if let Some(args) = sift_pg_base::pg::exprs::and_args(node) {
        for item in args.iter().flatten() {
            collect_disjunction(root, sh, mode, item)?;
        }
        Ok(())
    } else {
        collect_disjunction(root, sh, mode, node)
    }
}
fn collect_disjunction(
    root: Root<'_>,
    sh: &mut CSiftAggJoinShape,
    mode: u32,
    node: PgRef<'_, Node>,
) -> Result<(), SiftError> {
    if let Some(or) = node.cast::<pg::BoolExpr>().filter(|b| b.boolop() == pg::BoolExprType::OR_EXPR) {
        for item in or.args().iter().flatten() {
            collect_clause_filter_dims(root, sh, mode, item)?;
        }
    } else if let Some(plan) = test_plan(node)
        && test_dim_of_sp_impl(unsafe { PgListRef::from_raw(sh.test_dims.cast()) }, plan).is_none()
    {
        apply_test(root, sh, None, plan, mode)?;
    }
    Ok(())
}
fn filter_dim_walk(root: Root<'_>, sh: &mut CSiftAggJoinShape, expr: Expr<'_>) -> Result<(), SiftError> {
    tree::finds(expr, false, &mut |node| {
        if let Some(agg) = node.cast::<pg::Aggref>() {
            if let Some(filter) = agg.aggfilter() {
                collect_clause_filter_dims(root, sh, SAGG_TEST_AGG_FILTER, filter)?;
            }
            filter_dim_walk(root, sh, agg.args().node())?;
            return Ok(Some(false));
        }
        if let Some(case) = node.cast::<pg::CaseExpr>() {
            for arm in case.args().of::<pg::CaseWhen>() {
                if let Some(cond) = arm.expr() {
                    collect_clause_filter_dims(root, sh, SAGG_TEST_BOOL_EXPR, cond)?;
                }
            }
        }
        Ok(None)
    })?;
    Ok(())
}
pub(crate) fn exists_collect_filter_dims_impl(
    root: Root<'_>,
    out: Rel<'_>,
    extra: Expr<'_>,
    sh: &mut CSiftAggJoinShape,
) -> Result<(), SiftError> {
    if sh.semi {
        return Ok(());
    }
    filter_dim_walk(root, sh, target_exprs(Some(out)))?;
    if let Some(extra) = extra {
        let having = native::having_ptr(extra.as_ptr().cast())?;
        // SAFETY: the HAVING clause belongs to the grouping planner.
        filter_dim_walk(root, sh, unsafe { PgRef::from_raw(having.cast()) })?;
    }
    Ok(())
}
pub(crate) fn exists_main_unique_impl(root: Root<'_>, sh: &CSiftAggJoinShape) -> Result<bool, SiftError> {
    Ok(!sh.semi || main_dims_unique(main_dims_meta(root, sh)?))
}
struct Split<'a> {
    root: Root<'a>,
    fact: PgSet<'a>,
    sp: PgRef<'a, pg::SubPlan>,
    inner: Option<PgRef<'a, Node>>,
}
impl<'a> Split<'a> {
    fn substitute(&self, node: PgRef<'a, Node>) -> Result<PgRef<'a, Node>, SiftError> {
        subst_subplan(node, self.sp, &[])?.ok_or_else(|| SiftError::invariant("missing substituted EXISTS expression"))
    }
    fn uses_fact_only(&self, expr: PgRef<'_, Node>) -> Result<bool, SiftError> {
        Ok(planner::varnos(Some(self.root), expr)?.iter().all(|id| self.fact.contains(id)))
    }
    fn rejects(&mut self, node: PgRef<'a, Node>) -> Result<bool, SiftError> {
        if let Some(case) = node.cast::<pg::CaseExpr>() {
            let constant = |expr: PgRef<'_, Node>| expr.tag() == pg::NodeTag::T_Const;
            if case.defresult().is_none_or(constant)
                && case.args().of::<pg::CaseWhen>().all(|w| w.result().is_some_and(constant))
            {
                let expr = self.substitute(node)?;
                if !self.uses_fact_only(expr)? {
                    if let Some(prev) = self.inner
                        && !nodes_equal(
                            crate::pg::planner_node(&prev.as_ptr().cast()),
                            crate::pg::planner_node(&node.as_ptr().cast()),
                        )?
                    {
                        return Ok(true);
                    }
                    self.inner = Some(node);
                    return Ok(!node_quiet_impl(Some(expr))?);
                }
            }
        }
        if let Some(param) = node.cast::<pg::Param>() {
            return Ok(
                param.paramkind() != pg::ParamKind::PARAM_EXTERN && !self.uses_fact_only(self.substitute(node)?)?
            );
        }
        tree::any_child(node, |child| self.rejects(child))
    }
}
/// # Safety
/// The relations of `sh` belong to the planner of `root`.
pub unsafe fn sift_agg_exists_split<'a>(
    root: Root<'a>,
    sh: &mut CSiftAggJoinShape,
    ri: Clause<'a>,
) -> Result<bool, SiftError> {
    let Some(sp) = ri.clause().and_then(PgRef::cast::<pg::SubPlan>) else { return Ok(false) };
    if !ri.is_pushed_down()
        || ri.is_clone()
        || !ri.outer_relids().is_empty()
        || sh.semi
        || sp.use_hash_table()
        || sp.testexpr().is_some()
        || sp.args().len() != sp.par_param().len()
        || sh.dim[..sh.nd.clamp(0, 16) as usize].iter().any(|d| ex_star_preserves_dim(d.mode as i32))
    {
        return Ok(false);
    }
    let Some((sub, _)) = super::planned_as(root, sp) else { return Ok(false) };
    // SAFETY: the shape references the fact relation of this planner.
    let fact = unsafe { planner::live::<pg::RelOptInfo, _>(sh.fact)? }.relids();
    let mut split = Split { root, fact, sp, inner: None };
    for rel in (1..sub.simple_rel_array_size()).filter_map(|i| sub.rel(i as u32)) {
        for ri in rel.baserestrictinfo().of::<pg::RestrictInfo>() {
            if let Some(clause) = ri.clause()
                && split.rejects(clause)?
            {
                return Ok(false);
            }
        }
    }
    let Some(inner) = split.inner else { return Ok(false) };
    let cx = split.substitute(inner)?;
    let sx = sift_pg_base::pg::alloc_typed::<CSiftAggExistsSplit>(1, false)?;
    // SAFETY: sx is freshly allocated for exactly one split.
    unsafe {
        sx.write(CSiftAggExistsSplit { sp: sp.as_ptr().cast(), inner: inner.as_ptr().cast(), cx: cx.as_ptr().cast() })
    };
    sh.splits = crate::plan::host::pg::append(sh.splits.cast(), sx.cast())?.cast();
    Ok(true)
}
pub(crate) fn split_else_impl(sx: &CSiftAggExistsSplit) -> Result<Expr<'_>, SiftError> {
    let cx = sx.cx;
    let def = u64_ptr::<PgNode>(native_ast::case_default(cx.cast()));
    if !def.is_null() {
        return Ok(unsafe { PgRef::from_raw(def.cast()) });
    }
    let tc = native_ast::case_type(cx.cast());
    let expr = native::operand_ptr(16, tc & 0xffff_ffff, -1i32 as i64 as u64, tc >> 32, ptr::null_mut())?;
    Ok(unsafe { PgRef::from_raw(expr.cast()) })
}
pub unsafe fn sift_agg_exists_split_values(
    sx: &CSiftAggExistsSplit,
) -> Result<PgListRef<'_, Node>, sift_host::SiftError> {
    unsafe {
        let cx = sx.cx;
        let whens = u64_ptr::<PgNode>(native_ast::case_arms(cx.cast()));
        let mut out: *mut PgNode = ptr::null_mut();
        for item in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>((whens).cast()) {
            let res = native_ast::when_result((item) as *const _);
            out = native::operand_ptr(8, out, res, 0, ptr::null_mut())?;
        }
        let el = split_else_impl(sx)?;
        let list = native::operand_ptr(8, out, el.as_ptr().cast::<sift_abi::PgNode>(), 0, ptr::null_mut())?;
        Ok(PgListRef::from_raw(list.cast()))
    }
}
fn raises_beside_exists(expr: Expr<'_>) -> Result<bool, SiftError> {
    tree::finds(expr, false, &mut |node| {
        if node.tag() != pg::NodeTag::T_Aggref && native::operand_bool(3, node.as_ptr(), 0, 0, ptr::null_mut())? {
            return Ok(None);
        }
        let stripped = tree_mutate(Some(node), false, 0, |cur| {
            if node_tag(cur) == TAG_SUBPLAN {
                return Ok(MutAction::Replace(Some(unsafe {
                    planner::live(native::operand_ptr(17, 0, 0, 0, ptr::null_mut())?)?
                })));
            }
            Ok(MutAction::Recurse)
        })?;
        node_may_raise_impl(stripped).map(Some)
    })
}
fn late_argument(expr: PgRef<'_, Node>) -> Result<bool, SiftError> {
    if let Some(case) = expr.cast::<pg::CaseExpr>() {
        if planner::has_subplans(case.arg())? || planner::has_subplans(case.defresult())? {
            return Ok(true);
        }
        for (i, arm) in case.args().indexed::<pg::CaseWhen>() {
            if (i > 0 && planner::has_subplans(arm.expr())?) || planner::has_subplans(arm.result())? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if let Some(coalesce) = expr.cast::<pg::CoalesceExpr>() {
        for arg in coalesce.args().iter().skip(1) {
            if planner::has_subplans(arg)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    tree::finds(Some(expr), false, &mut |node| match node.tag() {
        pg::NodeTag::T_CaseExpr | pg::NodeTag::T_CoalesceExpr => planner::has_subplans(Some(node)).map(Some),
        _ => Ok(None),
    })
}
fn case_late(expr: Expr<'_>) -> Result<bool, SiftError> {
    tree::finds(expr, false, &mut |node| {
        let Some(agg) = node.cast::<pg::Aggref>() else { return Ok(None) };
        if agg.aggfilter().is_some() {
            return planner::has_subplans(agg.args().node()).map(Some);
        }
        for target in agg.args().of::<pg::TargetEntry>() {
            if let Some(arg) = target.expr()
                && late_argument(arg)?
            {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    })
}
pub fn sift_agg_exists_join(
    root: Root<'_>,
    sh: &mut CSiftAggJoinShape,
    clause: Clause<'_>,
) -> Result<bool, sift_host::SiftError> {
    let mut trial = *sh;
    trial.resid = crate::ile::pg::list_copy(crate::pg::planner_list(&trial.resid.cast()))?.as_ptr().cast();
    let Some(sp) = guarded(root, &trial, clause)?.and_then(exists_plan) else { return Ok(false) };
    let ok = extend(root, &mut trial, Some(clause), sp, None)?;
    let outer_empty = clause.outer_relids().is_empty();
    if !ok || (!outer_empty && trial.nd != trial.nmain) {
        return Ok(false);
    }
    if !outer_empty {
        trial.sub_qual = clause.as_ptr().cast_const().cast();
    }
    *sh = trial;
    Ok(true)
}
/// # Safety
/// The relations of `s` belong to the planner of `root`.
pub unsafe fn sift_agg_exists_join_clause(
    root: Root<'_>,
    s: &CSiftAggJoinShape,
    ri: Clause<'_>,
) -> Result<bool, SiftError> {
    let ci = closing_dimension(s);
    let d = (ci >= 0 && s.dim[ci as usize].mode as i32 == sift_ht::exists_plan::EX_J_RIGHT_EQUI)
        .then(|| &s.dim[ci as usize]);
    let has_sp = guarded(root, s, ri)?.and_then(exists_plan).is_some();
    let pushed = ri.is_pushed_down();
    let is_clone = ri.is_clone();
    let outer_empty = ri.outer_relids().is_empty();
    let closing = if let Some(dim) = d {
        native::change_bool(ri.outer_relids().as_ptr(), 3, dim.rels, 0)?
            && native::expression_bool(ri.required_relids().as_ptr().cast(), 7, dim.under)?
    } else {
        false
    };
    Ok(sift_ht::exists_plan::ex_join_clause_ok(has_sp, pushed, is_clone, outer_empty, closing))
}
pub fn sift_agg_exists_filters_late(filters: Expr<'_>, exprs: Expr<'_>) -> Result<bool, SiftError> {
    Ok(planner::has_subplans(filters)? && (raises_beside_exists(exprs)? || case_late(exprs)?))
}
