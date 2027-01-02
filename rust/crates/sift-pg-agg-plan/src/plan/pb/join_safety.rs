use super::{backend, pg_expr_mut, pg_lappend_ref, pg_list_make2};
use crate::pg::NodeOpt;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg as sys;

type Root<'a> = PgRef<'a, sys::PlannerInfo>;

fn dim_clauses<'a>(
    rinfos: PgListRef<'a, sys::Node>,
    rels: PgSet<'_>,
    mut clauses: PgListRef<'a, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    for ri in rinfos.of::<sys::RestrictInfo>() {
        if !ri.clause_relids().is_subset(rels) {
            continue;
        }
        if ri.pseudoconstant() && !ri.required_relids().is_subset(rels) {
            continue;
        }
        if let Some(cl) = ri.clause() {
            clauses = pg_lappend_ref(clauses, Some(cl))?;
        }
    }
    Ok(clauses)
}
pub fn join_rel_raises_impl(
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    rels_s: PgSet<'_>,
) -> Result<bool, SiftError> {
    let rte = root.rte(rel.relid());
    let scanned: *mut PgNode = match rte.map(|r| r.rtekind()) {
        Some(sys::RTEKind::RTE_VALUES) => rte.map_or(ptr::null_mut(), |r| r.values_lists().as_ptr().cast()),
        Some(sys::RTEKind::RTE_FUNCTION) => rte.map_or(ptr::null_mut(), |r| r.functions().as_ptr().cast()),
        Some(sys::RTEKind::RTE_CTE) => rte.as_ptr().cast(),
        _ => ptr::null_mut(),
    };
    let c1 = dim_clauses(rel.baserestrictinfo(), rels_s, PgListRef::NIL)?;
    let c2 = dim_clauses(rel.joininfo(), rels_s, c1)?;
    let pair = unsafe { PgRef::from_raw(pg_list_make2(c2.as_ptr().cast(), scanned)?) };
    backend::jstar_fuse::rte_safety(
        Some(root),
        rte,
        pair,
        rel.subroot(),
        rte.and_then(|r| r.subquery()),
        rte.is_some_and(|r| r.rtekind() == sys::RTEKind::RTE_SUBQUERY),
    )
}
fn rinfos_memoize_may_raise(root: Root<'_>, rinfos: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    for ri in rinfos.of::<sys::RestrictInfo>() {
        if !ri.pseudoconstant()
            && let Some(cl) = ri.clause()
            && cl.cast::<sys::SubPlan>().is_none()
        {
            if crate::ile::safety::planned_expr_may_raise_after_impl(root, Some(cl), None)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(crate) fn join_memoize_params_may_raise_impl(
    root: Root<'_>,
    sh: &crate::plan::abi::join::CSiftAggJoinShape,
) -> Result<bool, SiftError> {
    unsafe {
        use crate::ile::safety::planned_expression_raises;
        use backend::jstar_fuse::join_inputs;
        // SAFETY: the shape retains all four inputs for the duration of the join search.
        let (residual, fact, series, element) = (
            PgListRef::from_raw(sh.resid.cast()),
            PgRef::<sys::RelOptInfo>::from_raw(sh.fact.cast()),
            PgRef::from_raw(sh.series),
            PgRef::<sys::RelOptInfo>::from_raw(sh.elem.cast()),
        );
        if rinfos_memoize_may_raise(root, residual)?
            || rinfos_memoize_may_raise(root, fact.map_or(PgListRef::NIL, |r| r.joininfo()))?
            || super::join_star::join_eclasses_raise_typed(Some(root), root.all_baserels())?
        {
            return Ok(true);
        }
        if let Some(args) = series.and_then(|f| f.args().node()) {
            if planned_expression_raises(root, Some(args))? {
                return Ok(true);
            }
        } else if let Some(elem) = element {
            if rinfos_memoize_may_raise(root, elem.joininfo())? {
                return Ok(true);
            }
            if let Some(rte) = root.rte(elem.relid()) {
                for rtf in rte.functions().of::<sys::RangeTblFunction>() {
                    let expr =
                        rtf.funcexpr().and_then(|e| e.cast::<sys::FuncExpr>().map_or(Some(e), |f| f.args().node()));
                    if planned_expression_raises(root, expr)? {
                        return Ok(true);
                    }
                }
            }
        }
        let quals = join_inputs::probe_quals(root, sh)?;
        for dim in sh.dim.iter().take(sh.nd as usize) {
            // SAFETY: each dimension borrows its ON clauses and relation from the planner.
            let (on, rel) = (PgListRef::from_raw(dim.on.cast()), PgRef::<sys::RelOptInfo>::from_raw(dim.rel.cast()));
            if rinfos_memoize_may_raise(root, on)?
                || rinfos_memoize_may_raise(root, rel.map_or(PgListRef::NIL, |r| r.joininfo()))?
                || join_inputs::probes_raise(root, dim, quals)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
fn split_mut<'a>(n: Option<PgRef<'a, sys::Node>>, p: NodeOpt<'a>) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    if n.is_some()
        && let Some(plan) = backend::jstar_fuse::join_inputs::residuals(p, super::opt_abi(n))?
    {
        return Ok(super::expr_ref(super::opt_abi(Some(plan))));
    }
    pg_expr_mut(n, &mut |child| split_mut(child, p))
}
pub fn tests_split_impl<'a>(
    p: NodeOpt<'a>,
    e: Option<PgRef<'a, sys::Node>>,
) -> Result<Option<PgRef<'a, sys::Node>>, SiftError> {
    if !backend::jstar_fuse::join_inputs::has_tests(p) {
        return Ok(e);
    }
    split_mut(e, p)
}
