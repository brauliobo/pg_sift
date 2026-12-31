#![cfg(feature = "host-pg")]
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::{
    ADAPTIVE_ROUTING_ACTIVE, FD_ALIAS_NAME, FD_APP_PLANS, FD_CSCAN_PLANS, FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY,
    FD_CTE_REFCOUNT, FD_CTESCAN_ID, FD_IDXOPT_HYPO, FD_IDXOPT_INDPRED, FD_IDXOPT_KEYS, FD_IDXOPT_NKEYCOLS,
    FD_IDXOPT_SORTOPFAM, FD_IDXOPT_UNIQUE, FD_MAPP_PLANS, FD_NL_PARAMS, FD_PINFO_LEVEL, FD_PINFO_PARENT,
    FD_PINFO_PARSE, FD_PLAN_COST, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT, FD_PLAN_RIGHT, FD_PLAN_ROWS,
    FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE, FD_Q_HAS_DIST_ON, FD_Q_HAS_SUBLINKS,
    FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_LIMIT_OPT, FD_Q_QUERY_ID, FD_Q_RTABLE, FD_Q_SCLAUSE,
    FD_Q_SETOPS, FD_Q_TLIST, FD_REL_IDXLIST, FD_RTE_ALIAS, FD_RTE_COLCOLLS, FD_RTE_COLTYPES, FD_RTE_COLTYPMODS,
    FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM, FD_RTE_KIND, FD_RTE_SELF_REF, FD_RTE_SUBQUERY,
    FD_SET_COMBINE_ALL, FD_SET_COMBINE_COLCOLLS, FD_SET_COMBINE_COLTYPES, FD_SET_COMBINE_COLTYPMODS,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_SL_LOC, FD_SL_SUBSELECT, FD_SL_TYPE, FD_SP_NAME,
    FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN, FD_TE_RESNAME, FD_TE_SGREF, NK_QUERY, NK_RTE, PG_BOOL_NOT,
    PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_LIMIT_COUNT, PG_RTE_CTE, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_SET_COMBINE_UNION, PG_SL_CTE, PG_SL_EXISTS, PG_SL_EXPR, PROBE_ONCE, ProbedRelRs, QTW_EXAMINE_RTES_BEFORE,
    QTW_IGNORE_JOINALIASES, arr_get, arr_set, cstr_string, fd_get, fd_ptr, fd_set, fd_set_ptr,
    is_adaptive_routing_active, node_tags, p_bms_empty, p_lappend, p_list_len, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::stats_slot::{StatsSlot, probe_once_relation_stats};
use crate::plan::cte::tree::{make_int_const, make_tle, make_var, walk_children};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use crate::plan::join::pg::u64_p;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as pg_sys;
use sift_plan_ir::cte::projection_driver::run_prune_materialized_outputs;
use sift_plan_ir::cte::scan_driver::run_move_readers;
use sift_plan_ir::pg_ast::PgPtr;

const ADAPTIVE_ROUTE_CTE_BASE: &str = "_sift_key_route";
const ADAPTIVE_SMALL_ALIAS: &str = "_sift_small";
const ADAPTIVE_LARGE_ALIAS: &str = "_sift_large";

pub fn adaptive_branch_rs(root: *mut PgNode) -> u32 {
    if !is_adaptive_routing_active() || root.is_null() {
        return 0;
    }
    let mut p = root;
    let max_steps = (fd_get(root, FD_PINFO_LEVEL) as usize).saturating_add(64);
    for _ in 0..max_steps {
        if p.is_null() {
            break;
        }
        let parse = fd_ptr(p, FD_PINFO_PARSE);
        if !parse.is_null() {
            let rt = read::query_rtable(parse).cast::<PgNode>();
            if p_list_len(rt) == 1 {
                let rte = p_list_nth(rt, 0);
                if read::rte_kind(rte) == PG_RTE_SUBQUERY {
                    let al = fd_ptr(rte, FD_RTE_ALIAS);
                    if !al.is_null() {
                        let an = fd_ptr(al, FD_ALIAS_NAME);
                        if !an.is_null() {
                            let b = unsafe { sift_pg_base::cstr::cstr_bytes(an.cast()) };
                            if b == ADAPTIVE_SMALL_ALIAS.as_bytes() {
                                return 1;
                            }
                            if b == ADAPTIVE_LARGE_ALIAS.as_bytes() {
                                return 2;
                            }
                        }
                    }
                }
            }
        }
        p = fd_ptr(p, FD_PINFO_PARENT);
    }
    0
}

fn unique_route_cte_name(plain_q: *mut PgNode, alt_q: *mut PgNode) -> Option<String> {
    let pc = fd_ptr(plain_q, FD_Q_CTES);
    let ac = fd_ptr(alt_q, FD_Q_CTES);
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

fn shift_lifted_cte_levels(node: Option<PgRef<'_, PgNode>>, lifted: &[String], depth: i32) -> Result<(), SiftError> {
    let Some(node) = node else {
        return Ok(());
    };
    let node_p = node.as_ptr();
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(node_p);
    if k == NK_QUERY {
        let kids = walk_children(node_p, true, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES)?;
        for c in kids {
            // SAFETY: children of a live `Query` are live PG nodes.
            shift_lifted_cte_levels(unsafe { PgRef::from_raw(c) }, lifted, depth + 1)?;
        }
        return Ok(());
    }
    if k == NK_RTE {
        if read::rte_kind(node_p) == PG_RTE_CTE && fd_get(node_p, FD_RTE_SELF_REF) == 0 {
            let lvl = fd_get(node_p, FD_RTE_CTE_LVL) as i32;
            if lvl > depth
                || (lvl == depth
                    && lifted.iter().any(|s| {
                        // SAFETY: `FD_RTE_CTENAME` is null or a live NUL-terminated CTE name string.
                        let nm = unsafe { PgRef::from_raw(fd_ptr(node_p, FD_RTE_CTENAME).cast()) };
                        crate::plan::cte::leaf::cstr_eq_str(nm, s)
                    }))
            {
                fd_set(node_p, FD_RTE_CTE_LVL, (lvl + 2) as u64);
            }
        }
        return Ok(());
    }
    for c in walk_children(node_p, false, 0)? {
        // SAFETY: children of a live expression node are live PG nodes.
        shift_lifted_cte_levels(unsafe { PgRef::from_raw(c) }, lifted, depth)?;
    }
    Ok(())
}

fn tle_resname_node(tle: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let rn = fd_ptr(tle, FD_TE_RESNAME);
    if !rn.is_null() {
        expressions::make_string(PgPtr::new(rn)).map(|p: PgPtr| p.node())
    } else {
        with_cstr("c", |s| expressions::make_string(PgPtr::new(s)).map(|p: PgPtr| p.node()))
    }
}

fn append_tle_type_info(tle: *mut PgNode, lists: &mut [PgPtr; 3]) -> Result<[u64; 3], SiftError> {
    let ti = expressions::expression_info(PgPtr::new(read::tle_expr(tle)))?;
    lists[0] = expressions::append_oid(lists[0], ti[0])?;
    lists[1] = expressions::append_int(lists[1], ti[1])?;
    lists[2] = expressions::append_oid(lists[2], ti[2])?;
    Ok(ti)
}

fn make_cte_rte_from_query(ctename: &str, cte_q: *mut PgNode, ctelevelsup: u32) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.node();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
    let nm = with_cstr(ctename, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, nm);
    fd_set(rte, FD_RTE_CTE_LVL, u64::from(ctelevelsup));
    fd_set(rte, FD_RTE_SELF_REF, 0);
    fd_set(rte, FD_RTE_IN_FROM, 1);
    let mut cnames = ptr::null_mut();
    let mut cols = [PgPtr::default(); 3];
    for &tle in p_list_slice(read::query_target_list(cte_q).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        cnames = p_lappend(cnames, tle_resname_node(tle)?)?;
        let _ = append_tle_type_info(tle, &mut cols)?;
    }
    fd_set_ptr(rte, FD_RTE_COLTYPES, cols[0].node());
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, cols[1].node());
    fd_set_ptr(rte, FD_RTE_COLCOLLS, cols[2].node());
    let eref =
        with_cstr(ctename, |s| expressions::make_alias(PgPtr::new(s), PgPtr::new(cnames)).map(|p: PgPtr| p.node()))?;
    fd_set_ptr(rte, FD_RTE_EREF, eref);
    Ok(rte)
}

