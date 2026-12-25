//! Split from `pb/join_star.rs`: Rust orchestration for `sift_agg_join_rel_raises`,
//! `sift_agg_join_eclasses_raise`, `sift_agg_join_memoize_params_may_raise`,
//! `sift_agg_tests_split`, and `sift_agg_star_scan_keys` loops.

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use super::{
    PBO_EXPR_EXTRACT, PBO_JOIN_STAR_PG, PBO_LIST, PBQ_MISC_NODE_INFO, PBQ_PLANNER_INFO,
    PBQ_REL_INFO, PBQ_REL_LISTS, PBQ_RESTRICT_INFO, PBQ_RTE_INFO, SiftPbLeafArgs, TAG_FUNCEXPR,
    TAG_SUBPLAN, list_len, list_nth, node_tag, pb_op, pb_q, pg_expr_mut, pg_lappend, pg_list_make2,
};

const RTE_SUBQUERY: u64 = 1;
const RTE_FUNCTION: u64 = 3;
const RTE_VALUES: u64 = 5;
const RTE_CTE: u64 = 6;

fn dim_clauses(
    rinfos: *const c_void,
    rels: *mut c_void,
    mut clauses: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    for i in 0..list_len(rinfos) {
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(rinfos, i));
        let mut s1 = SiftPbLeafArgs::default();
        s1.u[0] = 1; // bms_is_subset(clause_relids, rels)
        s1.p[0] = rii.p[2];
        s1.p[1] = rels;
        if pb_q(super::PBQ_BMS_REL, &mut s1) == 0 {
            continue;
        }
        if (rii.u[0] & 1) != 0 {
            let mut s2 = SiftPbLeafArgs::default();
            s2.u[0] = 1; // bms_is_subset(required_relids, rels)
            s2.p[0] = rii.p[3];
            s2.p[1] = rels;
            if pb_q(super::PBQ_BMS_REL, &mut s2) == 0 {
                continue;
            }
        }
        clauses = pg_lappend(clauses, rii.p[0])?;
    }
    Ok(clauses)
}

pub(crate) fn join_rel_raises_impl(
    root: *mut c_void,
    rel: *const c_void,
    rels: *mut c_void,
) -> Result<bool, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let rli = super::pb_q1(PBQ_REL_LISTS, rel.cast_mut());
    let rta = super::pb_q_sub(super::PBQ_PLANNER_RT, root, ri.u[1]);
    let rte = rta.p[0];
    let rti = super::pb_q1(PBQ_RTE_INFO, rte);

    let scanned = match rti.u[0] {
        RTE_VALUES => rti.p[4],
        RTE_FUNCTION => rti.p[3],
        RTE_CTE => rte,
        _ => ptr::null_mut(),
    };
    let c1 = dim_clauses(rli.p[0], rels, ptr::null_mut())?;
    let c2 = dim_clauses(rli.p[1], rels, c1)?;
    let pair = pg_list_make2(c2, scanned)?;
    let a = super::pb_op_run(
        PBO_JOIN_STAR_PG,
        SiftPbLeafArgs {
            u: [8, u64::from(rti.u[0] == RTE_SUBQUERY), 0, 0, 0, 0, 0, 0],
            p: [
                root,
                rte,
                pair,
                rli.p[3],
                rti.p[2],
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ],
            ..Default::default()
        },
    )?;
    Ok(a.u[0] != 0)
}

fn rinfos_memoize_may_raise(root: *mut c_void, rinfos: *const c_void) -> Result<bool, SiftError> {
    let mut raises = false;
    for i in 0..list_len(rinfos) {
        let rii = super::pb_q1(PBQ_RESTRICT_INFO, list_nth(rinfos, i));
        if (rii.u[0] & 1) == 0 && node_tag(rii.p[0]) != TAG_SUBPLAN {
            let a = super::pb_op2(PBO_JOIN_STAR_PG, 24, root, rii.p[0])?;
            raises |= a.u[0] != 0;
        }
    }
    Ok(raises)
}

