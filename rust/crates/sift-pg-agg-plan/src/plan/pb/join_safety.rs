//! Split from `pb/join_star.rs`: Rust orchestration for `sift_agg_join_rel_raises`,
//! `sift_agg_join_eclasses_raise`, `sift_agg_join_memoize_params_may_raise`,
//! `sift_agg_tests_split`, and `sift_agg_star_scan_keys` loops.

use super::backend;
use super::backend::query;
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{
    PB_TAG_SUBPLAN as TAG_SUBPLAN, list_len, list_nth, node_tag, pg_expr_mut, pg_lappend,
    pg_list_make2,
};
use crate::plan::consts::TAG_FUNCEXPR;

use crate::plan::consts::{RTE_CTE, RTE_FUNCTION, RTE_SUBQUERY_WORD as RTE_SUBQUERY, RTE_VALUES};

fn dim_clauses(
    rinfos: *const sift_abi::PgList,
    rels: *mut sift_abi::PgBitmapset,
    mut clauses: *mut sift_abi::PgList,
) -> Result<*mut c_void, SiftError> {
    for i in 0..list_len(rinfos.cast()) {
        let rii = query::restrict_info(list_nth(rinfos.cast(), i));
        if u64::from(
            crate::plan::host::client::bitmap(rii.clause_relids)
                .subset(crate::plan::host::client::bitmap(rels)),
        ) == 0
        {
            continue;
        }
        if (rii.flags & 1) != 0 {
            if u64::from(
                crate::plan::host::client::bitmap(rii.required_relids)
                    .subset(crate::plan::host::client::bitmap(rels)),
            ) == 0
            {
                continue;
            }
        }
        clauses = pg_lappend(clauses.cast(), rii.clause)?.cast();
    }
    Ok(clauses.cast())
}

pub fn join_rel_raises_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    rels: *mut sift_abi::PgBitmapset,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast_mut().cast());
    let rli = query::rel_lists(rel.cast_mut().cast());
    let rta = query::planner_rt(root, ri.relid);
    let rte = rta;
    let rti = query::rte_info(rte);

    let scanned: *mut c_void = match rti.kind {
        RTE_VALUES => rti.values.cast(),
        RTE_FUNCTION => rti.functions,
        RTE_CTE => rte,
        _ => ptr::null_mut(),
    };
    let c1 = dim_clauses(rli.restrictions, rels, ptr::null_mut())?;
    let c2 = dim_clauses(rli.joins.cast(), rels, c1.cast())?;
    let pair = pg_list_make2(c2, scanned)?;
    let mut a = backend::jstar_fuse::RteSafety {
        flags: u64::from(rti.kind == RTE_SUBQUERY),
        root: root.cast(),
        relation: rte,
        entry: pair,
        quals: rli.subroot,
        context: rti.subquery,
        ..Default::default()
    };
    a.execute()?;
    Ok(a.raises != 0)
}

fn rinfos_memoize_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: *const sift_abi::PgList,
) -> Result<bool, SiftError> {
    let mut raises = false;
    for i in 0..list_len(rinfos.cast()) {
        let rii = query::restrict_info(list_nth(rinfos.cast(), i));
        if (rii.flags & 1) == 0 && node_tag(rii.clause) != TAG_SUBPLAN {
            let mut a = backend::jstar_fuse::join_inputs::ExpressionSafety {
                root: root.cast(),
                expression: rii.clause,
                ..Default::default()
            };
            a.execute()?;
            raises |= a.raises != 0;
        }
    }
    Ok(raises)
}

pub fn join_memoize_params_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const c_void,
) -> Result<bool, SiftError> {
    let mut si = backend::jstar_fuse::join_inputs::JoinTests {
        shape: sh.cast_mut(),
        ..Default::default()
    };
    si.execute()?;
    let (resid, fact_ji, series_args, elem) = (si.shape, si.tests, si.residuals, si.clauses);
    let nd = si.count as i32;

    let pi = query::planner_info(root);
    if rinfos_memoize_may_raise(root, resid.cast())?
        || rinfos_memoize_may_raise(root, fact_ji.cast())?
        || super::join_star::join_eclasses_raise_rs(root, pi.base_rels)?
    {
        return Ok(true);
    }
    if !series_args.is_null() {
        let mut a = backend::jstar_fuse::join_inputs::DeferredSafety {
            root: root.cast(),
            expression: series_args,
            ..Default::default()
        };
        a.execute()?;
        if a.raises != 0 {
            return Ok(true);
        }
    } else if !elem.is_null() {
        let eli = query::rel_lists(elem.cast());
        if rinfos_memoize_may_raise(root, eli.joins.cast())? {
            return Ok(true);
        }
        let eri = query::rel_info(elem.cast());
        let rta = query::planner_rt(root, eri.relid);
        if !rta.is_null() {
            let rti = query::rte_info(rta);
            for i in 0..list_len(rti.functions) {
                let mi = query::node_fields::range_function(list_nth(rti.functions, i));
                let fe = mi;
                let expr = if node_tag(fe) == TAG_FUNCEXPR {
                    let fi = query::tail::op_func_info(fe);
                    fi.args
                } else {
                    fe
                };
                let mut a = backend::jstar_fuse::join_inputs::DeferredSafety {
                    root: root.cast(),
                    expression: expr,
                    ..Default::default()
                };
                a.execute()?;
                if a.raises != 0 {
                    return Ok(true);
                }
            }
        }
    }
    let mut pq_a = backend::jstar_fuse::join_inputs::ProbeQuals {
        root: root.cast(),
        shape: sh.cast_mut(),
    };
    pq_a.execute()?;
    let pquals = pq_a.root;
    for d in 0..nd {
        let mut di = backend::jstar_fuse::join_inputs::Dimension::default();

        di.shape = sh.cast_mut();
        di.count = d as i64;
        di.execute()?;
        if rinfos_memoize_may_raise(root, di.shape.cast())?
            || rinfos_memoize_may_raise(root, di.join_info.cast())?
        {
            return Ok(true);
        }
        for k in 0..(di.count as i32) {
            let mut pr = backend::jstar_fuse::join_inputs::ProbeSafety::default();

            pr.root = root.cast();
            pr.shape = sh.cast_mut();
            pr.quals = pquals;
            pr.dimension = d as i64;
            pr.key = k as i64;
            pr.execute()?;
            if pr.raises != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn split_mut(n: *mut c_void, p: *const c_void) -> Result<*mut c_void, SiftError> {
    if !n.is_null() {
        let mut sp = backend::jstar_fuse::join_inputs::Residuals {
            plan: p.cast_mut(),
            clause: n,
            ..Default::default()
        };
        sp.execute()?;
        if sp.flags != 0 {
            return Ok(sp.plan);
        }
    }
    pg_expr_mut(n, &mut |child| split_mut(child, p))
}

pub fn tests_split_impl(p: *const c_void, e: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut ht = backend::jstar_fuse::join_inputs::HasTests {
        plan: p.cast_mut(),
        ..Default::default()
    };
    ht.execute()?;
    if ht.present == 0 {
        return Ok(e.cast_mut());
    }
    split_mut(e.cast_mut(), p)
}