fn select_from(rte: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let query = expressions::new_query()?.node();
    fd_set(query, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set_ptr(query, FD_Q_RTABLE, p_lappend(ptr::null_mut(), rte)?);
    let from = p_lappend(ptr::null_mut(), crate::pg::node_ptr(checks::range_ref(1)?))?;
    let join = expressions::from_expr(PgPtr::new(from), Default::default())?;
    fd_set_ptr(query, FD_Q_JOINTREE, join.node());
    Ok(query)
}

fn make_route_cte(
    route_name: &str,
    key_cte: *mut PgNode,
    key_name: &str,
    threshold: i64,
) -> Result<*mut PgNode, SiftError> {
    let key_q = fd_ptr(key_cte, FD_CTE_QUERY);
    let krte = make_cte_rte_from_query(key_name, key_q, 2)?;
    let probe_q = select_from(krte)?;
    let c1 = make_int_const(INT4OID, true, 1)?;
    fd_set_ptr(probe_q, FD_Q_TLIST, p_lappend(ptr::null_mut(), make_tle(c1, 1, None, false)?)?);
    fd_set_ptr(probe_q, FD_Q_LIMIT_OFF, make_int_const(INT8OID, false, threshold)?);
    fd_set(probe_q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT);
    let sl = expressions::new_sublink()?.node();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXISTS);
    fd_set_ptr(sl, FD_SL_SUBSELECT, probe_q);
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64);
    let route_q = expressions::new_query()?.node();
    fd_set(route_q, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(route_q, FD_Q_HAS_SUBLINKS, 1);
    fd_set_ptr(route_q, FD_Q_JOINTREE, expressions::from_expr(Default::default(), Default::default())?.node());
    fd_set_ptr(route_q, FD_Q_TLIST, p_lappend(ptr::null_mut(), make_tle(sl, 1, Some("use_scan"), false)?)?);
    let rcte = expressions::new_cte()?.node();
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rcte, FD_CTE_NAME, rnm);
    fd_set(rcte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS);
    fd_set_ptr(rcte, FD_CTE_QUERY, route_q);
    fd_set(rcte, FD_CTE_REFCOUNT, 2);
    fd_set(rcte, crate::plan::cte::leaf::FD_CTE_LOC, (-1i32) as i64 as u64);
    Ok(rcte)
}

