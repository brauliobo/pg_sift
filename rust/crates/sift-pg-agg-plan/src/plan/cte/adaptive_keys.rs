#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::{
    ADAPTIVE_ROUTING_ACTIVE, FD_APP_PLANS, FD_CSCAN_PLANS, FD_CTE_MAT, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REFCOUNT,
    FD_CTESCAN_ID, FD_IDXOPT_HYPO, FD_IDXOPT_INDPRED, FD_IDXOPT_KEYS, FD_IDXOPT_NKEYCOLS, FD_IDXOPT_SORTOPFAM,
    FD_IDXOPT_UNIQUE, FD_MAPP_PLANS, FD_NL_PARAMS, FD_PLAN_COST, FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT,
    FD_PLAN_RIGHT, FD_PLAN_ROWS, FD_PSTMT_SUBPLANS, FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE,
    FD_Q_HAS_DIST_ON, FD_Q_HAS_SUBLINKS, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_LIMIT_OPT, FD_Q_QUERY_ID,
    FD_Q_RTABLE, FD_Q_SCLAUSE, FD_Q_SETOPS, FD_Q_TLIST, FD_REL_IDXLIST, FD_RTE_ALIAS, FD_RTE_COLCOLLS, FD_RTE_COLTYPES,
    FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF, FD_RTE_IN_FROM, FD_RTE_KIND, FD_RTE_SELF_REF,
    FD_RTE_SUBQUERY, FD_SET_COMBINE_ALL, FD_SET_COMBINE_COLCOLLS, FD_SET_COMBINE_COLTYPES, FD_SET_COMBINE_COLTYPMODS,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_SL_LOC, FD_SL_SUBSELECT, FD_SL_TYPE, FD_SP_NAME,
    FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN, FD_TE_RESNAME, FD_TE_SGREF, NK_QUERY, NK_RTE, PG_BOOL_NOT,
    PG_CMD_SELECT, PG_CTE_MAT_ALWAYS, PG_LIMIT_COUNT, PG_RTE_CTE, PG_RTE_RELATION, PG_RTE_SUBQUERY,
    PG_SET_COMBINE_UNION, PG_SL_CTE, PG_SL_EXISTS, PG_SL_EXPR, QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_JOINALIASES,
    arr_get, arr_set, cstr_string, fd_get, fd_ptr, fd_set, fd_set_ptr, is_adaptive_routing_active, node_tags,
    p_bms_empty, p_lappend, p_list_len, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::stats_slot::{StatsSlot, probe_once_relation_stats};
use crate::plan::cte::tree::{borrowed_children, make_int_const, make_tle, make_var};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_sys;
use sift_plan_ir::cte::projection_driver::run_prune_materialized_outputs;
use sift_plan_ir::cte::scan_driver::run_move_readers;

const ADAPTIVE_ROUTE_CTE_BASE: &str = "_sift_key_route";
const ADAPTIVE_SMALL_ALIAS: &str = "_sift_small";
const ADAPTIVE_LARGE_ALIAS: &str = "_sift_large";

pub fn adaptive_branch_rs(root: Option<PgRef<'_, pg_sys::PlannerInfo>>) -> u32 {
    if !is_adaptive_routing_active() {
        return 0;
    }
    let Some(mut p) = root else {
        return 0;
    };
    let max_steps = (p.query_level() as usize).saturating_add(64);
    for _ in 0..max_steps {
        if let Some(parse) = p.parse()
            && parse.rtable().len() == 1
            && let Some(rte) = parse.rtable().get(0).and_then(PgRef::cast::<pg_sys::RangeTblEntry>)
            && rte.rtekind() == pg_sys::RTEKind::RTE_SUBQUERY
            && let Some(an) = rte.alias().and_then(|a| a.aliasname())
        {
            let b = an.to_bytes();
            if b == ADAPTIVE_SMALL_ALIAS.as_bytes() {
                return 1;
            }
            if b == ADAPTIVE_LARGE_ALIAS.as_bytes() {
                return 2;
            }
        }
        let Some(parent) = p.parent_root() else {
            break;
        };
        p = parent;
    }
    0
}

