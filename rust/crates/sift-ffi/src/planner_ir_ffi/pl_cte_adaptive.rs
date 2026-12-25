//! Safe Rust implementation of adaptive key-cardinality routing
//! (`sift_agg_adaptive_branch`, `sift_agg_try_adaptive_key_plan`, `build_adaptive_query`)
//! and `probe_once` relation-stats hook state machine.

#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::sync::atomic::Ordering;

use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_cost::plan_tail::host::PlanTailHost;
use sift_host::SiftError;
use sift_plan_ir::cte_projection_driver::run_prune_materialized_outputs;
use sift_plan_ir::cte_scan_driver::run_move_readers;
use sift_plan_ir::pg_ast::PgPtr;
use sift_planner::r3_plan_core::adaptive_branch_from_alias;

use crate::guard::host_try_uninit;

use super::pg_host::PgCteHost;
use super::pl_cte_leaf::{
    ADAPTIVE_ROUTING_ACTIVE, FD_ALIAS_NAME, FD_APP_PLANS, FD_CSCAN_PLANS, FD_CTE_MAT, FD_CTE_NAME,
    FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_CTESCAN_ID, FD_IDXOPT_HYPO, FD_IDXOPT_INDPRED,
    FD_IDXOPT_KEYS, FD_IDXOPT_NKEYCOLS, FD_IDXOPT_SORTOPFAM, FD_IDXOPT_UNIQUE, FD_MAPP_PLANS,
    FD_NL_PARAMS, FD_PINFO_LEVEL, FD_PINFO_NRELS, FD_PINFO_PARENT, FD_PINFO_PARSE, FD_PINFO_RELS,
    FD_PINFO_RTES, FD_PLAN_COST, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT, FD_PLAN_RIGHT,
    FD_PLAN_ROWS, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE,
    FD_Q_HAS_DIST_ON, FD_Q_HAS_SUBLINKS, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF,
    FD_Q_LIMIT_OPT, FD_Q_QUERY_ID, FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS, FD_Q_TLIST,
    FD_REL_IDXLIST, FD_RTE_ALIAS, FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS,
    FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM, FD_RTE_INH, FD_RTE_KIND,
    FD_RTE_RELID, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_SETOP_ALL, FD_SETOP_COLCOLLS,
    FD_SETOP_COLTYPES, FD_SETOP_COLTYPMODS, FD_SETOP_LARG, FD_SETOP_OP, FD_SETOP_RARG, FD_SL_LOC,
    FD_SL_SUBSELECT, FD_SL_TYPE, FD_SP_NAME, FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN,
    FD_TE_EXPR, FD_TE_RESJUNK, FD_TE_RESNAME, FD_TE_SGREF, FD_VSD_REL, NK_QUERY, NK_RTE,
    PG_BOOL_NOT, PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_LIMIT_COUNT, PG_RTE_CTE, PG_RTE_RELATION,
    PG_RTE_SUBQUERY, PG_SETOP_UNION, PG_SL_CTE, PG_SL_EXISTS, PG_SL_EXPR, PROBE_ONCE, ProbedRelRs,
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_JOINALIASES, arr_get, cstr_u64, fd_get, fd_set,
    is_adaptive_routing_active, leaf, node_tags, p_bms_empty, p_lappend, p_list_len, p_list_nth,
    p_list_vec, pred, pred_full, void_op, with_cstr,
};
use super::pl_cte_tree::{make_int_const, make_tle, make_var, walk_children};

const ADAPTIVE_ROUTE_CTE_BASE: &str = "_sift_key_route";
const ADAPTIVE_SMALL_ALIAS: &str = "_sift_small";
const ADAPTIVE_LARGE_ALIAS: &str = "_sift_large";

