#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, borrow_node, opt_abi, planner_node, required_node};
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::{
    ADAPTIVE_ROUTING_ACTIVE, NK_QUERY, NK_RTE, PG_BOOL_NOT, PG_RTE_CTE, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_SL_CTE,
    QTW_EXAMINE_RTES_BEFORE, QTW_IGNORE_JOINALIASES, arr_get, arr_set, cstr_string, is_adaptive_routing_active,
    node_tags, p_lappend, with_cstr,
};
use crate::plan::cte::stats_slot::{StatsSlot, probe_once_relation_stats};
use crate::plan::cte::tree::{borrowed_children, make_int_const, make_tle, make_var};
use crate::plan::fields::{child, field, list_node, required, set_fields, typed, write_fields};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg as host_pg;
use crate::plan::host::pg;
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;
use core::mem::MaybeUninit;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as sys;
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
        let Some(parent) = p.parent_root() else { break };
        p = parent;
    }
    0
}

fn unique_route_cte_name(plain_q: NodeOpt<'_>, alt_q: NodeOpt<'_>) -> Option<String> {
    let pc = child!(plain_q, Query, cte_list);
    let ac = child!(alt_q, Query, cte_list);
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
    let Some(node) = node else { return Ok(()) };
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
        let entry = required::<sys::RangeTblEntry>(Some(node))?;
        if entry.rtekind().0 as u64 == PG_RTE_CTE && !entry.self_reference() {
            let lvl = entry.ctelevelsup() as i32;
            if lvl > depth
                || (lvl == depth
                    && entry.ctename().is_some_and(|n| lifted.iter().any(|s| s.as_bytes() == n.to_bytes())))
            {
                write_fields!(entry, ctelevelsup = (lvl + 2) as _);
            }
        }
        return Ok(());
    }
    for c in borrowed_children(node, false, 0)? {
        shift_lifted_cte_levels(Some(c), lifted, depth)?;
    }
    Ok(())
}

fn target_name(tle: NodeOpt<'_>) -> Option<&core::ffi::CStr> {
    typed::<sys::TargetEntry>(tle)?.resname()
}