fn unique_route_cte_name(plain_q: NodeOpt<'_>, alt_q: NodeOpt<'_>) -> Option<String> {
    let pc = crate::plan::cte::leaf::child(plain_q, FD_Q_CTES);
    let ac = crate::plan::cte::leaf::child(alt_q, FD_Q_CTES);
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
        let kids = borrowed_children(node, true, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES)?;
        for c in kids {
            shift_lifted_cte_levels(Some(c), lifted, depth + 1)?;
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
    for c in borrowed_children(node, false, 0)? {
        shift_lifted_cte_levels(Some(c), lifted, depth)?;
    }
    Ok(())
}

fn tle_resname_node<'pg>(tle: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let rn = fd_ptr(tle.node(), FD_TE_RESNAME);
    if !rn.is_null() {
        expressions::make_string(unsafe { borrow_node(rn) })
    } else {
        with_cstr("c", |s| expressions::make_string(unsafe { borrow_node(s) }))
    }
}

fn append_tle_type_info(tle: NodeOpt<'_>, lists: &mut [NodeOpt<'_>; 3]) -> Result<[u64; 3], SiftError> {
    let ti = expressions::expression_info(unsafe { borrow_node(read::tle_expr(tle.node())) })?;
    lists[0] = expressions::append_oid(lists[0], ti[0])?;
    lists[1] = expressions::append_int(lists[1], ti[1])?;
    lists[2] = expressions::append_oid(lists[2], ti[2])?;
    Ok(ti)
}

fn make_cte_rte_from_query<'pg>(
    ctename: &str,
    cte_q: NodeOpt<'pg>,
    ctelevelsup: u32,
) -> Result<NodeOpt<'pg>, SiftError> {
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.node();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
    let nm = with_cstr(ctename, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, nm);
    fd_set(rte, FD_RTE_CTE_LVL, u64::from(ctelevelsup));
    fd_set(rte, FD_RTE_SELF_REF, 0);
    fd_set(rte, FD_RTE_IN_FROM, 1);
    let mut cnames = ptr::null_mut();
    let mut cols = [None; 3];
    for &tle in p_list_slice(read::query_target_list(cte_q.node()).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        cnames = p_lappend(cnames, tle_resname_node(unsafe { borrow_node(tle) })?.node())?;
        let _ = append_tle_type_info(unsafe { borrow_node(tle) }, &mut cols)?;
    }
    fd_set_ptr(rte, FD_RTE_COLTYPES, cols[0].node());
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, cols[1].node());
    fd_set_ptr(rte, FD_RTE_COLCOLLS, cols[2].node());
    let eref = with_cstr(ctename, |s| {
        expressions::make_alias(unsafe { borrow_node(s) }, unsafe { borrow_node(cnames) })
            .map(|p: NodeOpt<'_>| p.node())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, eref);
    Ok(rte_node)
}

fn select_from<'pg>(rte: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let query_node = expressions::new_query()?;
    let query = query_node.node();
    fd_set(query, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set_ptr(query, FD_Q_RTABLE, p_lappend(ptr::null_mut(), rte.node())?);
    let from = p_lappend(ptr::null_mut(), crate::pg::node_ptr(checks::range_ref(1)?))?;
    let join = expressions::from_expr(unsafe { borrow_node(from) }, Default::default())?;
    fd_set_ptr(query, FD_Q_JOINTREE, join.node());
    Ok(query_node)
}

fn make_route_cte<'pg>(
    route_name: &str,
    key_cte: NodeOpt<'pg>,
    key_name: &str,
    threshold: i64,
) -> Result<NodeOpt<'pg>, SiftError> {
    let key_q = crate::plan::cte::leaf::child(key_cte, FD_CTE_QUERY);
    let krte = make_cte_rte_from_query(key_name, key_q, 2)?;
    let probe_q = select_from(krte)?.node();
    let c1 = make_int_const(INT4OID, true, 1)?;
    fd_set_ptr(probe_q, FD_Q_TLIST, p_lappend(ptr::null_mut(), make_tle(unsafe { borrow_node(c1) }, 1, None, false)?)?);
    fd_set_ptr(probe_q, FD_Q_LIMIT_OFF, make_int_const(INT8OID, false, threshold)?);
    fd_set(probe_q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT);
    let sl_node = expressions::new_sublink()?;
    let sl = sl_node.node();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXISTS);
    fd_set_ptr(sl, FD_SL_SUBSELECT, probe_q);
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64);
    let route_q = expressions::new_query()?.node();
    fd_set(route_q, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(route_q, FD_Q_HAS_SUBLINKS, 1);
    fd_set_ptr(route_q, FD_Q_JOINTREE, expressions::from_expr(Default::default(), Default::default())?.node());
    fd_set_ptr(route_q, FD_Q_TLIST, p_lappend(ptr::null_mut(), make_tle(sl_node, 1, Some("use_scan"), false)?)?);
    let rcte_node = expressions::new_cte()?;
    let rcte = rcte_node.node();
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rcte, FD_CTE_NAME, rnm);
    fd_set(rcte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS);
    fd_set_ptr(rcte, FD_CTE_QUERY, route_q);
    fd_set(rcte, FD_CTE_REFCOUNT, 2);
    fd_set(rcte, crate::plan::cte::leaf::FD_CTE_LOC, (-1i32) as i64 as u64);
    Ok(rcte_node)
}

