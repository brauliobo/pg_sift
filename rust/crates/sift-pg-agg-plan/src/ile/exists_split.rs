use super::key_rels::Root;
use super::native;
use super::safety::{node_may_raise_impl, node_quiet_impl};
use crate::hooks::{pg_children_iter, pg_fields};
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_BOOL_TEST, TAG_BOOLEXPR, TAG_CASE_EXPR, TAG_COALESCE, TAG_SUBPLAN, list_append,
    list_first, node_tag, nodes_equal, pg_alloc_in, tree_mutate, u64_ptr,
};
use crate::plan::abi::join::{CSiftAggExistsTestDim, CSiftAggJoinDim, CSiftAggJoinShape};
use crate::plan::abi::star::star_preserves_dim;
use crate::plan::consts::{IS_TRUE_WORD as IS_TRUE, NOT_EXPR_WORD as NOT_EXPR};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::filter::guarded_qual_impl;
use core::ffi::c_void;
use core::{mem, ptr};
use sift_abi::PgList;
use sift_host::SiftError;
use sift_ht::exists_driver::{ex_run_extend, main_dims_unique};
use sift_ht::exists_plan::ex_star_preserves_dim;
use sift_pg_base::pg::{
    borrow::{PgRef, PgSet},
    planner, tree,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::{Node, pg};
pub(crate) const SAGG_TEST_ROW_FILTER: u32 = 0;
const SAGG_TEST_AGG_FILTER: u32 = 1;
const SAGG_TEST_BOOL_EXPR: u32 = 2;
use super::exists_plan::*;

pub fn exists_test_subplan_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let mut q = guarded_qual_impl(root.cast(), sh.fact.cast(), ri)?;
    let outer_relids = crate::pg::node_ptr(native::restriction_raw(ri as *mut _)?[4]);
    if !q.is_null() && native::expression_bool(outer_relids, 8, 0)? {
        if node_tag(q) == TAG_BOOL_TEST
            && native::make_raw(14, q, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0] == IS_TRUE
        {
            q = u64_ptr(native::make_raw(14, q, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[1]);
        }
        if node_tag(q) == TAG_BOOLEXPR && native_ast::bool_kind(q.cast()) == NOT_EXPR {
            q = list_first(u64_ptr(native_ast::bool_args(q.cast())));
        }
    }
    exists_subplan_impl(q)
}
fn extend(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
    sp: *const sift_abi::PgNode,
    mode: Option<u32>,
) -> Result<bool, SiftError> {
    // SAFETY: the planner owns the restriction and its selected subplan throughout this trial.
    let (root, ri, sp) =
        unsafe { (planner::live(root)?, PgRef::from_raw(ri.cast()), PgRef::<Node>::from_raw(sp.cast())) };
    let Some(sp) = sp.and_then(PgRef::cast::<pg::SubPlan>) else { return Ok(false) };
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
pub(crate) fn run_test_dim(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
    sp_in: *const sift_abi::PgNode,
    mode: u32,
) -> Result<bool, SiftError> {
    let mut trial = *sh;
    let sp = if !ri.is_null() { exists_test_subplan_impl(root, sh, ri)? } else { sp_in };
    let ok = extend(root, &mut trial, ri, sp, Some(mode))?;
    if ok {
        *sh = trial;
    }
    Ok(ok)
}
pub(crate) fn exists_test_dim_of_impl(
    test_dims: *const PgList,
    r#where: *const sift_abi::PgNode,
) -> Result<*const CSiftAggExistsTestDim, SiftError> {
    for &item in crate::plan::host::client::ptr_list_slice(test_dims) {
        let td = crate::pg::u64_const::<CSiftAggExistsTestDim>(item);
        if unsafe { !(*td).ri.is_null() && (*td).ri == r#where.cast() } {
            return Ok(td);
        }
    }
    Ok(ptr::null())
}
fn closing_dimension(shape: &CSiftAggJoinShape) -> i32 {
    let main = if shape.semi || !shape.test_dims.is_null() { shape.nmain } else { shape.nd };
    let keeps = |dim: &CSiftAggJoinDim| dim.closing && star_preserves_dim(dim.mode);
    shape.dim[..main.max(0) as usize].iter().rposition(keeps).map_or(-1, |at| at as i32)
}
pub(crate) fn test_dim_of_sp_impl(
    test_dims: *const PgList,
    sp: *const sift_abi::PgNode,
) -> Result<*const CSiftAggExistsTestDim, SiftError> {
    for td in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggExistsTestDim>((test_dims).cast()) } {
        if unsafe { (*td).sp == sp.cast() } {
            return Ok(td.cast_const());
        }
    }
    Ok(ptr::null())
}
fn exists_subplan_walk(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if !exists_subplan_impl(n)?.is_null() {
        return Ok(true);
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        if exists_subplan_walk(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub unsafe fn sift_agg_exists_in_stmt(
    rel: *const sift_abi::PgNode,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((br).cast()) } {
        let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
        if !exists_subplan_impl(cl.cast_const().cast())?.is_null() {
            return Ok(true);
        }
    }
    if !out.is_null() {
        let exprs = u64_ptr::<c_void>(native::rel_paths_raw(out as *mut _)?[1]);
        if exists_subplan_walk(exprs.cast_const().cast())? {
            return Ok(true);
        }
    }
    if !extra.is_null() {
        let hq = native::having_ptr(extra as *mut _)?;
        if exists_subplan_walk(hq)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn collect_clause_filter_dims(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    mode: u32,
    clause: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let conjs = u64_ptr::<sift_abi::PgNode>(native_ast::implicit(clause.cast())?);
    for mut c in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((conjs).cast()) } {
        if native::operand_bool(15, c, 0, 0, ptr::null_mut())? {
            let args = u64_ptr::<sift_abi::PgNode>(native_ast::bool_args(c.cast()));
            for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((args).cast()) } {
                collect_clause_filter_dims(root, sh, mode, item)?;
            }
            continue;
        }
        if node_tag(c) == TAG_BOOL_TEST
            && native::make_raw(14, c, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0] == IS_TRUE
        {
            c = u64_ptr(native::make_raw(14, c, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[1]);
        }
        if node_tag(c) == TAG_BOOLEXPR && native_ast::bool_kind(c.cast()) == NOT_EXPR {
            c = list_first(u64_ptr(native_ast::bool_args(c.cast())));
        }
        if !exists_subplan_impl(c)?.is_null() {
            if test_dim_of_sp_impl(sh.test_dims, c)?.is_null() {
                let _ = run_test_dim(root, sh, ptr::null_mut(), c, mode)?;
            }
        }
    }
    Ok(())
}
fn filter_dim_walk(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    n: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n) {
        TAG_AGGREF => {
            let flt = pg_fields::agg_filter(n.cast());
            if !flt.is_null() {
                collect_clause_filter_dims(root, sh, SAGG_TEST_AGG_FILTER, flt)?;
            }
            let args = pg_fields::agg_args(n.cast());
            for ch in pg_children_iter(u64_p(args), 0, 0, false)? {
                filter_dim_walk(root, sh, u64_ptr(ch))?;
            }
            return Ok(());
        }
        TAG_CASE_EXPR => {
            let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(n.cast()));
            for w in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((whens).cast()) } {
                let ex = u64_ptr::<sift_abi::PgNode>(native_ast::when_expr(w.cast()));
                collect_clause_filter_dims(root, sh, SAGG_TEST_BOOL_EXPR, ex.cast())?;
            }
        }
        _ => {}
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        filter_dim_walk(root, sh, u64_ptr(ch))?;
    }
    Ok(())
}
pub(crate) fn exists_collect_filter_dims_impl(
    root: *mut sift_abi::HostPlannerInfo,
    out: *const sift_abi::PgNode,
    extra: *const sift_abi::PgNode,
    sh: &mut CSiftAggJoinShape,
) -> Result<(), SiftError> {
    if sh.semi || out.is_null() {
        return Ok(());
    }
    let exprs = u64_ptr::<c_void>(native::rel_paths_raw(out as *mut _)?[1]);
    filter_dim_walk(root, sh, exprs.cast())?;
    if !extra.is_null() {
        let hq = native::having_ptr(extra as *mut _)?;
        if !hq.is_null() {
            filter_dim_walk(root, sh, hq)?;
        }
    }
    Ok(())
}
pub(crate) fn exists_main_unique_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &CSiftAggJoinShape,
) -> Result<bool, SiftError> {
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
                        && !nodes_equal(prev.as_ptr().cast(), node.as_ptr().cast())?
                    {
                        return Ok(true);
                    }
                    self.inner = Some(node);
                    return Ok(!node_quiet_impl(expr.as_ptr().cast())?);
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
pub unsafe fn sift_agg_exists_split(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    // SAFETY: the planner owns this restriction and the relation of the join shape.
    let (root, ri) = unsafe { (planner::live(root)?, planner::live::<pg::RestrictInfo, _>(ri)?) };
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
    let sx = pg_alloc_in(ptr::null_mut(), mem::size_of::<CSiftAggExistsSplit>(), false)?.cast::<CSiftAggExistsSplit>();
    // SAFETY: sx is freshly allocated for exactly one split.
    unsafe {
        sx.write(CSiftAggExistsSplit { sp: sp.as_ptr().cast(), inner: inner.as_ptr().cast(), cx: cx.as_ptr().cast() })
    };
    sh.splits = list_append(sh.splits, sx.cast())?;
    Ok(true)
}
pub(crate) fn split_else_impl(sx: &CSiftAggExistsSplit) -> Result<*const sift_abi::PgNode, SiftError> {
    let cx = sx.cx;
    let def = u64_ptr::<sift_abi::PgNode>(native_ast::case_default(cx.cast()));
    if !def.is_null() {
        return Ok(def.cast_const().cast());
    }
    let tc = native_ast::case_type(cx.cast());
    Ok(native::operand_ptr(16, tc & 0xffff_ffff, -1i32 as i64 as u64, tc >> 32, ptr::null_mut())?.cast_const())
}
pub unsafe fn sift_agg_exists_split_values(
    sx: *const CSiftAggExistsSplit,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    unsafe {
        let cx = (*sx).cx;
        let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(cx.cast()));
        let mut out: *mut sift_abi::PgNode = ptr::null_mut();
        for item in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((whens).cast()) {
            let res = native_ast::when_result((item) as *const _);
            out = native::operand_ptr(8, out, res, 0, ptr::null_mut())?;
        }
        let el = split_else_impl(&*(sx))?;
        native::operand_ptr(8, out, el.cast_mut(), 0, ptr::null_mut())
    }
}
fn no_subplans(n: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    tree_mutate(n, false, 0, |cur| {
        if node_tag(cur) == TAG_SUBPLAN {
            return Ok(MutAction::Replace(native::operand_ptr(17, 0, 0, 0, ptr::null_mut())?));
        }
        Ok(MutAction::Recurse)
    })
}
fn raises_beside_exists(n: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n) == TAG_AGGREF || !native::operand_bool(3, n, 0, 0, ptr::null_mut())? {
        return node_may_raise_impl(no_subplans(n)?);
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        if raises_beside_exists(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn case_subplans(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if matches!(node_tag(n), TAG_CASE_EXPR | TAG_COALESCE) {
        return Ok(native_ast::subplans(n.cast())? != 0);
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        if case_subplans(u64_ptr(ch))? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn case_late(n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if node_tag(n) != TAG_AGGREF {
        for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
            if case_late(u64_ptr(ch))? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let args = pg_fields::agg_args(n.cast()).cast::<sift_abi::PgNode>();
    if !pg_fields::agg_filter(n.cast()).is_null() {
        return Ok(native_ast::subplans(args.cast_const())? != 0);
    }
    let mut late = false;
    for item in
        unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((args.cast::<sift_abi::PgNode>()).cast()) }
    {
        let ex = pg_fields::target_expr((item) as *const _).cast::<sift_abi::PgNode>();
        match node_tag(ex) {
            TAG_CASE_EXPR => {
                late |= native_ast::subplans((native_ast::case_arg(ex.cast())) as *const _)? != 0
                    || native_ast::subplans((native_ast::case_default(ex.cast())) as *const _)? != 0;
                let whens = u64_ptr::<sift_abi::PgNode>(native_ast::case_arms(ex.cast()));
                for (j, w) in
                    unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(whens.cast()) }.enumerate()
                {
                    late |= (j > 0 && native_ast::subplans((native_ast::when_expr(w.cast())) as *const _)? != 0)
                        || native_ast::subplans((native_ast::when_result(w.cast())) as *const _)? != 0;
                }
            }
            TAG_COALESCE => {
                let cargs = u64_ptr::<sift_abi::PgNode>(native_ast::coalesce_args(ex.cast()));
                for arg in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(cargs.cast()) }.skip(1) {
                    late |= native_ast::subplans(arg.cast())? != 0;
                }
            }
            _ => {
                late |= case_subplans(ex)?;
            }
        }
    }
    Ok(late)
}
pub unsafe fn sift_agg_exists_join(
    root: *mut sift_abi::HostPlannerInfo,
    sh: &mut CSiftAggJoinShape,
    ri: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let mut trial = *sh;
    trial.resid = crate::ile::pg::list_copy(trial.resid)?;
    let gq = guarded_qual_impl(root.cast(), trial.fact.cast(), ri)?;
    let sp = exists_subplan_impl(gq)?;
    let ok = extend(root, &mut trial, ri, sp, None)?;
    let outer_relids = crate::pg::node_ptr(native::restriction_raw(ri as *mut _)?[4]);
    let outer_empty = native::expression_bool(outer_relids, 8, 0)?;
    if !ok || (!outer_empty && trial.nd != trial.nmain) {
        return Ok(false);
    }
    if !outer_empty {
        trial.sub_qual = ri.cast_const().cast();
    }
    *sh = trial;
    Ok(true)
}
pub unsafe fn sift_agg_exists_join_clause(
    root: *mut sift_abi::HostPlannerInfo,
    s: &CSiftAggJoinShape,
    ri: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let ci = closing_dimension(s);
    let d = (ci >= 0 && s.dim[ci as usize].mode as i32 == sift_ht::exists_plan::EX_J_RIGHT_EQUI)
        .then(|| &s.dim[ci as usize]);
    let gq = guarded_qual_impl(root.cast(), s.fact.cast(), ri)?;
    let has_sp = !exists_subplan_impl(gq)?.is_null();
    let riw = native::restriction_raw(ri as *mut _)?;
    let ri2 = native::make_raw(13, ri.cast_mut(), 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    let pushed = (riw[6] & 4) != 0;
    let is_clone = (riw[6] & 8) != 0;
    let outer_empty = native::expression_bool(crate::pg::node_ptr(riw[4]), 8, 0)?;
    let closing = if let Some(dim) = d {
        native::change_bool(riw[4], 3, dim.rels, 0)?
            && native::expression_bool(crate::pg::node_ptr(ri2[1]), 7, dim.under)?
    } else {
        false
    };
    Ok(sift_ht::exists_plan::ex_join_clause_ok(has_sp, pushed, is_clone, outer_empty, closing))
}
pub unsafe fn sift_agg_exists_filters_late(
    filters: *const sift_abi::PgNode,
    exprs: *mut PgList,
) -> Result<bool, sift_host::SiftError> {
    Ok(native_ast::subplans(filters.cast())? != 0 && (raises_beside_exists(exprs.cast())? || case_late(exprs.cast())?))
}