fn make_route_sublink(route_name: &str) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.node();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, rnm);
    fd_set(rte, FD_RTE_CTE_LVL, 2);
    fd_set(rte, FD_RTE_IN_FROM, 1);
    let us = with_cstr("use_scan", |s| expressions::make_string(PgPtr::new(s)).map(|p: PgPtr| p.node()))?;
    let eref = with_cstr(route_name, |s| {
        expressions::make_alias(PgPtr::new(s), PgPtr::new(p_lappend(ptr::null_mut(), us)?)).map(|p: PgPtr| p.node())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, eref);
    fd_set_ptr(rte, FD_RTE_COLTYPES, expressions::append_oid(Default::default(), u64::from(BOOLOID))?.node());
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, expressions::append_int(Default::default(), (-1i32) as i64 as u64)?.node());
    fd_set_ptr(rte, FD_RTE_COLCOLLS, expressions::append_oid(Default::default(), 0)?.node());
    let sub = select_from(rte)?;
    let v = crate::pg::node_ptr(make_var(1, 1, BOOLOID, -1, 0, 0)?);
    fd_set_ptr(sub, FD_Q_TLIST, p_lappend(ptr::null_mut(), make_tle(v, 1, Some("use_scan"), false)?)?);
    let sl = expressions::new_sublink()?.node();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXPR);
    fd_set_ptr(sl, FD_SL_SUBSELECT, sub);
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64);
    Ok(sl)
}

fn column_target(attno: i16, ty: [u64; 3], name: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let var = make_var(1, attno, ty[0] as u32, ty[1] as i32, ty[2] as u32, 0)?;
    Ok(expressions::target_entry(PgPtr::new(crate::pg::node_ptr(var)), attno as u64, PgPtr::new(name), 0)?.node())
}