fn make_route_sublink<'pg>(route_name: &str) -> Result<NodeOpt<'pg>, SiftError> {
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.node();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE);
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, rnm);
    fd_set(rte, FD_RTE_CTE_LVL, 2);
    fd_set(rte, FD_RTE_IN_FROM, 1);
    let us =
        with_cstr("use_scan", |s| expressions::make_string(unsafe { borrow_node(s) }).map(|p: NodeOpt<'_>| p.node()))?;
    let eref = with_cstr(route_name, |s| {
        expressions::make_alias(unsafe { borrow_node(s) }, unsafe { borrow_node(p_lappend(ptr::null_mut(), us)?) })
            .map(|p: NodeOpt<'_>| p.node())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, eref);
    fd_set_ptr(rte, FD_RTE_COLTYPES, expressions::append_oid(Default::default(), u64::from(BOOLOID))?.node());
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, expressions::append_int(Default::default(), (-1i32) as i64 as u64)?.node());
    fd_set_ptr(rte, FD_RTE_COLCOLLS, expressions::append_oid(Default::default(), 0)?.node());
    let sub = select_from(rte_node)?.node();
    let v = crate::pg::node_ptr(make_var(1, 1, BOOLOID, -1, 0, 0)?);
    fd_set_ptr(
        sub,
        FD_Q_TLIST,
        p_lappend(ptr::null_mut(), make_tle(unsafe { borrow_node(v) }, 1, Some("use_scan"), false)?)?,
    );
    let sl_node = expressions::new_sublink()?;
    let sl = sl_node.node();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXPR);
    fd_set_ptr(sl, FD_SL_SUBSELECT, sub);
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64);
    Ok(sl_node)
}

fn column_target<'pg>(attno: i16, ty: [u64; 3], name: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let var = make_var(1, attno, ty[0] as u32, ty[1] as i32, ty[2] as u32, 0)?;
    expressions::target_entry(unsafe { borrow_node(crate::pg::node_ptr(var)) }, attno as u64, name, 0)
}