fn append_tle_type_info(tle: NodeOpt<'_>, lists: &mut [NodeOpt<'_>; 3]) -> Result<[u64; 3], SiftError> {
    let ti = expressions::expression_info(child!(tle, TargetEntry, expr))?;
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
    let rte = required::<sys::RangeTblEntry>(rte_node)?;
    let nm = with_cstr(ctename, |s| expressions::copy_string(s.as_ptr().cast_mut().cast()))?;
    write_fields!(
        rte,
        rtekind = sys::RTEKind::RTE_CTE,
        ctename = nm.cast(),
        ctelevelsup = ctelevelsup,
        self_reference = false,
        inFromCl = true,
    );
    let mut cnames = None;
    let mut cols = [None; 3];
    for tle_node in super::leaf::node_list(child!(cte_q, Query, target_list)).iter() {
        let tle = tle_node.as_ptr();
        if read::tle_resjunk(planner_node(&tle)) != 0 {
            continue;
        }
        cnames = append_column_name(cnames, target_name(tle_node))?;
        let _ = append_tle_type_info(tle_node, &mut cols)?;
    }
    write_fields!(
        rte,
        coltypes = cols[0].as_ptr().cast(),
        coltypmods = cols[1].as_ptr().cast(),
        colcollations = cols[2].as_ptr().cast(),
    );
    let eref = with_cstr(ctename, |s| expressions::make_alias(s, cnames).map(|p: NodeOpt<'_>| p.as_ptr()))?;
    write_fields!(rte, eref = eref.cast());
    Ok(rte_node)
}

fn select_from<'pg>(rte: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let query_node = expressions::new_query()?;
    let query = query_node.as_ptr();
    set_fields!(
        query,
        Query,
        commandType = sys::CmdType::CMD_SELECT,
        rtable = p_lappend(ptr::null_mut(), rte.as_ptr())?.cast(),
    );
    let from = expressions::append(None, expressions::range_ref(1)?)?;
    let join = expressions::from_expr(from, Default::default())?;
    set_fields!(query, Query, jointree = join.as_ptr().cast());
    Ok(query_node)
}

fn make_route_cte<'pg>(
    route_name: &str,
    key_cte: NodeOpt<'pg>,
    key_name: &str,
    threshold: i64,
) -> Result<NodeOpt<'pg>, SiftError> {
    let key_q = child!(key_cte, CommonTableExpr, ctequery);
    let krte = make_cte_rte_from_query(key_name, key_q, 2)?;
    let probe_q = select_from(krte)?.as_ptr();
    let c1 = expressions::make_const(u64::from(INT4OID), 1, 1)?;
    set_fields!(
        probe_q,
        Query,
        targetList = expressions::append(None, make_tle(c1, 1, None, false)?)?.as_ptr().cast(),
        limitOffset = make_int_const(INT8OID, false, threshold)?.cast(),
        limitOption = sys::LimitOption::LIMIT_OPTION_COUNT,
    );
    let sl_node = expressions::new_sublink()?;
    let sl = sl_node.as_ptr();
    set_fields!(sl, SubLink, subLinkType = sys::SubLinkType::EXISTS_SUBLINK, subselect = probe_q.cast(), location = -1,);
    let route_q = expressions::new_query()?.as_ptr();
    set_fields!(
        route_q,
        Query,
        commandType = sys::CmdType::CMD_SELECT,
        hasSubLinks = true,
        jointree = expressions::from_expr(Default::default(), Default::default())?.as_ptr().cast(),
        targetList = expressions::append(None, make_tle(sl_node, 1, Some("use_scan"), false)?)?.as_ptr().cast(),
    );
    let rcte_node = expressions::new_cte()?;
    let rcte = rcte_node.as_ptr();
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.as_ptr().cast_mut().cast()))?;
    set_fields!(
        rcte,
        CommonTableExpr,
        ctename = rnm.cast(),
        ctematerialized = sys::CTEMaterialize::CTEMaterializeAlways,
        ctequery = route_q.cast(),
        cterefcount = 2,
        location = -1,
    );
    Ok(rcte_node)
}

fn make_route_sublink<'pg>(route_name: &str) -> Result<NodeOpt<'pg>, SiftError> {
    let rte_node = expressions::new_rte()?;
    let rte = required::<sys::RangeTblEntry>(rte_node)?;
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.as_ptr().cast_mut().cast()))?;
    write_fields!(rte, rtekind = sys::RTEKind::RTE_CTE, ctename = rnm.cast(), ctelevelsup = 2, inFromCl = true);
    let us = expressions::make_string(c"use_scan")?;
    let eref = with_cstr(route_name, |s| {
        expressions::make_alias(s, expressions::append(None, us)?).map(|p: NodeOpt<'_>| p.as_ptr())
    })?;
    write_fields!(
        rte,
        eref = eref.cast(),
        coltypes = expressions::append_oid(Default::default(), u64::from(BOOLOID))?.as_ptr().cast(),
        coltypmods = expressions::append_int(Default::default(), (-1i32) as i64 as u64)?.as_ptr().cast(),
        colcollations = expressions::append_oid(Default::default(), 0)?.as_ptr().cast(),
    );
    let sub = select_from(rte_node)?.as_ptr();
    let v = make_var(1, 1, BOOLOID, -1, 0, 0)?;
    set_fields!(
        sub,
        Query,
        targetList = expressions::append(None, make_tle(v, 1, Some("use_scan"), false)?)?.as_ptr().cast(),
    );
    let sl_node = expressions::new_sublink()?;
    let sl = sl_node.as_ptr();
    set_fields!(sl, SubLink, subLinkType = sys::SubLinkType::EXPR_SUBLINK, subselect = sub.cast(), location = -1,);
    Ok(sl_node)
}

