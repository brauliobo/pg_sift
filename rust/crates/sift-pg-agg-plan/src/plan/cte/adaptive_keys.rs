#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::{
    ADAPTIVE_ROUTING_ACTIVE, FD_ALIAS_NAME, FD_APP_PLANS, FD_CSCAN_PLANS, FD_CTE_MAT, FD_CTE_NAME,
    FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_CTESCAN_ID, FD_IDXOPT_HYPO, FD_IDXOPT_INDPRED,
    FD_IDXOPT_KEYS, FD_IDXOPT_NKEYCOLS, FD_IDXOPT_SORTOPFAM, FD_IDXOPT_UNIQUE, FD_MAPP_PLANS,
    FD_NL_PARAMS, FD_PINFO_LEVEL, FD_PINFO_NRELS, FD_PINFO_PARENT, FD_PINFO_PARSE, FD_PINFO_RELS,
    FD_PINFO_RTES, FD_PLAN_COST, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT, FD_PLAN_RIGHT,
    FD_PLAN_ROWS, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE,
    FD_Q_HAS_DIST_ON, FD_Q_HAS_SUBLINKS, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF,
    FD_Q_LIMIT_OPT, FD_Q_QUERY_ID, FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS, FD_Q_TLIST,
    FD_REL_IDXLIST, FD_RTE_ALIAS, FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS,
    FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM, FD_RTE_KIND, FD_RTE_SELF_REF,
    FD_RTE_SUBQUERY, FD_SET_COMBINE_ALL, FD_SET_COMBINE_COLCOLLS, FD_SET_COMBINE_COLTYPES,
    FD_SET_COMBINE_COLTYPMODS, FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG,
    FD_SL_LOC, FD_SL_SUBSELECT, FD_SL_TYPE, FD_SP_NAME, FD_SP_PLAN_ID, FD_SP_SL_TYPE,
    FD_SUBQ_SUBPLAN, FD_TE_RESNAME, FD_TE_SGREF, FD_VSD_REL, NK_QUERY, NK_RTE, PG_BOOL_NOT,
    PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_LIMIT_COUNT, PG_RTE_CTE, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_SET_COMBINE_UNION, PG_SL_CTE, PG_SL_EXISTS, PG_SL_EXPR, PROBE_ONCE, ProbedRelRs,
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_JOINALIASES, arr_get, arr_set, cstr_u64, fd_get, fd_set,
    is_adaptive_routing_active, node_tags, p_bms_empty, p_lappend, p_list_len, p_list_nth,
    p_list_vec, with_cstr,
};
use crate::plan::cte::tree::{make_int_const, make_tle, make_var, walk_children};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use core::sync::atomic::Ordering;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_host::SiftError;
use sift_plan_ir::cte::projection_driver::run_prune_materialized_outputs;
use sift_plan_ir::cte::scan_driver::run_move_readers;
use sift_plan_ir::pg_ast::PgPtr;
use sift_planner::analytical_plan::adaptive_branch_from_alias;
const ADAPTIVE_ROUTE_CTE_BASE: &str = "_sift_key_route";
const ADAPTIVE_SMALL_ALIAS: &str = "_sift_small";
const ADAPTIVE_LARGE_ALIAS: &str = "_sift_large";
pub fn adaptive_branch_rs(root: u64) -> u32 {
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
            let rt = read::query_rtable(parse);
            if p_list_len(rt) == 1 {
                let rte = p_list_nth(rt, 0);
                if read::rte_kind(rte) == PG_RTE_SUBQUERY {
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
        .any(|cte| crate::plan::cte::leaf::cstr_eq_str(fd_get(cte, FD_CTE_NAME), name))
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
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(node);
    if k == NK_QUERY {
        let kids = walk_children(node, true, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES)?;
        for c in kids {
            shift_lifted_cte_levels(c, lifted, depth + 1)?;
        }
        return Ok(());
    }
    if k == NK_RTE {
        if read::rte_kind(node) == PG_RTE_CTE && fd_get(node, FD_RTE_SELF_REF) == 0 {
            let lvl = fd_get(node, FD_RTE_CTE_LVL) as i32;
            if lvl > depth
                || (lvl == depth
                    && lifted.iter().any(|s| {
                        crate::plan::cte::leaf::cstr_eq_str(fd_get(node, FD_RTE_CTENAME), s)
                    }))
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
        expressions::make_string(pg_ptr(rn)).map(ptr_u)
    } else {
        with_cstr("c", |s| expressions::make_string(pg_ptr(s)).map(ptr_u))
    }
}
fn make_cte_rte_from_query(ctename: &str, cte_q: u64, ctelevelsup: u32) -> Result<u64, SiftError> {
    let rte = ptr_u(expressions::new_rte()?);
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let nm = with_cstr(ctename, |s| expressions::copy_string(s))?;
    fd_set(rte, FD_RTE_CTENAME, nm)?;
    fd_set(rte, FD_RTE_CTE_LVL, u64::from(ctelevelsup))?;
    fd_set(rte, FD_RTE_SELF_REF, 0)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let mut cnames = 0;
    let [mut ctypes, mut cmods, mut ccolls] = [PgPtr::default(); 3];
    for tle in p_list_vec(read::query_target_list(cte_q)) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        cnames = p_lappend(cnames, tle_resname_node(tle)?)?;
        let ti = expressions::expression_info(pg_ptr(read::tle_expr(tle)))?;
        ctypes = expressions::append_oid(ctypes, ti[0])?;
        cmods = expressions::append_int(cmods, ti[1])?;
        ccolls = expressions::append_oid(ccolls, ti[2])?;
    }
    fd_set(rte, FD_RTE_COLTYPES, ptr_u(ctypes))?;
    fd_set(rte, FD_RTE_COLTYPMODS, ptr_u(cmods))?;
    fd_set(rte, FD_RTE_COLCOLLS, ptr_u(ccolls))?;
    let eref = with_cstr(ctename, |s| {
        expressions::make_alias(pg_ptr(s), pg_ptr(cnames)).map(ptr_u)
    })?;
    fd_set(rte, FD_RTE_EREF, eref)?;
    Ok(rte)
}
fn make_route_cte(route_name: &str, key_cte: u64, threshold: i64) -> Result<u64, SiftError> {
    let key_q = fd_get(key_cte, FD_CTE_QUERY);
    let key_name = cstr_u64(fd_get(key_cte, FD_CTE_NAME));
    let probe_q = ptr_u(expressions::new_query()?);
    fd_set(probe_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    let krte = make_cte_rte_from_query(&key_name, key_q, 2)?;
    fd_set(probe_q, FD_Q_RTABLE, p_lappend(0, krte)?)?;
    fd_set(
        probe_q,
        FD_Q_JOINTREE,
        ptr_u(expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            Default::default(),
        )?),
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
    let sl = ptr_u(expressions::new_sublink()?);
    fd_set(sl, FD_SL_TYPE, PG_SL_EXISTS)?;
    fd_set(sl, FD_SL_SUBSELECT, probe_q)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;
    let route_q = ptr_u(expressions::new_query()?);
    fd_set(route_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(route_q, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set(
        route_q,
        FD_Q_JOINTREE,
        ptr_u(expressions::from_expr(
            Default::default(),
            Default::default(),
        )?),
    )?;
    fd_set(
        route_q,
        FD_Q_TLIST,
        p_lappend(0, make_tle(sl, 1, Some("use_scan"), false)?)?,
    )?;
    let rcte = ptr_u(expressions::new_cte()?);
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s))?;
    fd_set(rcte, FD_CTE_NAME, rnm)?;
    fd_set(rcte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
    fd_set(rcte, FD_CTE_QUERY, route_q)?;
    fd_set(rcte, FD_CTE_REFCOUNT, 2)?;
    fd_set(
        rcte,
        crate::plan::cte::leaf::FD_CTE_LOC,
        (-1i32) as i64 as u64,
    )?;
    Ok(rcte)
}
fn make_route_sublink(route_name: &str) -> Result<u64, SiftError> {
    let rte = ptr_u(expressions::new_rte()?);
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s))?;
    fd_set(rte, FD_RTE_CTENAME, rnm)?;
    fd_set(rte, FD_RTE_CTE_LVL, 2)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let us = with_cstr("use_scan", |s| {
        expressions::make_string(pg_ptr(s)).map(ptr_u)
    })?;
    let eref = with_cstr(route_name, |s| {
        expressions::make_alias(pg_ptr(s), pg_ptr(p_lappend(0, us)?)).map(ptr_u)
    })?;
    fd_set(rte, FD_RTE_EREF, eref)?;
    fd_set(
        rte,
        FD_RTE_COLTYPES,
        ptr_u(expressions::append_oid(
            Default::default(),
            u64::from(BOOLOID),
        )?),
    )?;
    fd_set(
        rte,
        FD_RTE_COLTYPMODS,
        ptr_u(expressions::append_int(
            Default::default(),
            (-1i32) as i64 as u64,
        )?),
    )?;
    fd_set(
        rte,
        FD_RTE_COLCOLLS,
        ptr_u(expressions::append_oid(Default::default(), 0)?),
    )?;
    let sub = ptr_u(expressions::new_query()?);
    fd_set(sub, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(sub, FD_Q_RTABLE, p_lappend(0, rte)?)?;
    fd_set(
        sub,
        FD_Q_JOINTREE,
        ptr_u(expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            Default::default(),
        )?),
    )?;
    let v = make_var(1, 1, BOOLOID, -1, 0, 0)?;
    fd_set(
        sub,
        FD_Q_TLIST,
        p_lappend(0, make_tle(v, 1, Some("use_scan"), false)?)?,
    )?;
    let sl = ptr_u(expressions::new_sublink()?);
    fd_set(sl, FD_SL_TYPE, PG_SL_EXPR)?;
    fd_set(sl, FD_SL_SUBSELECT, sub)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;
    Ok(sl)
}
fn wrap_arm_query(inner: u64, alias_name: &str, gate_qual: u64) -> Result<u64, SiftError> {
    let arm = ptr_u(expressions::new_query()?);
    let rte = ptr_u(expressions::new_rte()?);
    let (mut colnames, mut tlist, mut attno) = (0u64, 0u64, 0i16);
    for tle in p_list_vec(read::query_target_list(inner)) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let rn = fd_get(tle, FD_TE_RESNAME);
        let sn = if rn != 0 {
            ptr_u(expressions::make_string(pg_ptr(rn))?)
        } else {
            with_cstr("c", |s| expressions::make_string(pg_ptr(s)).map(ptr_u))?
        };
        colnames = p_lappend(colnames, sn)?;
        let ti = expressions::expression_info(pg_ptr(read::tle_expr(tle)))?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
        let out_te = ptr_u(expressions::target_entry(
            pg_ptr(v),
            attno as i64 as u64,
            pg_ptr(rn),
            0,
        )?);
        tlist = p_lappend(tlist, out_te)?;
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set(rte, FD_RTE_SUBQUERY, inner)?;
    fd_set(
        rte,
        FD_RTE_ALIAS,
        with_cstr(alias_name, |s| {
            expressions::make_alias(pg_ptr(s), Default::default()).map(ptr_u)
        })?,
    )?;
    fd_set(
        rte,
        FD_RTE_EREF,
        with_cstr(alias_name, |s| {
            expressions::make_alias(pg_ptr(s), pg_ptr(colnames)).map(ptr_u)
        })?,
    )?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    fd_set(arm, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(arm, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set(arm, FD_Q_RTABLE, p_lappend(0, rte)?)?;
    fd_set(
        arm,
        FD_Q_JOINTREE,
        ptr_u(expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            pg_ptr(gate_qual),
        )?),
    )?;
    fd_set(arm, FD_Q_TLIST, tlist)?;
    Ok(arm)
}
fn make_setop_arm_rte(arm: u64, alias_name: &str) -> Result<u64, SiftError> {
    let rte = ptr_u(expressions::new_rte()?);
    let mut colnames = 0u64;
    for tle in p_list_vec(read::query_target_list(arm)) {
        if read::tle_resjunk(tle) == 0 {
            let rn = fd_get(tle, FD_TE_RESNAME);
            let sn = if rn != 0 {
                ptr_u(expressions::make_string(pg_ptr(rn))?)
            } else {
                with_cstr("c", |s| expressions::make_string(pg_ptr(s)).map(ptr_u))?
            };
            colnames = p_lappend(colnames, sn)?;
        }
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set(rte, FD_RTE_SUBQUERY, arm)?;
    fd_set(
        rte,
        FD_RTE_EREF,
        with_cstr(alias_name, |s| {
            expressions::make_alias(pg_ptr(s), pg_ptr(colnames)).map(ptr_u)
        })?,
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
        let cte = ptr_u(expressions::copy_node(pg_ptr(p_list_nth(
            plain_ctes, i as usize,
        )))?);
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
    let small_q = ptr_u(expressions::copy_node(pg_ptr(plain_q))?);
    let large_q = ptr_u(expressions::copy_node(pg_ptr(alt_q))?);
    for q in [small_q, large_q] {
        let tail = ptr_u(expressions::copy_tail(
            pg_ptr(fd_get(q, FD_Q_CTES)),
            (key_idx + 1) as u64,
        )?);
        fd_set(q, FD_Q_CTES, tail)?;
        fd_set(q, FD_Q_SCLAUSE, 0)?;
        fd_set(q, FD_Q_DCLAUSE, 0)?;
        fd_set(q, FD_Q_HAS_DIST_ON, 0)?;
        fd_set(q, FD_Q_LIMIT_CNT, 0)?;
        fd_set(q, FD_Q_LIMIT_OFF, 0)?;
        fd_set(q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT)?;
        shift_lifted_cte_levels(q, &lifted_names, -1)?;
        let mut host = PgCteHost;
        run_move_readers(&mut host, pg_ptr(q))?;
    }
    let not_sl = ptr_u(expressions::bool_expr(
        PG_BOOL_NOT,
        pg_ptr(p_lappend(0, make_route_sublink(&route_name)?)?),
    )?);
    let arm1 = wrap_arm_query(small_q, ADAPTIVE_SMALL_ALIAS, not_sl)?;
    let arm2 = wrap_arm_query(
        large_q,
        ADAPTIVE_LARGE_ALIAS,
        make_route_sublink(&route_name)?,
    )?;
    let setop = ptr_u(expressions::new_set_operation()?);
    fd_set(setop, FD_SET_COMBINE_OP, PG_SET_COMBINE_UNION)?;
    fd_set(setop, FD_SET_COMBINE_ALL, 1)?;
    fd_set(setop, FD_SET_COMBINE_LARG, checks::range_ref(1)?)?;
    fd_set(setop, FD_SET_COMBINE_RARG, checks::range_ref(2)?)?;
    let adaptive = ptr_u(expressions::new_query()?);
    fd_set(adaptive, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(adaptive, FD_Q_QUERY_ID, fd_get(plain_q, FD_Q_QUERY_ID))?;
    fd_set(adaptive, FD_Q_CTES, lifted_ctes)?;
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?;
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?;
    fd_set(adaptive, FD_Q_RTABLE, p_lappend(p_lappend(0, r1)?, r2)?)?;
    fd_set(
        adaptive,
        FD_Q_JOINTREE,
        ptr_u(expressions::from_expr(
            Default::default(),
            Default::default(),
        )?),
    )?;
    fd_set(adaptive, FD_Q_SETOPS, setop)?;
    let [mut ct, mut cm, mut cc] = [PgPtr::default(); 3];
    let mut out_tl = 0;
    let mut attno = 0i16;
    for tle in p_list_vec(read::query_target_list(plain_q)) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let ti = expressions::expression_info(pg_ptr(read::tle_expr(tle)))?;
        ct = expressions::append_oid(ct, ti[0])?;
        cm = expressions::append_int(cm, ti[1])?;
        cc = expressions::append_oid(cc, ti[2])?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)?;
        let ote = ptr_u(expressions::target_entry(
            pg_ptr(v),
            attno as i64 as u64,
            pg_ptr(fd_get(tle, FD_TE_RESNAME)),
            0,
        )?);
        fd_set(ote, FD_TE_SGREF, fd_get(tle, FD_TE_SGREF))?;
        out_tl = p_lappend(out_tl, ote)?;
    }
    fd_set(setop, FD_SET_COMBINE_COLTYPES, ptr_u(ct))?;
    fd_set(setop, FD_SET_COMBINE_COLTYPMODS, ptr_u(cm))?;
    fd_set(setop, FD_SET_COMBINE_COLCOLLS, ptr_u(cc))?;
    fd_set(adaptive, FD_Q_TLIST, out_tl)?;
    for field in [FD_Q_SCLAUSE, FD_Q_DCLAUSE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF] {
        let copied = expressions::copy_node(pg_ptr(fd_get(plain_q, field)))?;
        fd_set(adaptive, field, ptr_u(copied))?;
    }
    fd_set(
        adaptive,
        FD_Q_HAS_DIST_ON,
        fd_get(plain_q, FD_Q_HAS_DIST_ON),
    )?;
    fd_set(adaptive, FD_Q_LIMIT_OPT, fd_get(plain_q, FD_Q_LIMIT_OPT))?;
    Ok(adaptive)
}
fn adaptive_ext(
    ac_ptr: u64,
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    d: i32,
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
                if pk == 20 && (expressions::scan_flags(a)? & 2) != 0 {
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
        4 => out[0] = expressions::runs_agg(ac_ptr, a)?,
        5 => {
            let ctxs = cte::plan(&[4, ac_ptr, 0, 0, 0, 0, 0, 0])?;
            expressions::switch_context(ctxs[0])?;
            let probe_alt = ptr_u(expressions::copy_node(pg_ptr(a))?);
            let mut host = PgCteHost;
            run_move_readers(&mut host, pg_ptr(probe_alt))?;
            out[0] = cte::plan(&[2, ac_ptr, probe_alt, b, 0, 0, 0, 0])?[0];
        }
        6 => {
            let ctxs = cte::plan(&[4, ac_ptr, 0, 0, 0, 0, 0, 0])?;
            expressions::switch_context(ctxs[0])?;
            let adaptive = build_adaptive_query(a, b, d, c as i64)?;
            if adaptive != 0 {
                let mut host = PgCteHost;
                run_prune_materialized_outputs(&mut host, pg_ptr(adaptive))?;
                run_move_readers(&mut host, pg_ptr(adaptive))?;
            }
            expressions::switch_context(ctxs[1])?;
            out[0] = adaptive;
        }
        7 => {
            let prev = ADAPTIVE_ROUTING_ACTIVE.swap(b != 0, Ordering::Relaxed);
            let res = cte::plan(&[3, ac_ptr, a, 0, 0, 0, 0, 0]);
            ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
            out[0] = res?[0];
        }
        _ => {}
    }
    Ok(out)
}
pub fn try_adaptive_key_plan_rs(
    ac_ptr: u64,
    parse: u64,
    alt_snap: u64,
    plain: u64,
    rewritten: u64,
) -> Result<u64, SiftError> {
    let _ext = PtRestHost::bind(|op, a, b, c, d, _, _| adaptive_ext(ac_ptr, op, a, b, c, d));
    let host = PtRestHost::new(&_ext);
    run_try_adaptive_key_plan(&host, parse, alt_snap, plain, rewritten)
}
pub fn probe_once_begin_rs() -> Result<bool, SiftError> {
    let already = PROBE_ONCE.with(|p| p.borrow().active);
    if already {
        return Ok(false);
    }
    let mcxt = expressions::current_context()?;
    let prev = cte::plan(&[9, 1, 0, 0, 0, 0, 0, 0])?[0];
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
pub fn probe_once_open_rs() -> bool {
    PROBE_ONCE.with(|p| p.borrow().active)
}
pub fn probe_once_end_rs(opened_before: bool) -> Result<(), SiftError> {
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
        cte::plan(&[9, 0, ph, 0, 0, 0, 0, 0])?;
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
    let sizes = expressions::plan_sizes()?;
    let rel_sz = sizes & 0xffff;
    let idx_sz = (sizes >> 16) & 0xffff;
    if let Some(sh) = existing {
        let il = fd_get(sh, FD_REL_IDXLIST);
        expressions::copy_bytes(sh, rel, rel_sz)?;
        fd_set(sh, FD_REL_IDXLIST, il)?;
        return Ok(sh);
    }
    let old = expressions::switch_context(mcxt)?;
    let res = (|| -> Result<u64, SiftError> {
        let sh = expressions::alloc_zero(rel_sz)?;
        expressions::copy_bytes(sh, rel, rel_sz)?;
        fd_set(sh, FD_REL_IDXLIST, 0)?;
        let mut il = 0u64;
        for idx in p_list_vec(fd_get(rel, FD_REL_IDXLIST)) {
            if fd_get(idx, FD_IDXOPT_UNIQUE) != 0
                && fd_get(idx, FD_IDXOPT_NKEYCOLS) == 1
                && fd_get(idx, FD_IDXOPT_INDPRED) == 0
            {
                let u = expressions::alloc_zero(idx_sz)?;
                expressions::copy_bytes(u, idx, idx_sz)?;
                let key = expressions::alloc_zero(4)?;
                let k0 = arr_get(fd_get(idx, FD_IDXOPT_KEYS), 4, 0, true);
                arr_set(key, 4, 0, k0)?;
                fd_set(u, FD_IDXOPT_KEYS, key)?;
                fd_set(u, FD_IDXOPT_SORTOPFAM, 0)?;
                fd_set(u, FD_IDXOPT_HYPO, 1)?;
                il = p_lappend(il, u)?;
            }
        }
        fd_set(sh, FD_REL_IDXLIST, il)?;
        Ok(sh)
    })();
    let _ = expressions::switch_context(old);
    let sh = res?;
    PROBE_ONCE.with(|p| {
        if let Some(pr) = p.borrow_mut().probed.get_mut(&relid) {
            pr.shadows.push((root, rel, sh));
        }
    });
    Ok(sh)
}
pub fn probe_once_stats_hook_rs(
    root: u64,
    rte: u64,
    attnum: i16,
    vardata: u64,
) -> Result<bool, SiftError> {
    let rk = read::rte_kind(rte);
    let is_subq_or_cte = (rk == PG_RTE_SUBQUERY && read::rte_inh(rte) == 0)
        || (rk == PG_RTE_CTE && read::rte_self_reference(rte) == 0);
    enum Action {
        Prev(u64),
        Done,
        Proceed(u64),
    }
    let action = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if st.prev_hook != 0 {
            return Action::Prev(st.prev_hook);
        }
        if is_subq_or_cte {
            st.subquery_vardata = vardata;
            st.subquery_root = root;
            return Action::Done;
        }
        let from_subq = vardata == st.subquery_vardata && root != st.subquery_root;
        st.subquery_vardata = 0;
        st.subquery_root = 0;
        if from_subq || rk != PG_RTE_RELATION || attnum <= 0 {
            return Action::Done;
        }
        Action::Proceed(st.mcxt)
    });
    let mcxt = match action {
        Action::Prev(prev) => {
            if expressions::relation_stats(prev, root, rte, attnum as i64 as u64, vardata)? != 0 {
                return Ok(true);
            }
            if is_subq_or_cte {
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
            mcxt
        }
        Action::Done => return Ok(false),
        Action::Proceed(mcxt) => mcxt,
    };
    let rel = rel_for_rte_rs(root, rte);
    if rel == 0 {
        return Ok(false);
    }
    let indexes = read::relopt_indexlist(rel);
    let has_ordered = (0..p_list_len(indexes)).any(|i| {
        let idx = p_list_nth(indexes, i);
        fd_get(idx, FD_IDXOPT_SORTOPFAM) != 0 && fd_get(idx, FD_IDXOPT_INDPRED) == 0
    });
    if !has_ordered {
        return Ok(false);
    }
    let relid = read::rte_relid(rte) as u32;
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
    cte::plan(&[11, rte, vardata, attnum as i64 as u64, 0, 0, 0, 0])?;
    Ok(true)
}