fn wrap_arm_query<'pg>(
    inner: NodeOpt<'pg>,
    alias_name: &str,
    gate_qual: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let arm_node = expressions::new_query()?;
    let arm = arm_node.node();
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.node();
    let (mut colnames, mut tlist, mut attno) = (None, ptr::null_mut(), 0i16);
    for &tle in p_list_slice(read::query_target_list(inner.node()).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let rn = unsafe { borrow_node(fd_ptr(tle, FD_TE_RESNAME)) };
        colnames = append_column_name(colnames, rn)?;
        let ti = expressions::expression_info(unsafe { borrow_node(read::tle_expr(tle)) })?;
        let out_te = column_target(attno, ti, rn)?.node();
        tlist = p_lappend(tlist, out_te)?;
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY);
    fd_set_ptr(rte, FD_RTE_SUBQUERY, inner.node());
    fd_set_ptr(
        rte,
        FD_RTE_ALIAS,
        with_cstr(alias_name, |s| {
            expressions::make_alias(unsafe { borrow_node(s) }, Default::default()).map(|p: NodeOpt<'_>| p.node())
        })?,
    );
    set_reference_names(rte_node, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 1);
    fd_set(arm, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(arm, FD_Q_HAS_SUBLINKS, 1);
    fd_set_ptr(arm, FD_Q_RTABLE, p_lappend(ptr::null_mut(), rte)?);
    fd_set_ptr(
        arm,
        FD_Q_JOINTREE,
        expressions::from_expr(
            unsafe { borrow_node(p_lappend(ptr::null_mut(), crate::pg::node_ptr(checks::range_ref(1)?))?) },
            gate_qual,
        )?
        .node(),
    );
    fd_set_ptr(arm, FD_Q_TLIST, tlist);
    Ok(arm_node)
}

fn append_column_name<'pg>(names: NodeOpt<'pg>, name: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let string = |text| expressions::make_string(unsafe { borrow_node(text) }).map(|node| node.node());
    let node = if name.is_none() { with_cstr("c", string)? } else { string(name.node())? };
    p_lappend(names.node(), node).map(|p| unsafe { borrow_node(p) })
}

fn set_reference_names(rte: NodeOpt<'_>, alias: &str, names: NodeOpt<'_>) -> Result<(), SiftError> {
    let reference =
        with_cstr(alias, |text| expressions::make_alias(unsafe { borrow_node(text) }, names).map(|node| node.node()))?;
    fd_set_ptr(rte.node(), FD_RTE_EREF, reference);
    Ok(())
}

fn make_setop_arm_rte<'pg>(arm: NodeOpt<'pg>, alias_name: &str) -> Result<NodeOpt<'pg>, SiftError> {
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.node();
    let mut colnames = None;
    for &tle in p_list_slice(read::query_target_list(arm.node()).cast()) {
        if read::tle_resjunk(tle) == 0 {
            let rn = unsafe { borrow_node(fd_ptr(tle, FD_TE_RESNAME)) };
            colnames = append_column_name(colnames, rn)?;
        }
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY);
    fd_set_ptr(rte, FD_RTE_SUBQUERY, arm.node());
    set_reference_names(rte_node, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 0);
    Ok(rte_node)
}