fn column_target<'pg>(attno: i16, ty: [u64; 3], name: Option<&core::ffi::CStr>) -> Result<NodeOpt<'pg>, SiftError> {
    let var = make_var(1, attno, ty[0] as u32, ty[1] as i32, ty[2] as u32, 0)?;
    expressions::target_entry(var, attno, name, false)
}

fn wrap_arm_query<'pg>(
    inner: NodeOpt<'pg>,
    alias_name: &str,
    gate_qual: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let arm_node = expressions::new_query()?;
    let arm = arm_node.as_ptr();
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.as_ptr();
    let (mut colnames, mut tlist, mut attno) = (None, ptr::null_mut(), 0i16);
    for tle_node in super::leaf::node_list(child!(inner, Query, target_list)).iter() {
        let tle = tle_node.as_ptr();
        if read::tle_resjunk(planner_node(&tle)) != 0 {
            continue;
        }
        attno += 1;
        let rn = target_name(tle_node);
        colnames = append_column_name(colnames, rn)?;
        let ti = expressions::expression_info(child!(tle_node, TargetEntry, expr))?;
        let out_te = column_target(attno, ti, rn)?.as_ptr();
        tlist = p_lappend(tlist, out_te)?;
    }
    set_fields!(
        rte,
        RangeTblEntry,
        rtekind = sys::RTEKind::RTE_SUBQUERY,
        subquery = inner.as_ptr().cast(),
        alias = with_cstr(alias_name, |s| expressions::make_alias(s, Default::default())
            .map(|p: NodeOpt<'_>| p.as_ptr()))?
        .cast(),
    );
    set_reference_names(rte_node, alias_name, colnames)?;
    set_fields!(rte, RangeTblEntry, inFromCl = true);
    set_fields!(
        arm,
        Query,
        commandType = sys::CmdType::CMD_SELECT,
        hasSubLinks = true,
        rtable = p_lappend(ptr::null_mut(), rte)?.cast(),
        jointree =
            expressions::from_expr(expressions::append(None, expressions::range_ref(1)?)?, gate_qual)?.as_ptr().cast(),
        targetList = tlist.cast(),
    );
    Ok(arm_node)
}

fn append_column_name<'pg>(names: NodeOpt<'pg>, name: Option<&core::ffi::CStr>) -> Result<NodeOpt<'pg>, SiftError> {
    expressions::append(names, expressions::make_string(name.unwrap_or(c"c"))?)
}

fn set_reference_names(rte: NodeOpt<'_>, alias: &str, names: NodeOpt<'_>) -> Result<(), SiftError> {
    let reference = with_cstr(alias, |text| expressions::make_alias(text, names).map(|node| node.as_ptr()))?;
    set_fields!(rte.as_ptr(), RangeTblEntry, eref = reference.cast());
    Ok(())
}

