use super::backend;
use super::{pg_expr_mut, pg_lappend, pg_list_make2};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_sys::pg as sys;

type NodeOpt<'a> = Option<PgRef<'a, PgNode>>;
type RootOpt<'a> = Option<PgRef<'a, sys::PlannerInfo>>;

fn ptr_of<T>(r: Option<PgRef<'_, T>>) -> *mut T {
    r.map_or(ptr::null_mut(), PgRef::as_ptr)
}

fn dim_clauses<'a>(
    rinfos: PgListRef<'a, sys::Node>,
    rels: PgSet<'_>,
    mut clauses: PgListRef<'a, sys::Node>,
) -> Result<PgListRef<'a, sys::Node>, SiftError> {
    let rels_bm = crate::plan::host::client::bitmap(rels.as_ptr().cast());
    for ri in rinfos.of::<sys::RestrictInfo>() {
        if !crate::plan::host::client::bitmap(ri.clause_relids().as_ptr().cast()).subset(rels_bm) {
            continue;
        }
        if ri.pseudoconstant()
            && !crate::plan::host::client::bitmap(ri.required_relids().as_ptr().cast()).subset(rels_bm)
        {
            continue;
        }
        if let Some(cl) = ri.clause() {
            let next = pg_lappend(clauses.as_ptr().cast(), cl.as_ptr().cast())?;
            clauses = unsafe { PgListRef::from_raw(next.cast()) };
        }
    }
    Ok(clauses)
}
pub fn join_rel_raises_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let (Some(root), Some(rel), rels_s) = (unsafe {
        (
            PgRef::<sys::PlannerInfo>::from_raw(root.cast()),
            PgRef::<sys::RelOptInfo>::from_raw(rel.cast()),
            PgSet::from_raw(rels.cast()),
        )
    }) else {
        return Ok(false);
    };
    let rte = root.rte(rel.relid());
    let scanned: *mut PgNode = match rte.map(|r| r.rtekind()) {
        Some(sys::RTEKind::RTE_VALUES) => rte.map_or(ptr::null_mut(), |r| r.values_lists().as_ptr().cast()),
        Some(sys::RTEKind::RTE_FUNCTION) => rte.map_or(ptr::null_mut(), |r| r.functions().as_ptr().cast()),
        Some(sys::RTEKind::RTE_CTE) => ptr_of(rte).cast(),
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
fn rinfos_memoize_may_raise(root: RootOpt<'_>, rinfos: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let mut raises = false;
    for ri in rinfos.of::<sys::RestrictInfo>() {
        if !ri.pseudoconstant()
            && let Some(cl) = ri.clause()
            && cl.cast::<sys::SubPlan>().is_none()
        {
            raises |= backend::jstar_fuse::join_inputs::expression_safety(root, Some(cl))?;
        }
    }
    Ok(raises)
}
pub fn join_memoize_params_may_raise_impl(root: RootOpt<'_>, sh: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(root) = root else {
        return Ok(false);
    };
    let si = backend::jstar_fuse::join_inputs::join_tests(sh);
    if rinfos_memoize_may_raise(Some(root), si.resid)?
        || rinfos_memoize_may_raise(Some(root), si.fact_ji)?
        || super::join_star::join_eclasses_raise_typed(Some(root), root.all_baserels())?
    {
        return Ok(true);
    }
    if si.series_args.is_some() {
        if backend::jstar_fuse::join_inputs::deferred_safety(Some(root), si.series_args)? {
            return Ok(true);
        }
    } else if let Some(elem) = si.elem {
        if rinfos_memoize_may_raise(Some(root), elem.joininfo())? {
            return Ok(true);
        }
        if let Some(rte) = root.rte(elem.relid()) {
            for rtf in rte.functions().of::<sys::RangeTblFunction>() {
                let expr = match rtf.funcexpr() {
                    Some(fe) => fe.cast::<sys::FuncExpr>().map_or(Some(fe), |f| f.args().node()),
                    None => None,
                };
                if backend::jstar_fuse::join_inputs::deferred_safety(Some(root), expr)? {
                    return Ok(true);
                }
            }
        }
    }
    let pquals = backend::jstar_fuse::join_inputs::probe_quals(Some(root), sh)?;
    for d in 0..si.nd {
        let (on, ji, nk) = backend::jstar_fuse::join_inputs::dimension(sh, d);
        if rinfos_memoize_may_raise(Some(root), on)? || rinfos_memoize_may_raise(Some(root), ji)? {
            return Ok(true);
        }
        for k in 0..nk {
            if backend::jstar_fuse::join_inputs::probe_safety(Some(root), sh, pquals, d, k)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn split_mut<'a>(n: NodeOpt<'a>, p: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    if n.is_some()
        && let Some(plan) = backend::jstar_fuse::join_inputs::residuals(p, n)?
    {
        return Ok(Some(plan));
    }
    let out = pg_expr_mut(ptr_of(n), &mut |child| Ok(ptr_of(split_mut(unsafe { PgRef::from_raw(child) }, p)?)))?;
    Ok(unsafe { PgRef::from_raw(out) })
}
pub fn tests_split_impl<'a>(p: NodeOpt<'a>, e: NodeOpt<'a>) -> Result<NodeOpt<'a>, SiftError> {
    if !backend::jstar_fuse::join_inputs::has_tests(p) {
        return Ok(e);
    }
    split_mut(e, p)
}