fn build_adaptive_query<'pg>(
    plain_q: NodeOpt<'pg>,
    alt_q: NodeOpt<'pg>,
    key_idx: i32,
    threshold: i64,
) -> Result<NodeOpt<'pg>, SiftError> {
    let Some(route_name) = unique_route_cte_name(plain_q, alt_q) else {
        return Ok(None);
    };
    let mut lifted_ctes = ptr::null_mut();
    let mut lifted_names = Vec::new();
    let plain_ctes = fd_ptr(plain_q.node(), FD_Q_CTES);
    for (i, &plain_cte) in p_list_slice(plain_ctes).iter().take((key_idx + 1) as usize).enumerate() {
        let cte = expressions::copy_node(unsafe { borrow_node(plain_cte) })?.node();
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
    let key_cte = unsafe { borrow_node(p_list_nth(lifted_ctes, key_idx as usize)) };
    lifted_ctes = p_lappend(
        lifted_ctes,
        make_route_cte(&route_name, key_cte, &lifted_names[key_idx as usize], threshold)?.node(),
    )?;
    let small_q_node = expressions::copy_node(plain_q)?;
    let small_q = small_q_node.node();
    let large_q_node = expressions::copy_node(alt_q)?;
    let large_q = large_q_node.node();
    for q in [small_q, large_q] {
        let tail = expressions::copy_tail(unsafe { borrow_node(fd_ptr(q, FD_Q_CTES)) }, (key_idx + 1) as u64)?.node();
        fd_set_ptr(q, FD_Q_CTES, tail);
        fd_set(q, FD_Q_SCLAUSE, 0);
        fd_set(q, FD_Q_DCLAUSE, 0);
        fd_set(q, FD_Q_HAS_DIST_ON, 0);
        fd_set_ptr(q, FD_Q_LIMIT_CNT, ptr::null_mut::<PgNode>());
        fd_set_ptr(q, FD_Q_LIMIT_OFF, ptr::null_mut::<PgNode>());
        fd_set(q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT);
        // SAFETY: `q` is a live copied `Query` node.
        shift_lifted_cte_levels(unsafe { PgRef::from_raw(q) }, &lifted_names, -1)?;
        let mut host = PgCteHost::default();
        run_move_readers(&mut host, unsafe { borrow_node(q) })?;
    }
    let not_sl = expressions::bool_expr(PG_BOOL_NOT, unsafe {
        borrow_node(p_lappend(ptr::null_mut(), make_route_sublink(&route_name)?.node())?)
    })?;
    let arm1 = wrap_arm_query(small_q_node, ADAPTIVE_SMALL_ALIAS, not_sl)?;
    let arm2 = wrap_arm_query(large_q_node, ADAPTIVE_LARGE_ALIAS, make_route_sublink(&route_name)?)?;
    let setop = expressions::new_set_operation()?.node();
    fd_set(setop, FD_SET_COMBINE_OP, PG_SET_COMBINE_UNION);
    fd_set(setop, FD_SET_COMBINE_ALL, 1);
    fd_set(setop, FD_SET_COMBINE_LARG, checks::range_ref(1)?);
    fd_set(setop, FD_SET_COMBINE_RARG, checks::range_ref(2)?);
    let adaptive_node = expressions::new_query()?;
    let adaptive = adaptive_node.node();
    fd_set(adaptive, FD_Q_CMD_TYPE, PG_CMD_SELECT);
    fd_set(adaptive, FD_Q_QUERY_ID, fd_get(plain_q.node(), FD_Q_QUERY_ID));
    fd_set_ptr(adaptive, FD_Q_CTES, lifted_ctes);
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?.node();
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?.node();
    fd_set_ptr(adaptive, FD_Q_RTABLE, p_lappend(p_lappend(ptr::null_mut(), r1)?, r2)?);
    fd_set_ptr(adaptive, FD_Q_JOINTREE, expressions::from_expr(Default::default(), Default::default())?.node());
    fd_set_ptr(adaptive, FD_Q_SETOPS, setop);
    let mut cols = [None; 3];
    let mut out_tl = ptr::null_mut();
    let mut attno = 0i16;
    for &tle in p_list_slice(read::query_target_list(plain_q.node()).cast()) {
        if read::tle_resjunk(tle) != 0 {
            continue;
        }
        attno += 1;
        let ti = append_tle_type_info(unsafe { borrow_node(tle) }, &mut cols)?;
        let ote = column_target(attno, ti, unsafe { borrow_node(fd_ptr(tle, FD_TE_RESNAME)) })?.node();
        fd_set(ote, FD_TE_SGREF, fd_get(tle, FD_TE_SGREF));
        out_tl = p_lappend(out_tl, ote)?;
    }
    fd_set_ptr(setop, FD_SET_COMBINE_COLTYPES, cols[0].node());
    fd_set_ptr(setop, FD_SET_COMBINE_COLTYPMODS, cols[1].node());
    fd_set_ptr(setop, FD_SET_COMBINE_COLCOLLS, cols[2].node());
    fd_set_ptr(adaptive, FD_Q_TLIST, out_tl);
    for field in [FD_Q_SCLAUSE, FD_Q_DCLAUSE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF] {
        let copied = expressions::copy_node(crate::plan::cte::leaf::child(plain_q, field))?;
        fd_set_ptr(adaptive, field, copied.node());
    }
    fd_set(adaptive, FD_Q_HAS_DIST_ON, fd_get(plain_q.node(), FD_Q_HAS_DIST_ON));
    fd_set(adaptive, FD_Q_LIMIT_OPT, fd_get(plain_q.node(), FD_Q_LIMIT_OPT));
    Ok(adaptive_node)
}