fn wrap_arm_query(inner: *mut PgNode, alias_name: &str, gate_qual: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let arm = expressions::new_query()?.node();
    let rte = expressions::new_rte()?.node();
    let (mut colnames, mut tlist, mut attno) = (ptr::null_mut(), ptr::null_mut(), 0i16);
    for &tle in p_list_slice(read::query_target_list(inner).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let rn = fd_ptr(tle, FD_TE_RESNAME);
        colnames = append_column_name(colnames, rn)?;
        let ti = expressions::expression_info(PgPtr::new(read::tle_expr(tle)))?;
        let out_te = column_target(attno, ti, rn)?;
        tlist = p_lappend(tlist, out_te)?;
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY);
    fd_set_ptr(rte, FD_RTE_SUBQUERY, inner);
    fd_set_ptr(
        rte,
        FD_RTE_ALIAS,
        with_cstr(alias_name, |s| expressions::make_alias(PgPtr::new(s), Default::default()).map(|p: PgPtr| p.node()))?,
    );
    set_reference_names(rte, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 1);
    fd_set(arm, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(arm, FD_Q_HAS_SUBLINKS, 1);
    fd_set_ptr(arm, FD_Q_RTABLE, p_lappend(ptr::null_mut(), rte)?);
    fd_set_ptr(
        arm,
        FD_Q_JOINTREE,
        expressions::from_expr(
            PgPtr::new(p_lappend(ptr::null_mut(), crate::pg::node_ptr(checks::range_ref(1)?))?),
            PgPtr::new(gate_qual),
        )?
        .node(),
    );
    fd_set_ptr(arm, FD_Q_TLIST, tlist);
    Ok(arm)
}

fn append_column_name(names: *mut PgNode, name: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let string = |text| expressions::make_string(PgPtr::new(text)).map(|node| node.node());
    let node = if name.is_null() { with_cstr("c", string)? } else { string(name)? };
    p_lappend(names, node)
}

fn set_reference_names(rte: *mut PgNode, alias: &str, names: *mut PgNode) -> Result<(), SiftError> {
    let reference =
        with_cstr(alias, |text| expressions::make_alias(PgPtr::new(text), PgPtr::new(names)).map(|node| node.node()))?;
    fd_set_ptr(rte, FD_RTE_EREF, reference);
    Ok(())
}

fn make_setop_arm_rte(arm: *mut PgNode, alias_name: &str) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.node();
    let mut colnames = ptr::null_mut();
    for &tle in p_list_slice(read::query_target_list(arm).cast()) {
        if read::tle_resjunk(tle) == 0 {
            let rn = fd_ptr(tle, FD_TE_RESNAME);
            colnames = append_column_name(colnames, rn)?;
        }
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY);
    fd_set_ptr(rte, FD_RTE_SUBQUERY, arm);
    set_reference_names(rte, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 0);
    Ok(rte)
}