unsafe extern "C" {
    fn sift_pt_pg_cb(
        ctx: *mut c_void,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: c_int,
        in_u64: *const u64,
        n_u64: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) fn adaptive_branch_rs(root: u64) -> u32 {
    if !is_adaptive_routing_active() || root == 0 {
        return 0;
    }
    let mut p = root;
    let max_steps = (fd_get(root, FD_PINFO_LEVEL) as usize).saturating_add(64);
    for _ in 0..max_steps {
        if p == 0 {
            break;
        }
        let parse = fd_get(p, FD_PINFO_PARSE);
        if parse != 0 {
            let rt = fd_get(parse, FD_Q_RTABLE);
            if p_list_len(rt) == 1 {
                let rte = p_list_nth(rt, 0);
                if fd_get(rte, FD_RTE_KIND) == PG_RTE_SUBQUERY {
                    let al = fd_get(rte, FD_RTE_ALIAS);
                    if al != 0 {
                        let an = fd_get(al, FD_ALIAS_NAME);
                        if an != 0 {
                            let s = cstr_u64(an);
                            let b = adaptive_branch_from_alias(&s);
                            if b != 0 {
                                return b;
                            }
                        }
                    }
                }
            }
        }
        p = fd_get(p, FD_PINFO_PARENT);
    }
    0
}

fn cte_name_used(ctes: u64, name: &str) -> bool {
    p_list_vec(ctes)
        .into_iter()
        .any(|cte| cstr_u64(fd_get(cte, FD_CTE_NAME)) == name)
}

fn unique_route_cte_name(plain_q: u64, alt_q: u64) -> Option<String> {
    let pc = fd_get(plain_q, FD_Q_CTES);
    let ac = fd_get(alt_q, FD_Q_CTES);
    if !cte_name_used(pc, ADAPTIVE_ROUTE_CTE_BASE) && !cte_name_used(ac, ADAPTIVE_ROUTE_CTE_BASE) {
        return Some(ADAPTIVE_ROUTE_CTE_BASE.to_owned());
    }
    for i in 1..64 {
        let cand = format!("{ADAPTIVE_ROUTE_CTE_BASE}_{i}");
        if !cte_name_used(pc, &cand) && !cte_name_used(ac, &cand) {
            return Some(cand);
        }
    }
    None
}

fn shift_lifted_cte_levels(node: u64, lifted: &[String], depth: i32) -> Result<(), SiftError> {
    if node == 0 {
        return Ok(());
    }
    void_op(13, &[])?;
    let (_, k, _) = node_tags(node);
    if k == NK_QUERY {
        let kids = walk_children(node, true, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES)?;
        for c in kids {
            shift_lifted_cte_levels(c, lifted, depth + 1)?;
        }
        return Ok(());
    }
    if k == NK_RTE {
        if fd_get(node, FD_RTE_KIND) == PG_RTE_CTE && fd_get(node, FD_RTE_SELF_REF) == 0 {
            let lvl = fd_get(node, FD_RTE_CTE_LVL) as i32;
            if lvl > depth
                || (lvl == depth
                    && lifted
                        .iter()
                        .any(|s| s == &cstr_u64(fd_get(node, FD_RTE_CTENAME))))
            {
                fd_set(node, FD_RTE_CTE_LVL, (lvl + 2) as u64)?;
            }
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        shift_lifted_cte_levels(c, lifted, depth)?;
    }
    Ok(())
}

fn tle_resname_node(tle: u64) -> Result<u64, SiftError> {
    let rn = fd_get(tle, FD_TE_RESNAME);
    if rn != 0 {
        pred(135, rn, 0, 0)
    } else {
        with_cstr("c", |s| pred(135, s, 0, 0))
    }
}

fn make_cte_rte_from_query(ctename: &str, cte_q: u64, ctelevelsup: u32) -> Result<u64, SiftError> {
    let rte = pred(120, 0, 0, 0)?;
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let nm = with_cstr(ctename, |s| pred(65, s, 0, 0))?;
    fd_set(rte, FD_RTE_CTENAME, nm)?;
    fd_set(rte, FD_RTE_CTE_LVL, u64::from(ctelevelsup))?;
    fd_set(rte, FD_RTE_SELF_REF, 0)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let (mut cnames, mut ctypes, mut cmods, mut ccolls) = (0u64, 0u64, 0u64, 0u64);
    for tle in p_list_vec(fd_get(cte_q, FD_Q_TLIST)) {
        if fd_get(tle, FD_TE_RESJUNK) != 0 {
            continue;
        }
        cnames = p_lappend(cnames, tle_resname_node(tle)?)?;
        let ti = pred_full(71, &[fd_get(tle, FD_TE_EXPR)])?;
        ctypes = pred(83, ctypes, ti[0], 0)?;
        cmods = pred(82, cmods, ti[1], 0)?;
        ccolls = pred(83, ccolls, ti[2], 0)?;
    }
    fd_set(rte, FD_RTE_COLTYPES, ctypes)?;
    fd_set(rte, FD_RTE_COLTYPMODS, cmods)?;
    fd_set(rte, FD_RTE_COLCOLLS, ccolls)?;
    let eref = with_cstr(ctename, |s| pred(134, s, cnames, 0))?;
    fd_set(rte, FD_RTE_EREF, eref)?;
    Ok(rte)
}

fn make_route_cte(route_name: &str, key_cte: u64, threshold: i64) -> Result<u64, SiftError> {
    let key_q = fd_get(key_cte, FD_CTE_QUERY);
    let key_name = cstr_u64(fd_get(key_cte, FD_CTE_NAME));
    let probe_q = pred(119, 0, 0, 0)?;
    fd_set(probe_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    let krte = make_cte_rte_from_query(&key_name, key_q, 2)?;
    fd_set(probe_q, FD_Q_RTABLE, p_lappend(0, krte)?)?;
    fd_set(
        probe_q,
        FD_Q_JOINTREE,
        pred(131, p_lappend(0, pred(138, 1, 0, 0)?)?, 0, 0)?,
    )?;
    let c1 = make_int_const(INT4OID, true, 1)?;
    fd_set(
        probe_q,
        FD_Q_TLIST,
        p_lappend(0, make_tle(c1, 1, None, false)?)?,
    )?;
    fd_set(
        probe_q,
        FD_Q_LIMIT_OFF,
        make_int_const(INT8OID, false, threshold)?,
    )?;
    fd_set(probe_q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT)?;

    let sl = pred(122, 0, 0, 0)?;
    fd_set(sl, FD_SL_TYPE, PG_SL_EXISTS)?;
    fd_set(sl, FD_SL_SUBSELECT, probe_q)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;

    let route_q = pred(119, 0, 0, 0)?;
    fd_set(route_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(route_q, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set(route_q, FD_Q_JOINTREE, pred(131, 0, 0, 0)?)?;
    fd_set(
        route_q,
        FD_Q_TLIST,
        p_lappend(0, make_tle(sl, 1, Some("use_scan"), false)?)?,
    )?;

    let rcte = pred(121, 0, 0, 0)?;
    let rnm = with_cstr(route_name, |s| pred(65, s, 0, 0))?;
    fd_set(rcte, FD_CTE_NAME, rnm)?;
    fd_set(rcte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
    fd_set(rcte, FD_CTE_QUERY, route_q)?;
    fd_set(rcte, FD_CTE_REFCOUNT, 2)?;
    fd_set(rcte, super::pl_cte_leaf::FD_CTE_LOC, (-1i32) as i64 as u64)?;
    Ok(rcte)
}

fn make_route_sublink(route_name: &str) -> Result<u64, SiftError> {
    let rte = pred(120, 0, 0, 0)?;
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let rnm = with_cstr(route_name, |s| pred(65, s, 0, 0))?;
    fd_set(rte, FD_RTE_CTENAME, rnm)?;
    fd_set(rte, FD_RTE_CTE_LVL, 2)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let us = with_cstr("use_scan", |s| pred(135, s, 0, 0))?;
    let eref = with_cstr(route_name, |s| pred(134, s, p_lappend(0, us)?, 0))?;
    fd_set(rte, FD_RTE_EREF, eref)?;
    fd_set(rte, FD_RTE_COLTYPES, pred(83, 0, u64::from(BOOLOID), 0)?)?;
    fd_set(
        rte,
        FD_RTE_COLTYPMODS,
        pred(82, 0, (-1i32) as i64 as u64, 0)?,
    )?;
    fd_set(rte, FD_RTE_COLCOLLS, pred(83, 0, 0, 0)?)?;

    let sub = pred(119, 0, 0, 0)?;
    fd_set(sub, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(sub, FD_Q_RTABLE, p_lappend(0, rte)?)?;
    fd_set(
        sub,
        FD_Q_JOINTREE,
        pred(131, p_lappend(0, pred(138, 1, 0, 0)?)?, 0, 0)?,
    )?;
    let v = make_var(1, 1, BOOLOID, -1, 0, 0)?;
    fd_set(
        sub,
        FD_Q_TLIST,
        p_lappend(0, make_tle(v, 1, Some("use_scan"), false)?)?,
    )?;

    let sl = pred(122, 0, 0, 0)?;
    fd_set(sl, FD_SL_TYPE, PG_SL_EXPR)?;
    fd_set(sl, FD_SL_SUBSELECT, sub)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;
    Ok(sl)
}

fn wrap_arm_query(inner: u64, alias_name: &str, gate_qual: u64) -> Result<u64, SiftError> {
    let arm = pred(119, 0, 0, 0)?;
    let rte = pred(120, 0, 0, 0)?;
    let mut colnames = 0u64;
    let mut tlist = 0u64;
    let mut attno = 0i16;
    for tle in p_list_vec(fd_get(inner, FD_Q_TLIST)) {
        if fd_get(tle, FD_TE_RESJUNK) != 0 {
            continue;
        }
        attno += 1;
        let rn = fd_get(tle, FD_TE_RESNAME);
        let sn = if rn != 0 {
            pred(135, rn, 0, 0)?
        } else {
            with_cstr("c", |s| pred(135, s, 0, 0))?
        };
        colnames = p_lappend(colnames, sn)?;
        let ti = pred_full(71, &[fd_get(tle, FD_TE_EXPR)])?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
        let out_te = pred_full(130, &[v, attno as i64 as u64, rn, 0])?[0];
        tlist = p_lappend(tlist, out_te)?;
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set(rte, FD_RTE_SUBQUERY, inner)?;
    fd_set(
        rte,
        FD_RTE_ALIAS,
        with_cstr(alias_name, |s| pred(134, s, 0, 0))?,
    )?;
    fd_set(
        rte,
        FD_RTE_EREF,
        with_cstr(alias_name, |s| pred(134, s, colnames, 0))?,
    )?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    fd_set(arm, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(arm, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set(arm, FD_Q_RTABLE, p_lappend(0, rte)?)?;
    fd_set(
        arm,
        FD_Q_JOINTREE,
        pred(131, p_lappend(0, pred(138, 1, 0, 0)?)?, gate_qual, 0)?,
    )?;
    fd_set(arm, FD_Q_TLIST, tlist)?;
    Ok(arm)
}

fn make_setop_arm_rte(arm: u64, alias_name: &str) -> Result<u64, SiftError> {
    let rte = pred(120, 0, 0, 0)?;
    let mut colnames = 0u64;
    for tle in p_list_vec(fd_get(arm, FD_Q_TLIST)) {
        if fd_get(tle, FD_TE_RESJUNK) == 0 {
            let rn = fd_get(tle, FD_TE_RESNAME);
            let sn = if rn != 0 {
                pred(135, rn, 0, 0)?
            } else {
                with_cstr("c", |s| pred(135, s, 0, 0))?
            };
            colnames = p_lappend(colnames, sn)?;
        }
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set(rte, FD_RTE_SUBQUERY, arm)?;
    fd_set(
        rte,
        FD_RTE_EREF,
        with_cstr(alias_name, |s| pred(134, s, colnames, 0))?,
    )?;
    fd_set(rte, FD_RTE_IN_FROM, 0)?;
    Ok(rte)
}

fn build_adaptive_query(
    plain_q: u64,
    alt_q: u64,
    key_idx: i32,
    threshold: i64,
) -> Result<u64, SiftError> {
    let Some(route_name) = unique_route_cte_name(plain_q, alt_q) else {
        return Ok(0);
    };
    let mut lifted_ctes = 0u64;
    let mut lifted_names = Vec::new();
    let plain_ctes = fd_get(plain_q, FD_Q_CTES);
    for i in 0..=key_idx {
        let cte = pred(63, p_list_nth(plain_ctes, i as usize), 0, 0)?;
        let rc = fd_get(cte, FD_CTE_REFCOUNT) as i32;
        if i == key_idx {
            fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
            fd_set(cte, FD_CTE_REFCOUNT, rc.max(3) as u64)?;
        } else {
            fd_set(cte, FD_CTE_REFCOUNT, (rc * 2).max(2) as u64)?;
        }
        lifted_ctes = p_lappend(lifted_ctes, cte)?;
        lifted_names.push(cstr_u64(fd_get(cte, FD_CTE_NAME)));
    }
    let key_cte = p_list_nth(lifted_ctes, key_idx as usize);
    lifted_ctes = p_lappend(
        lifted_ctes,
        make_route_cte(&route_name, key_cte, threshold)?,
    )?;

    let small_q = pred(63, plain_q, 0, 0)?;
    let large_q = pred(63, alt_q, 0, 0)?;
    for q in [small_q, large_q] {
        let tail = pred(80, fd_get(q, FD_Q_CTES), (key_idx + 1) as u64, 0)?;
        fd_set(q, FD_Q_CTES, tail)?;
        fd_set(q, FD_Q_SCLAUSE, 0)?;
        fd_set(q, FD_Q_DCLAUSE, 0)?;
        fd_set(q, FD_Q_HAS_DIST_ON, 0)?;
        fd_set(q, FD_Q_LIMIT_CNT, 0)?;
        fd_set(q, FD_Q_LIMIT_OFF, 0)?;
        fd_set(q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT)?;
        shift_lifted_cte_levels(q, &lifted_names, -1)?;
        let mut host = PgCteHost;
        run_move_readers(&mut host, PgPtr(q))?;
    }
    let not_sl = pred(
        132,
        PG_BOOL_NOT,
        p_lappend(0, make_route_sublink(&route_name)?)?,
        0,
    )?;
    let arm1 = wrap_arm_query(small_q, ADAPTIVE_SMALL_ALIAS, not_sl)?;
    let arm2 = wrap_arm_query(
        large_q,
        ADAPTIVE_LARGE_ALIAS,
        make_route_sublink(&route_name)?,
    )?;

    let setop = pred(123, 0, 0, 0)?;
    fd_set(setop, FD_SETOP_OP, PG_SETOP_UNION)?;
    fd_set(setop, FD_SETOP_ALL, 1)?;
    fd_set(setop, FD_SETOP_LARG, pred(138, 1, 0, 0)?)?;
    fd_set(setop, FD_SETOP_RARG, pred(138, 2, 0, 0)?)?;

    let adaptive = pred(119, 0, 0, 0)?;
    fd_set(adaptive, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(adaptive, FD_Q_QUERY_ID, fd_get(plain_q, FD_Q_QUERY_ID))?;
    fd_set(adaptive, FD_Q_CTES, lifted_ctes)?;
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?;
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?;
    fd_set(adaptive, FD_Q_RTABLE, p_lappend(p_lappend(0, r1)?, r2)?)?;
    fd_set(adaptive, FD_Q_JOINTREE, pred(131, 0, 0, 0)?)?;
    fd_set(adaptive, FD_Q_SETOPS, setop)?;

    let (mut ct, mut cm, mut cc, mut out_tl) = (0u64, 0u64, 0u64, 0u64);
    let mut attno = 0i16;
    for tle in p_list_vec(fd_get(plain_q, FD_Q_TLIST)) {
        if fd_get(tle, FD_TE_RESJUNK) != 0 {
            continue;
        }
        attno += 1;
        let ti = pred_full(71, &[fd_get(tle, FD_TE_EXPR)])?;
        ct = pred(83, ct, ti[0], 0)?;
        cm = pred(82, cm, ti[1], 0)?;
        cc = pred(83, cc, ti[2], 0)?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
        let ote = pred_full(
            130,
            &[v, attno as i64 as u64, fd_get(tle, FD_TE_RESNAME), 0],
        )?[0];
        fd_set(ote, FD_TE_SGREF, fd_get(tle, FD_TE_SGREF))?;
        out_tl = p_lappend(out_tl, ote)?;
    }
    fd_set(setop, FD_SETOP_COLTYPES, ct)?;
    fd_set(setop, FD_SETOP_COLTYPMODS, cm)?;
    fd_set(setop, FD_SETOP_COLCOLLS, cc)?;
    fd_set(adaptive, FD_Q_TLIST, out_tl)?;
    fd_set(
        adaptive,
        FD_Q_SCLAUSE,
        pred(63, fd_get(plain_q, FD_Q_SCLAUSE), 0, 0)?,
    )?;
    fd_set(
        adaptive,
        FD_Q_DCLAUSE,
        pred(63, fd_get(plain_q, FD_Q_DCLAUSE), 0, 0)?,
    )?;
    fd_set(
        adaptive,
        FD_Q_HAS_DIST_ON,
        fd_get(plain_q, FD_Q_HAS_DIST_ON),
    )?;
    fd_set(
        adaptive,
        FD_Q_LIMIT_CNT,
        pred(63, fd_get(plain_q, FD_Q_LIMIT_CNT), 0, 0)?,
    )?;
    fd_set(
        adaptive,
        FD_Q_LIMIT_OFF,
        pred(63, fd_get(plain_q, FD_Q_LIMIT_OFF), 0, 0)?,
    )?;
    fd_set(adaptive, FD_Q_LIMIT_OPT, fd_get(plain_q, FD_Q_LIMIT_OPT))?;
    Ok(adaptive)
}

struct AdaptiveHost {
    ac_ptr: u64,
}

impl PlanTailHost for AdaptiveHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: u64, d: i32) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        // SAFETY: `sift_pt_pg_cb` is a `SIFT_HOST_TRY`-guarded C callback; `out` has 4 slots.
        host_try_uninit(|eb| unsafe {
            sift_pt_pg_cb(
                self.ac_ptr as usize as *mut c_void,
                op,
                a,
                b,
                c,
                d,
                core::ptr::null(),
                0,
                out.as_mut_ptr(),
                eb,
            )
        })?;
        Ok(out)
    }

    fn mutate_children(&self, node: u64, new_children: &[u64]) -> Result<u64, SiftError> {
        super::pl_cte_tree::mut_apply(node, false, 0, new_children)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: u64,
        d: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        match op {
            1 => {
                if d == 1 {
                    out[0] = fd_get(a, FD_CTESCAN_ID);
                } else if d == 2 {
                    out[0] = fd_get(a, FD_PLAN_COST);
                    out[1] = fd_get(a, FD_PLAN_ROWS);
                } else {
                    let (_, _, pk) = node_tags(a);
                    let mut flags = 0u64;
                    if pk == 20 && (pred(61, a, 0, 0)? & 2) != 0 {
                        flags |= 1;
                    }
                    let rt = fd_get(a, FD_PLAN_RIGHT);
                    if pk == 3
                        && (fd_get(a, FD_NL_PARAMS) != 0
                            || (rt != 0 && !p_bms_empty(fd_get(rt, FD_PLAN_EXTPARAM))))
                    {
                        flags |= 2;
                    }
                    out[0] = flags;
                    out[1] = fd_get(a, FD_PLAN_LEFT);
                    out[2] = rt;
                    out[3] = match pk {
                        21 => fd_get(a, FD_APP_PLANS),
                        22 => fd_get(a, FD_MAPP_PLANS),
                        7 => fd_get(a, FD_SUBQ_SUBPLAN),
                        20 => fd_get(a, FD_CSCAN_PLANS),
                        _ => 0,
                    };
                }
            }
            2 => out[0] = fd_get(a, FD_PSTMT_TREE),
            3 => {
                let cname = cstr_u64(c);
                let pname = format!("CTE {cname}");
                let subplans = fd_get(a, FD_PSTMT_SUBPLANS);
                let nsub = p_list_len(subplans) as i32;
                for sp in p_list_vec(fd_get(b, FD_PLAN_INIT)) {
                    if fd_get(sp, FD_SP_SL_TYPE) == PG_SL_CTE {
                        let pn = fd_get(sp, FD_SP_NAME);
                        let pid = fd_get(sp, FD_SP_PLAN_ID) as i32;
                        if pn != 0 && pid >= 1 && pid <= nsub {
                            let s = cstr_u64(pn);
                            if s == pname || s == cname {
                                out[0] = p_list_nth(subplans, (pid - 1) as usize);
                                out[1] = pid as i64 as u64;
                                break;
                            }
                        }
                    }
                }
            }
            4 => out[0] = pred(153, self.ac_ptr, a, 0)?,
            5 => {
                let ctxs = leaf(13, &[4, self.ac_ptr])?;
                pred(67, ctxs[0], 0, 0)?;
                let probe_alt = pred(63, a, 0, 0)?;
                let mut host = PgCteHost;
                run_move_readers(&mut host, PgPtr(probe_alt))?;
                out[0] = leaf(13, &[2, self.ac_ptr, probe_alt, b])?[0];
            }
            6 => {
                let ctxs = leaf(13, &[4, self.ac_ptr])?;
                pred(67, ctxs[0], 0, 0)?;
                let adaptive = build_adaptive_query(a, b, d, c as i64)?;
                if adaptive != 0 {
                    let mut host = PgCteHost;
                    run_prune_materialized_outputs(&mut host, PgPtr(adaptive))?;
                    run_move_readers(&mut host, PgPtr(adaptive))?;
                }
                pred(67, ctxs[1], 0, 0)?;
                out[0] = adaptive;
            }
            7 => {
                let prev = ADAPTIVE_ROUTING_ACTIVE.swap(b != 0, Ordering::Relaxed);
                let res = leaf(13, &[3, self.ac_ptr, a]);
                ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
                out[0] = res?[0];
            }
            _ => {}
        }
        Ok(out)
    }
}

pub(crate) fn try_adaptive_key_plan_rs(
    ac_ptr: u64,
    parse: u64,
    alt_snap: u64,
    plain: u64,
    rewritten: u64,
) -> Result<u64, SiftError> {
    let host = AdaptiveHost { ac_ptr };
    run_try_adaptive_key_plan(&host, parse, alt_snap, plain, rewritten)
}

// =========================================================================
// Probe-once relation stats hook state machine (replaces agg_plan_pl_cte_b.c)
// =========================================================================

pub(crate) fn probe_once_begin_rs() -> Result<bool, SiftError> {
    let already = PROBE_ONCE.with(|p| p.borrow().active);
    if already {
        return Ok(false);
    }
    let mcxt = pred(66, 0, 0, 0)?;
    let prev = leaf(13, &[9, 1, 0])?[0];
    PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        st.active = true;
        st.prev_hook = prev;
        st.mcxt = mcxt;
        st.subquery_vardata = 0;
        st.subquery_root = 0;
        st.probed.clear();
    });
    Ok(true)
}

pub(crate) fn probe_once_open_rs() -> bool {
    PROBE_ONCE.with(|p| p.borrow().active)
}

pub(crate) fn probe_once_end_rs(opened_before: bool) -> Result<(), SiftError> {
    let prev = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if opened_before || !st.active {
            return None;
        }
        let ph = st.prev_hook;
        st.active = false;
        st.prev_hook = 0;
        st.mcxt = 0;
        st.subquery_vardata = 0;
        st.subquery_root = 0;
        st.probed.clear();
        Some(ph)
    });
    if let Some(ph) = prev {
        leaf(13, &[9, 0, ph])?;
    }
    Ok(())
}

fn rel_for_rte_rs(root: u64, rte: u64) -> u64 {
    if root == 0 {
        return 0;
    }
    let rtes = fd_get(root, FD_PINFO_RTES);
    let rels = fd_get(root, FD_PINFO_RELS);
    let sz = fd_get(root, FD_PINFO_NRELS) as usize;
    if rtes == 0 || rels == 0 {
        return 0;
    }
    for rti in 1..sz {
        if arr_get(rtes, 8, rti as u64, false) == rte {
            let r = arr_get(rels, 8, rti as u64, false);
            if r != 0 {
                return r;
            }
        }
    }
    0
}

fn shadow_rel_for_rs(relid: u32, root: u64, rel: u64, mcxt: u64) -> Result<u64, SiftError> {
    let existing = PROBE_ONCE.with(|p| {
        p.borrow().probed.get(&relid).and_then(|pr| {
            pr.shadows
                .iter()
                .find(|&&(rt, rl, _)| rt == root && rl == rel)
                .map(|&(_, _, sh)| sh)
        })
    });
    let sizes = pred(151, 0, 0, 0)?;
    let rel_sz = sizes & 0xffff;
    let idx_sz = (sizes >> 16) & 0xffff;
    if let Some(sh) = existing {
        let il = fd_get(sh, FD_REL_IDXLIST);
        pred(150, sh, rel, rel_sz)?;
        fd_set(sh, FD_REL_IDXLIST, il)?;
        return Ok(sh);
    }
    let old = pred(67, mcxt, 0, 0)?;
    let res = (|| -> Result<u64, SiftError> {
        let sh = pred(64, rel_sz, 0, 0)?;
        pred(150, sh, rel, rel_sz)?;
        fd_set(sh, FD_REL_IDXLIST, 0)?;
        let mut il = 0u64;
        for idx in p_list_vec(fd_get(rel, FD_REL_IDXLIST)) {
            if fd_get(idx, FD_IDXOPT_UNIQUE) != 0
                && fd_get(idx, FD_IDXOPT_NKEYCOLS) == 1
                && fd_get(idx, FD_IDXOPT_INDPRED) == 0
            {
                let u = pred(64, idx_sz, 0, 0)?;
                pred(150, u, idx, idx_sz)?;
                let key = pred(64, 4, 0, 0)?;
                let k0 = arr_get(fd_get(idx, FD_IDXOPT_KEYS), 4, 0, true);
                leaf(5, &[key, 4, 0, 1, k0])?;
                fd_set(u, FD_IDXOPT_KEYS, key)?;
                fd_set(u, FD_IDXOPT_SORTOPFAM, 0)?;
                fd_set(u, FD_IDXOPT_HYPO, 1)?;
                il = p_lappend(il, u)?;
            }
        }
        fd_set(sh, FD_REL_IDXLIST, il)?;
        Ok(sh)
    })();
    let _ = pred(67, old, 0, 0);
    let sh = res?;
    PROBE_ONCE.with(|p| {
        if let Some(pr) = p.borrow_mut().probed.get_mut(&relid) {
            pr.shadows.push((root, rel, sh));
        }
    });
    Ok(sh)
}

pub(crate) fn probe_once_stats_hook_rs(
    root: u64,
    rte: u64,
    attnum: i16,
    vardata: u64,
) -> Result<bool, SiftError> {
    let prev = PROBE_ONCE.with(|p| p.borrow().prev_hook);
    if prev != 0 && pred_full(154, &[prev, root, rte, attnum as i64 as u64, vardata])?[0] != 0 {
        return Ok(true);
    }
    let rk = fd_get(rte, FD_RTE_KIND);
    if (rk == PG_RTE_SUBQUERY && fd_get(rte, FD_RTE_INH) == 0)
        || (rk == PG_RTE_CTE && fd_get(rte, FD_RTE_SELF_REF) == 0)
    {
        PROBE_ONCE.with(|p| {
            let mut st = p.borrow_mut();
            st.subquery_vardata = vardata;
            st.subquery_root = root;
        });
        return Ok(false);
    }
    let (from_subq, mcxt) = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        let fs = vardata == st.subquery_vardata && root != st.subquery_root;
        st.subquery_vardata = 0;
        st.subquery_root = 0;
        (fs, st.mcxt)
    });
    if from_subq || rk != PG_RTE_RELATION || attnum <= 0 {
        return Ok(false);
    }
    let rel = rel_for_rte_rs(root, rte);
    if rel == 0 {
        return Ok(false);
    }
    let has_ordered = p_list_vec(fd_get(rel, FD_REL_IDXLIST))
        .into_iter()
        .any(|idx| fd_get(idx, FD_IDXOPT_SORTOPFAM) != 0 && fd_get(idx, FD_IDXOPT_INDPRED) == 0);
    if !has_ordered {
        return Ok(false);
    }
    let relid = fd_get(rte, FD_RTE_RELID) as u32;
    let is_first = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        let en = st.probed.entry(relid).or_insert_with(|| ProbedRelRs {
            first_rel: rel,
            shadows: Vec::new(),
        });
        en.first_rel == rel
    });
    if is_first {
        return Ok(false);
    }
    if fd_get(vardata, FD_VSD_REL) == rel {
        let sh = shadow_rel_for_rs(relid, root, rel, mcxt)?;
        fd_set(vardata, FD_VSD_REL, sh)?;
    }
    leaf(13, &[11, rte, vardata, attnum as i64 as u64])?;
    Ok(true)
}