fn adaptive_ext(
    ac: NodeOpt<'_>,
    op: u32,
    a: NodeOpt<'_>,
    b: NodeOpt<'_>,
    c: u64,
    d: i32,
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            if d == 1 {
                out[0] = fd_get(a.node(), FD_CTESCAN_ID);
            } else if d == 2 {
                out[0] = fd_get(a.node(), FD_PLAN_COST);
                out[1] = fd_get(a.node(), FD_PLAN_ROWS);
            } else {
                let (_, _, pk) = node_tags(a.node());
                let mut flags = 0u64;
                if pk == 20 && (expressions::scan_flags(a.node())? & 2) != 0 {
                    flags |= 1;
                }
                let rt = fd_ptr(a.node(), FD_PLAN_RIGHT);
                if pk == 3
                    && (fd_get(a.node(), FD_NL_PARAMS) != 0
                        || (!rt.is_null() && !p_bms_empty(fd_ptr(rt, FD_PLAN_EXTPARAM))))
                {
                    flags |= 2;
                }
                out[0] = flags;
                out[1] = fd_get(a.node(), FD_PLAN_LEFT);
                out[2] = u64_p(rt);
                out[3] = match pk {
                    21 => fd_get(a.node(), FD_APP_PLANS),
                    22 => fd_get(a.node(), FD_MAPP_PLANS),
                    7 => fd_get(a.node(), FD_SUBQ_SUBPLAN),
                    20 => fd_get(a.node(), FD_CSCAN_PLANS),
                    _ => 0,
                };
            }
        }
        2 => out[0] = fd_get(a.node(), FD_PSTMT_TREE),
        3 => {
            // SAFETY: `c` is a live NUL-terminated CTE name string pointer.
            let cname = cstr_string(unsafe { PgRef::from_raw(crate::pg::u64_const(c)) });
            let pname = format!("CTE {cname}");
            let subplans = fd_ptr(a.node(), FD_PSTMT_SUBPLANS);
            let nsub = p_list_len(subplans) as i32;
            for &sp in p_list_slice(fd_ptr(b.node(), FD_PLAN_INIT)) {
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
        4 => out[0] = expressions::runs_agg(ac.node(), a.node())?,
        5 => {
            let ctxs = cte::plan(&[4, u64_p(ac.node()), 0, 0, 0, 0, 0, 0])?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ctxs[0].cast()) };
            let probe_alt_node = expressions::copy_node(a)?;
            let probe_alt = probe_alt_node.node();
            let mut host = PgCteHost::default();
            run_move_readers(&mut host, probe_alt_node)?;
            out[0] = u64_p(cte::plan(&[2, u64_p(ac.node()), u64_p(probe_alt), u64_p(b.node()), 0, 0, 0, 0])?[0]);
        }
        6 => {
            let ctxs = cte::plan(&[4, u64_p(ac.node()), 0, 0, 0, 0, 0, 0])?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ctxs[0].cast()) };
            let adaptive = build_adaptive_query(a, b, d, c as i64)?;
            if adaptive.is_some() {
                let mut host = PgCteHost::default();
                run_prune_materialized_outputs(&mut host, adaptive)?;
                run_move_readers(&mut host, adaptive)?;
            }
            out[0] = u64_p(adaptive.node());
        }
        7 => {
            let prev = ADAPTIVE_ROUTING_ACTIVE.swap(b.is_some(), Ordering::Relaxed);
            let res = cte::plan(&[3, u64_p(ac.node()), u64_p(a.node()), 0, 0, 0, 0, 0]);
            ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
            out[0] = u64_p(res?[0]);
        }
        _ => {}
    }
    Ok(out)
}