fn build_adaptive_query(
    plain_q: *mut PgNode,
    alt_q: *mut PgNode,
    key_idx: i32,
    threshold: i64,
) -> Result<*mut PgNode, SiftError> {
    let Some(route_name) = unique_route_cte_name(plain_q, alt_q) else {
        return Ok(ptr::null_mut());
    };
    let mut lifted_ctes = ptr::null_mut();
    let mut lifted_names = Vec::new();
    let plain_ctes = fd_ptr(plain_q, FD_Q_CTES);
    for (i, &plain_cte) in p_list_slice(plain_ctes).iter().take((key_idx + 1) as usize).enumerate() {
        let cte = expressions::copy_node(PgPtr::new(plain_cte))?.node();
        let rc = fd_get(cte, FD_CTE_REFCOUNT) as i32;
        if i == key_idx as usize {
            fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS);
            fd_set(cte, FD_CTE_REFCOUNT, rc.max(3) as u64);
        } else {
            fd_set(cte, FD_CTE_REFCOUNT, (rc * 2).max(2) as u64);
        }
        lifted_ctes = p_lappend(lifted_ctes, cte)?;
        // SAFETY: `FD_CTE_NAME` is null or a live NUL-terminated CTE name string.
        lifted_names.push(cstr_string(unsafe { PgRef::from_raw(fd_ptr(cte, FD_CTE_NAME).cast()) }));
    }
    let key_cte = p_list_nth(lifted_ctes, key_idx as usize);
    lifted_ctes =
        p_lappend(lifted_ctes, make_route_cte(&route_name, key_cte, &lifted_names[key_idx as usize], threshold)?)?;
    let small_q = expressions::copy_node(PgPtr::new(plain_q))?.node();
    let large_q = expressions::copy_node(PgPtr::new(alt_q))?.node();
    for q in [small_q, large_q] {
        let tail = expressions::copy_tail(PgPtr::new(fd_ptr(q, FD_Q_CTES)), (key_idx + 1) as u64)?.node();
        fd_set_ptr(q, FD_Q_CTES, tail);
        fd_set(q, FD_Q_SCLAUSE, 0);
        fd_set(q, FD_Q_DCLAUSE, 0);
        fd_set(q, FD_Q_HAS_DIST_ON, 0);
        fd_set_ptr(q, FD_Q_LIMIT_CNT, ptr::null_mut::<PgNode>());
        fd_set_ptr(q, FD_Q_LIMIT_OFF, ptr::null_mut::<PgNode>());
        fd_set(q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT);
        // SAFETY: `q` is a live copied `Query` node.
        shift_lifted_cte_levels(unsafe { PgRef::from_raw(q) }, &lifted_names, -1)?;
        let mut host = PgCteHost;
        run_move_readers(&mut host, PgPtr::new(q))?;
    }
    let not_sl =
        expressions::bool_expr(PG_BOOL_NOT, PgPtr::new(p_lappend(ptr::null_mut(), make_route_sublink(&route_name)?)?))?
            .node();
    let arm1 = wrap_arm_query(small_q, ADAPTIVE_SMALL_ALIAS, not_sl)?;
    let arm2 = wrap_arm_query(large_q, ADAPTIVE_LARGE_ALIAS, make_route_sublink(&route_name)?)?;
    let setop = expressions::new_set_operation()?.node();
    fd_set(setop, FD_SET_COMBINE_OP, PG_SET_COMBINE_UNION);
    fd_set(setop, FD_SET_COMBINE_ALL, 1);
    fd_set(setop, FD_SET_COMBINE_LARG, checks::range_ref(1)?);
    fd_set(setop, FD_SET_COMBINE_RARG, checks::range_ref(2)?);
    let adaptive = expressions::new_query()?.node();
    fd_set(adaptive, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(adaptive, FD_Q_QUERY_ID, fd_get(plain_q, FD_Q_QUERY_ID));
    fd_set_ptr(adaptive, FD_Q_CTES, lifted_ctes);
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?;
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?;
    fd_set_ptr(adaptive, FD_Q_RTABLE, p_lappend(p_lappend(ptr::null_mut(), r1)?, r2)?);
    fd_set_ptr(adaptive, FD_Q_JOINTREE, expressions::from_expr(Default::default(), Default::default())?.node());
    fd_set_ptr(adaptive, FD_Q_SETOPS, setop);
    let mut cols = [PgPtr::default(); 3];
    let mut out_tl = ptr::null_mut();
    let mut attno = 0i16;
    for &tle in p_list_slice(read::query_target_list(plain_q).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let ti = append_tle_type_info(tle, &mut cols)?;
        let ote = column_target(attno, ti, fd_ptr(tle, FD_TE_RESNAME))?;
        fd_set(ote, FD_TE_SGREF, fd_get(tle, FD_TE_SGREF));
        out_tl = p_lappend(out_tl, ote)?;
    }
    fd_set_ptr(setop, FD_SET_COMBINE_COLTYPES, cols[0].node());
    fd_set_ptr(setop, FD_SET_COMBINE_COLTYPMODS, cols[1].node());
    fd_set_ptr(setop, FD_SET_COMBINE_COLCOLLS, cols[2].node());
    fd_set_ptr(adaptive, FD_Q_TLIST, out_tl);
    for field in [FD_Q_SCLAUSE, FD_Q_DCLAUSE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF] {
        let copied = expressions::copy_node(PgPtr::new(fd_ptr(plain_q, field)))?;
        fd_set_ptr(adaptive, field, copied.node());
    }
    fd_set(adaptive, FD_Q_HAS_DIST_ON, fd_get(plain_q, FD_Q_HAS_DIST_ON));
    fd_set(adaptive, FD_Q_LIMIT_OPT, fd_get(plain_q, FD_Q_LIMIT_OPT));
    Ok(adaptive)
}