fn make_setop_arm_rte<'pg>(arm: NodeOpt<'pg>, alias_name: &str) -> Result<NodeOpt<'pg>, SiftError> {
    let rte_node = expressions::new_rte()?;
    let rte = rte_node.as_ptr();
    let mut colnames = None;
    for tle_node in super::leaf::node_list(child!(arm, Query, target_list)).iter() {
        let tle = tle_node.as_ptr();
        if read::tle_resjunk(planner_node(&tle)) == 0 {
            let rn = target_name(tle_node);
            colnames = append_column_name(colnames, rn)?;
        }
    }
    set_fields!(rte, RangeTblEntry, rtekind = sys::RTEKind::RTE_SUBQUERY, subquery = arm.as_ptr().cast());
    set_reference_names(rte_node, alias_name, colnames)?;
    set_fields!(rte, RangeTblEntry, inFromCl = false);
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
    let plain = required::<sys::Query>(plain_q)?;
    let plain_ctes = super::leaf::node_list(list_node(plain.cte_list()));
    let mut key_cte = None;
    for (i, plain_cte) in plain_ctes.iter().take((key_idx + 1) as usize).enumerate() {
        let copied = expressions::copy_node(plain_cte)?;
        let cte = copied.as_ptr();
        let common = required::<sys::CommonTableExpr>(copied)?;
        let rc = common.cterefcount();
        if i == key_idx as usize {
            key_cte = copied;
            write_fields!(common, ctematerialized = sys::CTEMaterialize::CTEMaterializeAlways, cterefcount = rc.max(3),);
        } else {
            write_fields!(common, cterefcount = (rc * 2).max(2));
        }
        lifted_ctes = p_lappend(lifted_ctes, cte)?;
        lifted_names.push(cstr_string(super::leaf::node_name(copied)));
    }
    lifted_ctes = p_lappend(
        lifted_ctes,
        make_route_cte(&route_name, key_cte, &lifted_names[key_idx as usize], threshold)?.as_ptr(),
    )?;
    let small_q_node = expressions::copy_node(plain_q)?;
    let large_q_node = expressions::copy_node(alt_q)?;
    for query in [small_q_node, large_q_node] {
        let q = required::<sys::Query>(query)?;
        let tail = expressions::copy_tail(list_node(q.cte_list()), (key_idx + 1) as u64)?.as_ptr();
        write_fields!(
            q,
            cteList = tail.cast(),
            sortClause = core::ptr::null_mut(),
            distinctClause = core::ptr::null_mut(),
            hasDistinctOn = false,
            limitCount = core::ptr::null_mut(),
            limitOffset = core::ptr::null_mut(),
            limitOption = sys::LimitOption::LIMIT_OPTION_COUNT,
        );
        shift_lifted_cte_levels(query, &lifted_names, -1)?;
        let mut host = PgCteHost::default();
        run_move_readers(&mut host, query)?;
    }
    let not_sl = expressions::bool_expr(PG_BOOL_NOT, expressions::append(None, make_route_sublink(&route_name)?)?)?;
    let arm1 = wrap_arm_query(small_q_node, ADAPTIVE_SMALL_ALIAS, not_sl)?;
    let arm2 = wrap_arm_query(large_q_node, ADAPTIVE_LARGE_ALIAS, make_route_sublink(&route_name)?)?;
    let setop = required::<sys::SetOperationStmt>(expressions::new_set_operation()?)?;
    write_fields!(
        setop,
        op = sys::SetOperation::SETOP_UNION,
        all = true,
        larg = expressions::range_ref(1)?.as_ptr().cast(),
        rarg = expressions::range_ref(2)?.as_ptr().cast(),
    );
    let adaptive_node = expressions::new_query()?;
    let adaptive = required::<sys::Query>(adaptive_node)?;
    write_fields!(
        adaptive,
        commandType = sys::CmdType::CMD_SELECT,
        queryId = plain.query_id(),
        cteList = lifted_ctes.cast(),
    );
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?.as_ptr();
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?.as_ptr();
    write_fields!(
        adaptive,
        rtable = p_lappend(p_lappend(ptr::null_mut(), r1)?, r2)?.cast(),
        jointree = expressions::from_expr(Default::default(), Default::default())?.as_ptr().cast(),
        setOperations = setop.as_ptr().cast(),
    );
    let mut cols = [None; 3];
    let mut out_tl = ptr::null_mut();
    let mut attno = 0i16;
    for tle in plain.target_list().of::<sys::TargetEntry>() {
        let tle_node = opt_abi(Some(tle));
        if tle.resjunk() {
            continue;
        }
        attno += 1;
        let ti = append_tle_type_info(tle_node, &mut cols)?;
        let ote = column_target(attno, ti, target_name(tle_node))?.as_ptr();
        set_fields!(ote, TargetEntry, ressortgroupref = tle.ressortgroupref());
        out_tl = p_lappend(out_tl, ote)?;
    }
    write_fields!(
        setop,
        colTypes = cols[0].as_ptr().cast(),
        colTypmods = cols[1].as_ptr().cast(),
        colCollations = cols[2].as_ptr().cast(),
    );
    write_fields!(
        adaptive,
        targetList = out_tl.cast(),
        sortClause = expressions::copy_node(list_node(plain.sort_clause()))?.as_ptr().cast(),
        distinctClause = expressions::copy_node(list_node(plain.distinct_clause()))?.as_ptr().cast(),
        limitCount = expressions::copy_node(opt_abi(plain.limit_count()))?.as_ptr().cast(),
        limitOffset = expressions::copy_node(opt_abi(plain.limit_offset()))?.as_ptr().cast(),
        hasDistinctOn = plain.has_distinct_on(),
        limitOption = plain.limit_option(),
    );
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
                out[0] = field!(a, CteScan, cte_plan_id) as u64;
            } else if d == 2 {
                let plan = typed::<sys::Plan>(a);
                out[0] = plan.map_or(0, |v| v.total_cost().to_bits());
                out[1] = plan.map_or(0, |v| v.plan_rows().to_bits());
            } else {
                let (_, _, pk) = node_tags(a.as_ptr());
                let mut flags = 0u64;
                if pk == 20 && (expressions::scan_flags(a.as_ptr())? & 2) != 0 {
                    flags |= 1;
                }
                let plan = required::<sys::Plan>(a)?;
                if pk == 3
                    && (!required::<sys::NestLoop>(a)?.nest_params().is_empty()
                        || plan.righttree().is_some_and(|r| !r.ext_param().is_empty()))
                {
                    flags |= 2;
                }
                out[0] = flags;
                out[1] = u64_p(plan.lefttree().as_ptr().cast::<PgNode>());
                out[2] = u64_p(plan.righttree().as_ptr().cast::<PgNode>());
                out[3] = u64_p(match pk {
                    21 => required::<sys::Append>(a)?.appendplans().as_ptr().cast::<PgNode>(),
                    22 => required::<sys::MergeAppend>(a)?.mergeplans().as_ptr().cast::<PgNode>(),
                    7 => required::<sys::SubqueryScan>(a)?.subplan().as_ptr().cast::<PgNode>(),
                    20 => required::<sys::CustomScan>(a)?.custom_plans().as_ptr().cast::<PgNode>(),
                    _ => ptr::null_mut(),
                });
            }
        }
        2 => out[0] = u64_p(required::<sys::PlannedStmt>(a)?.plan_tree().as_ptr().cast::<PgNode>()),
        3 => {
            // SAFETY: `c` is a live NUL-terminated CTE name string pointer.
            let cname = cstr_string(unsafe { PgRef::from_raw(crate::pg::u64_const(c)) });
            let pname = format!("CTE {cname}");
            let subplans = required::<sys::PlannedStmt>(a)?.subplans();
            for sp in required::<sys::Plan>(b)?.init_plan().of::<sys::SubPlan>() {
                let pid = sp.plan_id();
                if sp.sub_link_type().0 as u64 == PG_SL_CTE
                    && (1..=subplans.len() as i32).contains(&pid)
                    && sp
                        .plan_name()
                        .is_some_and(|n| n.to_bytes() == pname.as_bytes() || n.to_bytes() == cname.as_bytes())
                {
                    out[0] = u64_p(subplans.get((pid - 1) as usize).as_ptr().cast::<PgNode>());
                    out[1] = pid as u64;
                    break;
                }
            }
        }
        4 => out[0] = expressions::runs_agg(ac.as_ptr(), a.as_ptr())?,
        5 => {
            let context = host_pg::cte_plan_context(ac)?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
            let probe_alt_node = expressions::copy_node(a)?;
            let mut host = PgCteHost::default();
            run_move_readers(&mut host, probe_alt_node)?;
            out[0] = u64_p(host_pg::cte_plan(ac, probe_alt_node, b)?);
        }
        6 => {
            let context = host_pg::cte_plan_context(ac)?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(context.cast()) };
            let adaptive = build_adaptive_query(a, b, d, c as i64)?;
            if adaptive.is_some() {
                let mut host = PgCteHost::default();
                run_prune_materialized_outputs(&mut host, adaptive)?;
                run_move_readers(&mut host, adaptive)?;
            }
            out[0] = u64_p(adaptive.as_ptr());
        }
        7 => {
            let prev = ADAPTIVE_ROUTING_ACTIVE.swap(b.is_some(), Ordering::Relaxed);
            let res = host_pg::cte_plan(ac, a, None);
            ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
            out[0] = u64_p(res?);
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
        u64_p(parse.as_ptr()),
        u64_p(alt_snap.as_ptr()),
        u64_p(plain.as_ptr()),
        u64_p(rewritten.as_ptr()),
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
    prev_hook: Option<host_pg::RelationStatsHook>,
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
    let prev = host_pg::swap_relation_stats_hook(Some(probe_once_relation_stats))?;
    PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        st.active = true;
        st.prev_hook = prev;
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
        host_pg::swap_relation_stats_hook(ph)?;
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
        let il = required_node::<sys::RelOptInfo>(&sh)?.indexlist().as_ptr();
        expressions::copy_bytes(sh, rel_p, rel_sz)?;
        set_fields!(sh, RelOptInfo, indexlist = il.cast());
        return Ok(shadow);
    }
    let shadow = mcxt.switch(|| -> Result<_, SiftError> {
        let sh = expressions::alloc_zero(rel_sz)?;
        expressions::copy_bytes(sh, rel_p, rel_sz)?;
        set_fields!(sh, RelOptInfo, indexlist = core::ptr::null_mut());
        let mut il = ptr::null_mut();
        let idxs = read::relopt_indexlist(planner_node(&rel_p));
        for &idx in crate::plan::host::client::ptr_list_ptrs(idxs.cast_const()) {
            let index = required_node::<sys::IndexOptInfo>(&idx)?;
            if index.unique() && index.nkeycolumns() as u64 == 1 && index.indpred().is_empty() {
                let u = expressions::alloc_zero(idx_sz)?;
                expressions::copy_bytes(u, idx, idx_sz)?;
                let key = expressions::alloc_zero(4)?;
                let k0 = arr_get(index.indexkeys().cast(), 4, 0, true);
                arr_set(key, 4, 0, k0)?;
                set_fields!(
                    u,
                    IndexOptInfo,
                    indexkeys = key.cast(),
                    sortopfamily = core::ptr::null_mut(),
                    hypothetical = true
                );
                il = p_lappend(il, u)?;
            }
        }
        set_fields!(sh, RelOptInfo, indexlist = il.cast());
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
    let Some(rte) = rte else { return Ok(false) };
    let root_id = root.and_then(|r| NonNull::new(r.as_ptr()));
    let rte_p: *mut PgNode = rte.as_ptr().cast();
    let entry = planner_node(&rte_p);
    let rk = read::rte_kind(entry);
    let is_subq_or_cte = (rk == PG_RTE_SUBQUERY && read::rte_inh(entry) == 0)
        || (rk == PG_RTE_CTE && read::rte_self_reference(entry) == 0);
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
    let has_ordered =
        rel.indexlist().of::<sys::IndexOptInfo>().any(|idx| !idx.sortopfamily().is_null() && idx.indpred().is_empty());
    if !has_ordered {
        return Ok(false);
    }
    let relid = read::rte_relid(entry) as u32;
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
    super::leaf::node_list(ctes).iter().any(|cte| {
        let nm = super::leaf::node_name(cte);
        crate::plan::cte::leaf::cstr_eq_str(nm, name)
    })
}

pub fn probe_once_open_rs() -> bool {
    PROBE_ONCE.with(|p| p.borrow().active)
}