pub fn try_adaptive_key_plan_rs(
    ac: NodeOpt<'_>,
    parse: NodeOpt<'_>,
    alt_snap: NodeOpt<'_>,
    plain: NodeOpt<'_>,
    rewritten: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let _ext = PtRestHost::bind(|op, a, b, c, d, _, _| {
        adaptive_ext(
            ac,
            op,
            unsafe { borrow_node(crate::pg::node_ptr(a)) },
            unsafe { borrow_node(crate::pg::node_ptr(b)) },
            c,
            d,
        )
    });
    let host = PtRestHost::new(&_ext);
    run_try_adaptive_key_plan(
        &host,
        u64_p(parse.node()),
        u64_p(alt_snap.node()),
        u64_p(plain.node()),
        u64_p(rewritten.node()),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ShadowKey {
    root: NonNull<pg_sys::PlannerInfo>,
    relation: NonNull<pg_sys::RelOptInfo>,
}

struct ProbedRel {
    first_rel: NonNull<pg_sys::RelOptInfo>,
    shadows: Vec<(ShadowKey, NonNull<pg_sys::RelOptInfo>)>,
}

#[derive(Default)]
struct ProbeOnceState {
    active: bool,
    prev_hook: Option<NonNull<core::ffi::c_void>>,
    mcxt: Option<NonNull<sift_abi::HostMemCtx>>,
    subquery: Option<(NonNull<MaybeUninit<pg_sys::VariableStatData>>, Option<NonNull<pg_sys::PlannerInfo>>)>,
    probed: Vec<(u32, ProbedRel)>,
}

sift_pg_base::pg_backend_local! {
    static PROBE_ONCE: RefCell<ProbeOnceState> = RefCell::new(ProbeOnceState::default());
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
        st.prev_hook = NonNull::new(prev.cast());
        st.mcxt = NonNull::new(mcxt.cast());
        st.subquery = None;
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
        let ph = st.prev_hook.take();
        st.active = false;
        st.mcxt = None;
        st.subquery = None;
        st.probed.clear();
        Some(ph)
    });
    if let Some(ph) = prev {
        cte::plan(&[9, ph.map_or(0, |hook| u64_p(hook.as_ptr())), 0, 0, 0, 0, 0, 0])?;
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
    key: ShadowKey,
    rel: PgRef<'_, pg_sys::RelOptInfo>,
    mcxt: McxtRef<'_>,
) -> Result<NonNull<pg_sys::RelOptInfo>, SiftError> {
    let rel_p: *mut PgNode = rel.as_ptr().cast();
    let existing = PROBE_ONCE.with(|p| {
        p.borrow()
            .probed
            .iter()
            .find(|(id, _)| *id == relid)
            .and_then(|(_, pr)| pr.shadows.iter().find(|(k, _)| *k == key).map(|&(_, sh)| sh))
    });
    let sizes = expressions::plan_sizes()?;
    let rel_sz = sizes & 0xffff;
    let idx_sz = (sizes >> 16) & 0xffff;
    if let Some(shadow) = existing {
        let sh = shadow.as_ptr().cast::<PgNode>();
        let il = fd_ptr(sh, FD_REL_IDXLIST);
        expressions::copy_bytes(sh, rel_p, rel_sz)?;
        fd_set_ptr(sh, FD_REL_IDXLIST, il);
        return Ok(shadow);
    }
    let shadow = mcxt.switch(|| -> Result<_, SiftError> {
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
        NonNull::new(sh.cast()).ok_or_else(|| SiftError::oom("allocating shadow relation", ""))
    })?;
    PROBE_ONCE.with(|p| {
        if let Some((_, pr)) = p.borrow_mut().probed.iter_mut().find(|(id, _)| *id == relid) {
            pr.shadows.push((key, shadow));
        }
    });
    Ok(shadow)
}

pub(super) fn probe_once_stats_hook_rs(
    root: Option<PgRef<'_, pg_sys::PlannerInfo>>,
    rte: Option<PgRef<'_, pg_sys::RangeTblEntry>>,
    attnum: i16,
    stats: StatsSlot,
) -> Result<bool, SiftError> {
    let Some(rte) = rte else {
        return Ok(false);
    };
    let root_id = root.and_then(|r| NonNull::new(r.as_ptr()));
    let rte_p: *mut PgNode = rte.as_ptr().cast();
    let rk = read::rte_kind(rte_p);
    let is_subq_or_cte = (rk == PG_RTE_SUBQUERY && read::rte_inh(rte_p) == 0)
        || (rk == PG_RTE_CTE && read::rte_self_reference(rte_p) == 0);
    let prev = PROBE_ONCE.with(|p| p.borrow().prev_hook);
    if let Some(prev) = prev
        && stats.ask(prev, root, rte, attnum)?
    {
        return Ok(true);
    }
    let mcxt = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if is_subq_or_cte {
            st.subquery = Some((stats.identity(), root_id));
            return None;
        }
        let from_subq = st.subquery.take().is_some_and(|(slot, parent)| slot == stats.identity() && root_id != parent);
        (!from_subq && rk == PG_RTE_RELATION && attnum > 0).then_some(st.mcxt)
    });
    let Some(Some(mcxt)) = mcxt else { return Ok(false) };
    let (Some(root), Some(root_id)) = (root, root_id) else { return Ok(false) };
    let Some(rel) = rel_for_rte_rs(root, rte) else {
        return Ok(false);
    };
    let rel_p: *mut PgNode = rel.as_ptr().cast();
    let indexes = read::relopt_indexlist(rel_p);
    let has_ordered = crate::plan::host::client::ptr_list_ptrs(indexes.cast_const())
        .iter()
        .any(|&idx| fd_get(idx, FD_IDXOPT_SORTOPFAM) != 0 && fd_get(idx, FD_IDXOPT_INDPRED) == 0);
    if !has_ordered {
        return Ok(false);
    }
    let relid = read::rte_relid(rte_p) as u32;
    let Some(rel_id) = NonNull::new(rel.as_ptr()) else { return Ok(false) };
    let is_first = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if let Some((_, en)) = st.probed.iter().find(|(id, _)| *id == relid) {
            en.first_rel == rel_id
        } else {
            st.probed.push((relid, ProbedRel { first_rel: rel_id, shadows: Vec::new() }));
            true
        }
    });
    if is_first {
        return Ok(false);
    }
    // SAFETY: `mcxt` is the live planner memory context captured by `probe_once_begin_rs`.
    let mcxt = unsafe { McxtRef::from_raw(mcxt.as_ptr()) };
    let key = ShadowKey { root: root_id, relation: rel_id };
    let sh = shadow_rel_for_rs(relid, key, rel, mcxt)?;
    stats.answer(sh, rte, attnum)?;
    Ok(true)
}

fn cte_name_used(ctes: NodeOpt<'_>, name: &str) -> bool {
    p_list_slice(ctes.node()).iter().any(|&cte| {
        // SAFETY: `FD_CTE_NAME` is null or a live NUL-terminated CTE name string.
        let nm = unsafe { PgRef::from_raw(fd_ptr(cte, FD_CTE_NAME).cast()) };
        crate::plan::cte::leaf::cstr_eq_str(nm, name)
    })
}

pub fn probe_once_open_rs() -> bool {
    PROBE_ONCE.with(|p| p.borrow().active)
}