fn adaptive_ext(
    ac_ptr: *mut PgNode,
    op: u32,
    a: *mut PgNode,
    b: *mut PgNode,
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
                let rt = fd_ptr(a, FD_PLAN_RIGHT);
                if pk == 3
                    && (fd_get(a, FD_NL_PARAMS) != 0 || (!rt.is_null() && !p_bms_empty(fd_ptr(rt, FD_PLAN_EXTPARAM))))
                {
                    flags |= 2;
                }
                out[0] = flags;
                out[1] = fd_get(a, FD_PLAN_LEFT);
                out[2] = u64_p(rt);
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
            // SAFETY: `c` is a live NUL-terminated CTE name string pointer.
            let cname = cstr_string(unsafe { PgRef::from_raw(crate::pg::u64_const(c)) });
            let pname = format!("CTE {cname}");
            let subplans = fd_ptr(a, FD_PSTMT_SUBPLANS);
            let nsub = p_list_len(subplans) as i32;
            for &sp in p_list_slice(fd_ptr(b, FD_PLAN_INIT)) {
                if fd_get(sp, FD_SP_SL_TYPE) == PG_SL_CTE {
                    let pn = fd_ptr(sp, FD_SP_NAME);
                    let pid = fd_get(sp, FD_SP_PLAN_ID) as i32;
                    if !pn.is_null() && pid >= 1 && pid <= nsub {
                        // SAFETY: `pn` is a live NUL-terminated subplan name string.
                        let s = cstr_string(unsafe { PgRef::from_raw(pn.cast()) });
                        if s == pname || s == cname {
                            out[0] = u64_p(p_list_nth(subplans, (pid - 1) as usize));
                            out[1] = pid as i64 as u64;
                            break;
                        }
                    }
                }
            }
        }
        4 => out[0] = expressions::runs_agg(ac_ptr, a)?,
        5 => {
            let ctxs = cte::plan(&[4, u64_p(ac_ptr), 0, 0, 0, 0, 0, 0])?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ctxs[0].cast()) };
            let probe_alt = expressions::copy_node(PgPtr::new(a))?.node();
            let mut host = PgCteHost;
            run_move_readers(&mut host, PgPtr::new(probe_alt))?;
            out[0] = u64_p(cte::plan(&[2, u64_p(ac_ptr), u64_p(probe_alt), u64_p(b), 0, 0, 0, 0])?[0]);
        }
        6 => {
            let ctxs = cte::plan(&[4, u64_p(ac_ptr), 0, 0, 0, 0, 0, 0])?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ctxs[0].cast()) };
            let adaptive = build_adaptive_query(a, b, d, c as i64)?;
            if !adaptive.is_null() {
                let mut host = PgCteHost;
                run_prune_materialized_outputs(&mut host, PgPtr::new(adaptive))?;
                run_move_readers(&mut host, PgPtr::new(adaptive))?;
            }
            out[0] = u64_p(adaptive);
        }
        7 => {
            let prev = ADAPTIVE_ROUTING_ACTIVE.swap(!b.is_null(), Ordering::Relaxed);
            let res = cte::plan(&[3, u64_p(ac_ptr), u64_p(a), 0, 0, 0, 0, 0]);
            ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
            out[0] = u64_p(res?[0]);
        }
        _ => {}
    }
    Ok(out)
}

pub fn try_adaptive_key_plan_rs(
    ac_ptr: *mut PgNode,
    parse: *mut PgNode,
    alt_snap: *mut PgNode,
    plain: *mut PgNode,
    rewritten: *mut PgNode,
) -> Result<u64, SiftError> {
    let _ext = PtRestHost::bind(|op, a, b, c, d, _, _| {
        adaptive_ext(ac_ptr, op, crate::pg::node_ptr(a), crate::pg::node_ptr(b), c, d)
    });
    let host = PtRestHost::new(&_ext);
    run_try_adaptive_key_plan(&host, u64_p(parse), u64_p(alt_snap), u64_p(plain), u64_p(rewritten))
}

pub fn probe_once_begin_rs() -> Result<bool, SiftError> {
    let already = PROBE_ONCE.with(|p| p.borrow().active);
    if already {
        return Ok(false);
    }
    let mcxt = expressions::current_context()?;
    let prev = cte::plan(&[9, u64_p(probe_once_relation_stats as *const ()), 0, 0, 0, 0, 0, 0])?[0];
    PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        st.active = true;
        st.prev_hook = prev;
        st.mcxt = mcxt;
        st.subquery_vardata = StatsSlot::NONE;
        st.subquery_root = ptr::null_mut();
        st.probed.clear();
    });
    Ok(true)
}