pub(crate) fn join_memoize_params_may_raise_impl(
    root: *mut c_void,
    sh: *const c_void,
) -> Result<bool, SiftError> {
    let si = super::pb_op1(PBO_JOIN_STAR_PG, 25, sh.cast_mut())?;
    let (resid, fact_ji, series_args, elem) = (si.p[0], si.p[1], si.p[2], si.p[3]);
    let nd = si.i[0] as i32;

    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    if rinfos_memoize_may_raise(root, resid)?
        || rinfos_memoize_may_raise(root, fact_ji)?
        || super::join_star::join_eclasses_raise_rs(root, pi.p[1])?
    {
        return Ok(true);
    }
    if !series_args.is_null() {
        let a = super::pb_op2(PBO_JOIN_STAR_PG, 26, root, series_args)?;
        if a.u[0] != 0 {
            return Ok(true);
        }
    } else if !elem.is_null() {
        let eli = super::pb_q1(PBQ_REL_LISTS, elem);
        if rinfos_memoize_may_raise(root, eli.p[1])? {
            return Ok(true);
        }
        let eri = super::pb_q1(PBQ_REL_INFO, elem);
        let rta = super::pb_q_sub(super::PBQ_PLANNER_RT, root, eri.u[1]);
        if !rta.p[0].is_null() {
            let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
            for i in 0..list_len(rti.p[3]) {
                let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, list_nth(rti.p[3], i), 5);
                let fe = mi.p[0];
                let expr = if node_tag(fe) == TAG_FUNCEXPR {
                    let fi = super::pb_q1(super::PBQ_OP_FUNC_INFO, fe);
                    fi.p[0]
                } else {
                    fe
                };
                let a = super::pb_op2(PBO_JOIN_STAR_PG, 26, root, expr)?;
                if a.u[0] != 0 {
                    return Ok(true);
                }
            }
        }
    }
    let pq_a = super::pb_op2(PBO_JOIN_STAR_PG, 12, root, sh.cast_mut())?;
    let pquals = pq_a.p[0];
    for d in 0..nd {
        let mut di = SiftPbLeafArgs::default();
        di.u[0] = 27; // read sh->dim[d]: (on, rel->joininfo, nkeys)
        di.p[0] = sh.cast_mut();
        di.i[0] = d as i64;
        pb_op(PBO_JOIN_STAR_PG, &mut di)?;
        if rinfos_memoize_may_raise(root, di.p[0])? || rinfos_memoize_may_raise(root, di.p[1])? {
            return Ok(true);
        }
        for k in 0..(di.i[0] as i32) {
            let mut pr = SiftPbLeafArgs::default();
            pr.u[0] = 28; // agg_planned_expr_may_raise_after(root, sh->dim[d].probe[k], pquals)
            pr.p[0] = root;
            pr.p[1] = sh.cast_mut();
            pr.p[2] = pquals;
            pr.i[0] = d as i64;
            pr.i[1] = k as i64;
            pb_op(PBO_JOIN_STAR_PG, &mut pr)?;
            if pr.u[0] != 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn split_mut(n: *mut c_void, p: *const c_void) -> Result<*mut c_void, SiftError> {
    if !n.is_null() {
        let sp = super::pb_op2(PBO_JOIN_STAR_PG, 17, p.cast_mut(), n)?;
        if sp.u[0] != 0 {
            return Ok(sp.p[0]);
        }
    }
    pg_expr_mut(n, &mut |child| split_mut(child, p))
}

pub(crate) fn tests_split_impl(
    p: *const c_void,
    e: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let ht = super::pb_op1(PBO_JOIN_STAR_PG, 29, p.cast_mut())?;
    if ht.u[0] == 0 {
        return Ok(e.cast_mut());
    }
    split_mut(e.cast_mut(), p)
}
