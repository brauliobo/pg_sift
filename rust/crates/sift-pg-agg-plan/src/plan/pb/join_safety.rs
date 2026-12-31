use super::backend::query;
use super::{PB_TAG_SUBPLAN as TAG_SUBPLAN, backend};
use super::{node_tag, pg_expr_mut, pg_lappend, pg_list_make2};
use crate::plan::consts::{RTE_CTE, RTE_FUNCTION, TAG_FUNCEXPR};
use crate::plan::consts::{RTE_SUBQUERY_WORD as RTE_SUBQUERY, RTE_VALUES};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgSet};
use sift_pg_sys::pg::Node;
fn dim_clauses(
    rinfos: PgListRef<'_, Node>,
    rels: PgSet<'_>,
    mut clauses: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let rels_bm = crate::plan::host::client::bitmap(rels.as_ptr().cast());
    for item in rinfos.iter().flatten() {
        let rii = query::restrict_info(item.as_ptr().cast());
        if !crate::plan::host::client::bitmap(rii.clause_relids).subset(rels_bm) {
            continue;
        }
        if (rii.flags & 1) != 0 && !crate::plan::host::client::bitmap(rii.required_relids).subset(rels_bm) {
            continue;
        }
        clauses = pg_lappend(clauses.cast(), rii.clause.cast())?.cast();
    }
    Ok(clauses.cast())
}
pub fn join_rel_raises_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast());
    let rli = query::rel_lists(rel.cast());
    let rte = query::planner_rt(root, ri.relid);
    let rti = query::rte_info(rte.cast());
    let scanned = match rti.kind {
        RTE_VALUES => rti.values.cast(),
        RTE_FUNCTION => rti.functions,
        RTE_CTE => rte,
        _ => ptr::null_mut(),
    };
    let (rest_l, joins_l, rels_s) = unsafe {
        (
            PgListRef::from_raw(rli.restrictions.cast()),
            PgListRef::from_raw(rli.joins.cast()),
            PgSet::from_raw(rels.cast()),
        )
    };
    let c1 = dim_clauses(rest_l, rels_s, ptr::null_mut())?;
    let c2 = dim_clauses(joins_l, rels_s, c1.cast())?;
    let pair = pg_list_make2(c2.cast(), scanned)?;
    backend::jstar_fuse::rte_safety(
        root.cast(),
        rte.cast(),
        pair,
        rli.subroot.cast(),
        rti.subquery.cast(),
        rti.kind == RTE_SUBQUERY,
    )
}
fn rinfos_memoize_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: PgListRef<'_, Node>,
) -> Result<bool, SiftError> {
    let mut raises = false;
    for item in rinfos.iter().flatten() {
        let rii = query::restrict_info(item.as_ptr().cast());
        if (rii.flags & 1) == 0 && node_tag(rii.clause.cast()) != TAG_SUBPLAN {
            raises |= backend::jstar_fuse::join_inputs::expression_safety(root.cast(), rii.clause.cast())?;
        }
    }
    Ok(raises)
}
pub fn join_memoize_params_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let si = backend::jstar_fuse::join_inputs::join_tests(sh.cast_mut());
    let pi = query::planner_info(root);
    let (resid_l, fact_ji_l) =
        unsafe { (PgListRef::from_raw(si.resid.cast()), PgListRef::from_raw(si.fact_ji.cast())) };
    if rinfos_memoize_may_raise(root, resid_l)?
        || rinfos_memoize_may_raise(root, fact_ji_l)?
        || super::join_star::join_eclasses_raise_rs(root, pi.base_rels)?
    {
        return Ok(true);
    }
    if !si.series_args.is_null() {
        if backend::jstar_fuse::join_inputs::deferred_safety(root.cast(), si.series_args)? {
            return Ok(true);
        }
    } else if !si.elem.is_null() {
        let eli = query::rel_lists(si.elem.cast());
        if rinfos_memoize_may_raise(root, unsafe { PgListRef::from_raw(eli.joins.cast()) })? {
            return Ok(true);
        }
        let eri = query::rel_info(si.elem.cast());
        let rta = query::planner_rt(root, eri.relid);
        if !rta.is_null() {
            let rti = query::rte_info(rta.cast());
            for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((rti.functions).cast()) } {
                let fe = query::node_fields::range_function(item);
                let expr =
                    if node_tag(fe.cast()) == TAG_FUNCEXPR { query::tail::op_func_info(fe).args } else { fe.cast() };
                if backend::jstar_fuse::join_inputs::deferred_safety(root.cast(), expr.cast())? {
                    return Ok(true);
                }
            }
        }
    }
    let pquals = backend::jstar_fuse::join_inputs::probe_quals(root.cast(), sh.cast_mut())?;
    for d in 0..si.nd {
        let (on, ji, nk) = backend::jstar_fuse::join_inputs::dimension(sh.cast_mut(), d);
        let (on_l, ji_l) = unsafe { (PgListRef::from_raw(on.cast()), PgListRef::from_raw(ji.cast())) };
        if rinfos_memoize_may_raise(root, on_l)? || rinfos_memoize_may_raise(root, ji_l)? {
            return Ok(true);
        }
        for k in 0..nk {
            if backend::jstar_fuse::join_inputs::probe_safety(root.cast(), sh.cast_mut(), pquals.cast(), d, k)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn split_mut(n: *mut sift_abi::PgNode, p: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if !n.is_null() {
        if let Some(plan) = backend::jstar_fuse::join_inputs::residuals(p.cast_mut(), n.cast())? {
            return Ok(plan);
        }
    }
    pg_expr_mut(n.cast(), &mut |child| split_mut(child, p))
}
pub fn tests_split_impl(
    p: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if !backend::jstar_fuse::join_inputs::has_tests(p.cast_mut()) {
        return Ok(e.cast_mut());
    }
    split_mut(e.cast_mut(), p)
}