pub fn probe_once_end_rs(opened_before: bool) -> Result<(), SiftError> {
    let prev = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if opened_before || !st.active {
            return None;
        }
        let ph = st.prev_hook;
        st.active = false;
        st.prev_hook = ptr::null_mut();
        st.mcxt = ptr::null_mut();
        st.subquery_vardata = StatsSlot::NONE;
        st.subquery_root = ptr::null_mut();
        st.probed.clear();
        Some(ph)
    });
    if let Some(ph) = prev {
        cte::plan(&[9, u64_p(ph), 0, 0, 0, 0, 0, 0])?;
    }
    Ok(())
}

fn rel_for_rte_rs<'a>(
    root: PgRef<'a, pg_sys::PlannerInfo>,
    rte: PgRef<'_, pg_sys::RangeTblEntry>,
) -> Option<PgRef<'a, pg_sys::RelOptInfo>> {
    for rti in 1..(root.simple_rel_array_size().max(0) as u32) {
        if root.rte(rti) == Some(rte) {
            return root.rel(rti);
        }
    }
    None
}

fn shadow_rel_for_rs(
    relid: u32,
    root: PgRef<'_, pg_sys::PlannerInfo>,
    rel: PgRef<'_, pg_sys::RelOptInfo>,
    mcxt: PgRef<'_, sift_abi::HostMemCtx>,
) -> Result<*mut PgNode, SiftError> {
    let root_p: *mut PgNode = root.as_ptr().cast();
    let rel_p: *mut PgNode = rel.as_ptr().cast();
    let existing = PROBE_ONCE.with(|p| {
        p.borrow().probed.iter().find(|(id, _)| *id == relid).and_then(|(_, pr)| {
            pr.shadows.iter().find(|&&(rt, rl, _)| rt == root_p && rl == rel_p).map(|&(_, _, sh)| sh)
        })
    });
    let sizes = expressions::plan_sizes()?;
    let rel_sz = sizes & 0xffff;
    let idx_sz = (sizes >> 16) & 0xffff;
    if let Some(sh) = existing {
        let il = fd_ptr(sh, FD_REL_IDXLIST);
        expressions::copy_bytes(sh, rel_p, rel_sz)?;
        fd_set_ptr(sh, FD_REL_IDXLIST, il);
        return Ok(sh);
    }
    let sh = {
        // SAFETY: `mcxt` is the live planner memory context captured by `probe_once_begin_rs`.
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(mcxt.as_ptr().cast()) };
        let sh = expressions::alloc_zero(rel_sz)?;
        expressions::copy_bytes(sh, rel_p, rel_sz)?;
        fd_set_ptr(sh, FD_REL_IDXLIST, ptr::null_mut::<PgNode>());
        let mut il = ptr::null_mut();
        let idxs = read::relopt_indexlist(rel_p);
        for &idx in crate::plan::host::client::ptr_list_ptrs(idxs.cast_const()) {
            if fd_get(idx, FD_IDXOPT_UNIQUE) != 0
                && fd_get(idx, FD_IDXOPT_NKEYCOLS) == 1
                && fd_get(idx, FD_IDXOPT_INDPRED) == 0
            {
                let u = expressions::alloc_zero(idx_sz)?;
                expressions::copy_bytes(u, idx, idx_sz)?;
                let key = expressions::alloc_zero(4)?;
                let k0 = arr_get(fd_ptr(idx, FD_IDXOPT_KEYS), 4, 0, true);
                arr_set(key, 4, 0, k0)?;
                fd_set_ptr(u, FD_IDXOPT_KEYS, key);
                fd_set(u, FD_IDXOPT_SORTOPFAM, 0);
                fd_set(u, FD_IDXOPT_HYPO, 1);
                il = p_lappend(il, u)?;
            }
        }
        fd_set_ptr(sh, FD_REL_IDXLIST, il);
        sh
    };
    PROBE_ONCE.with(|p| {
        if let Some((_, pr)) = p.borrow_mut().probed.iter_mut().find(|(id, _)| *id == relid) {
            pr.shadows.push((root_p, rel_p, sh));
        }
    });
    Ok(sh)
}

