//! Split from `pb/join_star.rs`: Rust orchestration for `sift_agg_join_rel_raises`,
//! `sift_agg_join_eclasses_raise`, `sift_agg_join_memoize_params_may_raise`,
//! `sift_agg_tests_split`, and `sift_agg_star_scan_keys` loops.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{pb_op_run, pb_op1, pb_op2};
use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{
    PB_TAG_SUBPLAN as TAG_SUBPLAN, SiftPbLeafArgs, list_len, list_nth, node_tag, pg_expr_mut,
    pg_lappend, pg_list_make2,
};
use crate::plan::consts::TAG_FUNCEXPR;

use crate::plan::consts::{RTE_CTE, RTE_FUNCTION, RTE_SUBQUERY_WORD as RTE_SUBQUERY, RTE_VALUES};

fn dim_clauses(
    rinfos: *const c_void,
    rels: *mut c_void,
    mut clauses: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    for i in 0..list_len(rinfos) {
        let rii = query::restrict_info(list_nth(rinfos, i));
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
        clauses = pg_lappend(clauses, rii.clause)?;
    }
    Ok(clauses)
}

pub fn join_rel_raises_impl(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast_mut());
    let rli = query::rel_lists(rel.cast_mut());
    let rta = query::planner_rt(root, ri.relid);
    let rte = rta;
    let rti = query::rte_info(rte);

    let scanned = match rti.kind {
        RTE_VALUES => rti.values,
        RTE_FUNCTION => rti.functions,
        RTE_CTE => rte,
        _ => ptr::null_mut(),
    };
    let c1 = dim_clauses(rli.restrictions, rels, ptr::null_mut())?;
    let c2 = dim_clauses(rli.joins, rels, c1)?;
    let pair = pg_list_make2(c2, scanned)?;
    let a = pb_op_run(
        backend::jstar_fuse::op_jstar,
        SiftPbLeafArgs::default()
            .with_u(&[8, u64::from(rti.kind == RTE_SUBQUERY)])
            .ptrs((root, rte, pair, rli.subroot, rti.subquery)),
    )?;
    Ok(a.u[0] != 0)
}

fn rinfos_memoize_may_raise(
    root: *mut sift_abi::HostPlannerInfo,
    rinfos: *const c_void,
) -> Result<bool, SiftError> {
    let mut raises = false;
    for i in 0..list_len(rinfos) {
        let rii = query::restrict_info(list_nth(rinfos, i));
        if (rii.flags & 1) == 0 && node_tag(rii.clause) != TAG_SUBPLAN {
            let a = pb_op2(backend::jstar_fuse::op_jstar, 24, root.cast(), rii.clause)?;
            raises |= a.u[0] != 0;
        }
    }
    Ok(raises)
}

pub fn join_memoize_params_may_raise_impl(
    root: *mut sift_abi::HostPlannerInfo,
    sh: *const c_void,
) -> Result<bool, SiftError> {
    let si = pb_op1(backend::jstar_fuse::op_jstar, 25, sh.cast_mut())?;
    let (resid, fact_ji, series_args, elem) = (si.p[0], si.p[1], si.p[2], si.p[3]);
    let nd = si.i[0] as i32;

    let pi = query::planner_info(root);
    if rinfos_memoize_may_raise(root, resid)?
        || rinfos_memoize_may_raise(root, fact_ji)?
        || super::join_star::join_eclasses_raise_rs(root, pi.base_rels)?
    {
        return Ok(true);
    }
    if !series_args.is_null() {
        let a = pb_op2(backend::jstar_fuse::op_jstar, 26, root.cast(), series_args)?;
        if a.u[0] != 0 {
            return Ok(true);
        }
    } else if !elem.is_null() {
        let eli = query::rel_lists(elem);
        if rinfos_memoize_may_raise(root, eli.joins)? {
            return Ok(true);
        }
        let eri = query::rel_info(elem);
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
                let a = pb_op2(backend::jstar_fuse::op_jstar, 26, root.cast(), expr)?;
                if a.u[0] != 0 {
                    return Ok(true);
                }
            }
        }
    }
    let pq_a = pb_op2(
        backend::jstar_fuse::op_jstar,
        12,
        root.cast(),
        sh.cast_mut(),
    )?;
    let pquals = pq_a.p[0];
    for d in 0..nd {
        let mut di = SiftPbLeafArgs::default();
        di.u[0] = 27; // read sh->dim[d]: (on, rel->joininfo, nkeys)
        di.p[0] = sh.cast_mut();
        di.i[0] = d as i64;
        backend::jstar_fuse::op_jstar(&mut di)?;
        if rinfos_memoize_may_raise(root, di.p[0])? || rinfos_memoize_may_raise(root, di.p[1])? {
            return Ok(true);
        }
        for k in 0..(di.i[0] as i32) {
            let mut pr = SiftPbLeafArgs::default();
            pr.u[0] = 28; // agg_planned_expr_may_raise_after(root, sh->dim[d].probe[k], pquals)
            pr.p[0] = root.cast();
            pr.p[1] = sh.cast_mut();
            pr.p[2] = pquals;
            pr.i[0] = d as i64;
            pr.i[1] = k as i64;
            backend::jstar_fuse::op_jstar(&mut pr)?;
            if pr.u[0] != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn split_mut(n: *mut c_void, p: *const c_void) -> Result<*mut c_void, SiftError> {
    if !n.is_null() {
        let sp = pb_op2(backend::jstar_fuse::op_jstar, 17, p.cast_mut(), n)?;
        if sp.u[0] != 0 {
            return Ok(sp.p[0]);
        }
    }
    pg_expr_mut(n, &mut |child| split_mut(child, p))
}

pub fn tests_split_impl(p: *const c_void, e: *const c_void) -> Result<*mut c_void, SiftError> {
    let ht = pb_op1(backend::jstar_fuse::op_jstar, 29, p.cast_mut())?;
    if ht.u[0] == 0 {
        return Ok(e.cast_mut());
    }
    split_mut(e.cast_mut(), p)
}