pub fn probe_once_stats_hook_rs(
    root: Option<PgRef<'_, pg_sys::PlannerInfo>>,
    rte: Option<PgRef<'_, pg_sys::RangeTblEntry>>,
    attnum: i16,
    stats: StatsSlot,
) -> Result<bool, SiftError> {
    let Some(rte) = rte else {
        return Ok(false);
    };
    if stats.is_none() {
        return Ok(false);
    }
    let root_p: *mut PgNode = root.map_or(ptr::null_mut(), |r| r.as_ptr().cast());
    let rte_p: *mut PgNode = rte.as_ptr().cast();
    let rk = read::rte_kind(rte_p);
    let is_subq_or_cte = (rk == PG_RTE_SUBQUERY && read::rte_inh(rte_p) == 0)
        || (rk == PG_RTE_CTE && read::rte_self_reference(rte_p) == 0);
    enum Action {
        Prev(*mut PgNode),
        Done,
        Proceed(*mut PgNode),
    }
    let action = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if !st.prev_hook.is_null() {
            return Action::Prev(st.prev_hook);
        }
        if is_subq_or_cte {
            st.subquery_vardata = stats;
            st.subquery_root = root_p;
            return Action::Done;
        }
        let from_subq = stats == st.subquery_vardata && root_p != st.subquery_root;
        st.subquery_vardata = StatsSlot::NONE;
        st.subquery_root = ptr::null_mut();
        if from_subq || rk != PG_RTE_RELATION || attnum <= 0 {
            return Action::Done;
        }
        Action::Proceed(st.mcxt)
    });
    let mcxt = match action {
        Action::Prev(prev) => {
            if stats.ask(prev, root_p, rte_p, attnum)? {
                return Ok(true);
            }
            if is_subq_or_cte {
                PROBE_ONCE.with(|p| {
                    let mut st = p.borrow_mut();
                    st.subquery_vardata = stats;
                    st.subquery_root = root_p;
                });
                return Ok(false);
            }
            let (from_subq, mcxt) = PROBE_ONCE.with(|p| {
                let mut st = p.borrow_mut();
                let fs = stats == st.subquery_vardata && root_p != st.subquery_root;
                st.subquery_vardata = StatsSlot::NONE;
                st.subquery_root = ptr::null_mut();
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
    let Some(root) = root else {
        return Ok(false);
    };
    let Some(rel) = rel_for_rte_rs(root, rte) else {
        return Ok(false);
    };
    let rel_p: *mut PgNode = rel.as_ptr().cast();
    let indexes = read::relopt_indexlist(rel_p);
    let f_sortop = sift_pg_sys::pg_ap_field(FD_IDXOPT_SORTOPFAM);
    let f_indpred = sift_pg_sys::pg_ap_field(FD_IDXOPT_INDPRED);
    let has_ordered = crate::plan::host::client::ptr_list_ptrs(indexes.cast_const()).iter().any(|&idx| {
        // SAFETY: `idx` is a live `IndexOptInfo` from `rel->indexlist`.
        unsafe { f_sortop.read(idx.cast_const().cast()) != 0 && f_indpred.read(idx.cast_const().cast()) == 0 }
    });
    if !has_ordered {
        return Ok(false);
    }
    let relid = read::rte_relid(rte_p) as u32;
    let is_first = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if let Some((_, en)) = st.probed.iter().find(|(id, _)| *id == relid) {
            en.first_rel == rel_p
        } else {
            st.probed.push((relid, ProbedRelRs { first_rel: rel_p, shadows: Vec::new() }));
            true
        }
    });
    if is_first {
        return Ok(false);
    }
    // SAFETY: `mcxt` is the live planner memory context captured by `probe_once_begin_rs`.
    let Some(mcxt_r) = (unsafe { PgRef::from_raw(mcxt.cast()) }) else {
        return Ok(false);
    };
    let sh = shadow_rel_for_rs(relid, root, rel, mcxt_r)?;
    stats.answer(sh, rte_p, attnum)?;
    Ok(true)
}

fn cte_name_used(ctes: *mut PgNode, name: &str) -> bool {
    p_list_slice(ctes).iter().any(|&cte| {
        // SAFETY: `FD_CTE_NAME` is null or a live NUL-terminated CTE name string.
        let nm = unsafe { PgRef::from_raw(fd_ptr(cte, FD_CTE_NAME).cast()) };
        crate::plan::cte::leaf::cstr_eq_str(nm, name)
    })
}

pub fn probe_once_open_rs() -> bool {
    PROBE_ONCE.with(|p| p.borrow().active)
}
