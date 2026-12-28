#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::fd_set_ptr;
use crate::plan::cte::leaf::{
    ADAPTIVE_ROUTING_ACTIVE, FD_ALIAS_NAME, FD_APP_PLANS, FD_CSCAN_PLANS, FD_CTE_MAT, FD_CTE_NAME,
    FD_CTE_QUERY, FD_CTE_REFCOUNT, FD_CTESCAN_ID, FD_IDXOPT_HYPO, FD_IDXOPT_INDPRED,
    FD_IDXOPT_KEYS, FD_IDXOPT_NKEYCOLS, FD_IDXOPT_SORTOPFAM, FD_IDXOPT_UNIQUE, FD_MAPP_PLANS,
    FD_NL_PARAMS, FD_PINFO_LEVEL, FD_PINFO_PARENT, FD_PINFO_PARSE, FD_PINFO_RTES, FD_PLAN_COST,
    FD_PLAN_EXTPARAM, FD_PLAN_INIT, FD_PLAN_LEFT, FD_PLAN_RIGHT, FD_PLAN_ROWS, FD_PSTMT_SUBPLANS,
    FD_PSTMT_TREE, FD_Q_CMD_TYPE, FD_Q_CTES, FD_Q_DCLAUSE, FD_Q_HAS_DIST_ON, FD_Q_HAS_SUBLINKS,
    FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_LIMIT_OPT, FD_Q_QUERY_ID, FD_Q_RTABLE,
    FD_Q_SCLAUSE, FD_Q_SETOPS, FD_Q_TLIST, FD_REL_IDXLIST, FD_RTE_ALIAS, FD_RTE_COLCOLLS,
    FD_RTE_COLTYPES, FD_RTE_COLTYPMODS, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_EREF,
    FD_RTE_IN_FROM, FD_RTE_KIND, FD_RTE_SELF_REF, FD_RTE_SUBQUERY, FD_SET_COMBINE_ALL,
    FD_SET_COMBINE_COLCOLLS, FD_SET_COMBINE_COLTYPES, FD_SET_COMBINE_COLTYPMODS,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_SL_LOC, FD_SL_SUBSELECT,
    FD_SL_TYPE, FD_SP_NAME, FD_SP_PLAN_ID, FD_SP_SL_TYPE, FD_SUBQ_SUBPLAN, FD_TE_RESNAME,
    FD_TE_SGREF, FD_VSD_REL, NK_QUERY, NK_RTE, PG_BOOL_NOT, PG_CMD_SELECT, PG_CTE_MAT_ALWAYS,
    PG_LIMIT_COUNT, PG_RTE_CTE, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_SET_COMBINE_UNION, PG_SL_CTE,
    PG_SL_EXISTS, PG_SL_EXPR, PROBE_ONCE, ProbedRelRs, QTW_EXAMINE_RTES_BEFORE,
    QTW_IGNORE_JOINALIASES, arr_get, arr_set, cstr_u64, fd_get, fd_set, is_adaptive_routing_active,
    node_tags, p_bms_empty, p_lappend, p_list_len, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{make_int_const, make_tle, make_var, walk_children};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT4OID, INT8OID};
use sift_cost::plan_tail::adaptive_keys::run_try_adaptive_key_plan;
use sift_host::SiftError;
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
                let rte = p_list_nth(rt, 0).cast::<PgNode>();
                if read::rte_kind(rte) == PG_RTE_SUBQUERY {
                    let al = fd_ptr(rte, FD_RTE_ALIAS);
                    if !al.is_null() {
                        let an = fd_get(al, FD_ALIAS_NAME);
                        if an != 0 {
                            let b = unsafe {
                                core::ffi::CStr::from_ptr(an as usize as *const core::ffi::c_char)
                            }
                            .to_bytes();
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
fn cte_name_used(ctes: *mut PgNode, name: &str) -> bool {
    p_list_slice(ctes).iter().any(|&cte| {
        crate::plan::cte::leaf::cstr_eq_str(fd_ptr(cte as usize as *mut PgNode, FD_CTE_NAME), name)
    })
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
fn shift_lifted_cte_levels(
    node: *mut PgNode,
    lifted: &[String],
    depth: i32,
) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    pg::ast_check_stack()?;
    let (_, k, _) = node_tags(node);
    if k == NK_QUERY {
        let kids = walk_children(node, true, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES)?;
        for c in kids {
            shift_lifted_cte_levels(c as usize as *mut PgNode, lifted, depth + 1)?;
        }
        return Ok(());
    }
    if k == NK_RTE {
        if read::rte_kind(node) == PG_RTE_CTE && fd_get(node, FD_RTE_SELF_REF) == 0 {
            let lvl = fd_get(node, FD_RTE_CTE_LVL) as i32;
            if lvl > depth
                || (lvl == depth
                    && lifted.iter().any(|s| {
                        crate::plan::cte::leaf::cstr_eq_str(fd_ptr(node, FD_RTE_CTENAME), s)
                    }))
            {
                fd_set(node, FD_RTE_CTE_LVL, (lvl + 2) as u64)?;
            }
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        shift_lifted_cte_levels(c as usize as *mut PgNode, lifted, depth)?;
    }
    Ok(())
}
fn tle_resname_node(tle: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let rn = fd_ptr(tle, FD_TE_RESNAME).cast::<PgNode>();
    if !rn.is_null() {
        expressions::make_string(PgPtr::new(rn)).map(|p: PgPtr| p.raw.cast::<PgNode>())
    } else {
        with_cstr("c", |s| {
            expressions::make_string(PgPtr::new(s)).map(|p: PgPtr| p.raw.cast::<PgNode>())
        })
    }
}
fn append_tle_type_info(tle: u64, lists: &mut [PgPtr; 3]) -> Result<[u64; 3], SiftError> {
    let ti = expressions::expression_info(PgPtr::new(read::tle_expr(tle as usize as *mut PgNode)))?;
    lists[0] = expressions::append_oid(lists[0], ti[0])?;
    lists[1] = expressions::append_int(lists[1], ti[1])?;
    lists[2] = expressions::append_oid(lists[2], ti[2])?;
    Ok(ti)
}
fn make_cte_rte_from_query(
    ctename: &str,
    cte_q: *mut PgNode,
    ctelevelsup: u32,
) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.raw.cast::<PgNode>();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let nm = with_cstr(ctename, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, nm)?;
    fd_set(rte, FD_RTE_CTE_LVL, u64::from(ctelevelsup))?;
    fd_set(rte, FD_RTE_SELF_REF, 0)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let mut cnames = 0;
    let mut cols = [PgPtr::default(); 3];
    for &tle in p_list_slice(read::query_target_list(cte_q).cast()) {
        if read::tle_resjunk(tle as usize as *mut PgNode) != 0 {
            continue;
        }
        cnames = p_lappend(
            cnames,
            (tle_resname_node(tle as usize as *mut PgNode)?) as usize as u64,
        )?;
        let _ = append_tle_type_info(tle, &mut cols)?;
    }
    fd_set_ptr(rte, FD_RTE_COLTYPES, cols[0].raw.cast::<PgNode>())?;
    fd_set_ptr(rte, FD_RTE_COLTYPMODS, cols[1].raw.cast::<PgNode>())?;
    fd_set_ptr(rte, FD_RTE_COLCOLLS, cols[2].raw.cast::<PgNode>())?;
    let eref = with_cstr(ctename, |s| {
        expressions::make_alias(PgPtr::new(s), pg_ptr(cnames))
            .map(|p: PgPtr| p.raw.cast::<PgNode>())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, eref)?;
    Ok(rte)
}
fn make_route_cte(
    route_name: &str,
    key_cte: *mut PgNode,
    threshold: i64,
) -> Result<*mut PgNode, SiftError> {
    let key_q = fd_ptr(key_cte, FD_CTE_QUERY);
    let key_name = cstr_u64(fd_get(key_cte, FD_CTE_NAME));
    let probe_q = expressions::new_query()?.raw.cast::<PgNode>();
    fd_set(probe_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    let krte = make_cte_rte_from_query(&key_name, key_q, 2)?;
    fd_set(probe_q, FD_Q_RTABLE, p_lappend(0, (krte) as usize as u64)?)?;
    fd_set_ptr(
        probe_q,
        FD_Q_JOINTREE,
        expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            Default::default(),
        )?
        .raw
        .cast::<PgNode>(),
    )?;
    let c1 = make_int_const(INT4OID, true, 1)?.cast::<PgNode>();
    fd_set(
        probe_q,
        FD_Q_TLIST,
        p_lappend(0, make_tle(c1.cast(), 1, None, false)?)?,
    )?;
    fd_set_ptr(
        probe_q,
        FD_Q_LIMIT_OFF,
        make_int_const(INT8OID, false, threshold)?.cast::<PgNode>(),
    )?;
    fd_set(probe_q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT)?;
    let sl = expressions::new_sublink()?.raw.cast::<PgNode>();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXISTS)?;
    fd_set_ptr(sl, FD_SL_SUBSELECT, probe_q)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;
    let route_q = expressions::new_query()?.raw.cast::<PgNode>();
    fd_set(route_q, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(route_q, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set_ptr(
        route_q,
        FD_Q_JOINTREE,
        expressions::from_expr(Default::default(), Default::default())?
            .raw
            .cast::<PgNode>(),
    )?;
    fd_set(
        route_q,
        FD_Q_TLIST,
        p_lappend(0, make_tle(sl.cast(), 1, Some("use_scan"), false)?)?,
    )?;
    let rcte = expressions::new_cte()?.raw.cast::<PgNode>();
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rcte, FD_CTE_NAME, rnm)?;
    fd_set(rcte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
    fd_set_ptr(rcte, FD_CTE_QUERY, route_q)?;
    fd_set(rcte, FD_CTE_REFCOUNT, 2)?;
    fd_set(
        rcte,
        crate::plan::cte::leaf::FD_CTE_LOC,
        (-1i32) as i64 as u64,
    )?;
    Ok(rcte)
}
fn make_route_sublink(route_name: &str) -> Result<*mut PgNode, SiftError> {
    let rte = expressions::new_rte()?.raw.cast::<PgNode>();
    fd_set(rte, FD_RTE_KIND, PG_RTE_CTE)?;
    let rnm = with_cstr(route_name, |s| expressions::copy_string(s.cast()))?;
    fd_set_ptr(rte, FD_RTE_CTENAME, rnm)?;
    fd_set(rte, FD_RTE_CTE_LVL, 2)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    let us = with_cstr("use_scan", |s| {
        expressions::make_string(PgPtr::new(s)).map(|p: PgPtr| p.raw.cast::<PgNode>())
    })?;
    let eref = with_cstr(route_name, |s| {
        expressions::make_alias(PgPtr::new(s), pg_ptr(p_lappend(0, (us) as usize as u64)?))
            .map(|p: PgPtr| p.raw.cast::<PgNode>())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, eref)?;
    fd_set_ptr(
        rte,
        FD_RTE_COLTYPES,
        expressions::append_oid(Default::default(), u64::from(BOOLOID))?
            .raw
            .cast::<PgNode>(),
    )?;
    fd_set_ptr(
        rte,
        FD_RTE_COLTYPMODS,
        expressions::append_int(Default::default(), (-1i32) as i64 as u64)?
            .raw
            .cast::<PgNode>(),
    )?;
    fd_set_ptr(
        rte,
        FD_RTE_COLCOLLS,
        expressions::append_oid(Default::default(), 0)?
            .raw
            .cast::<PgNode>(),
    )?;
    let sub = expressions::new_query()?.raw.cast::<PgNode>();
    fd_set(sub, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(sub, FD_Q_RTABLE, p_lappend(0, (rte) as usize as u64)?)?;
    fd_set_ptr(
        sub,
        FD_Q_JOINTREE,
        expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            Default::default(),
        )?
        .raw
        .cast::<PgNode>(),
    )?;
    let v = make_var(1, 1, BOOLOID, -1, 0, 0)? as usize as *mut PgNode;
    fd_set(
        sub,
        FD_Q_TLIST,
        p_lappend(0, make_tle(v.cast(), 1, Some("use_scan"), false)?)?,
    )?;
    let sl = expressions::new_sublink()?.raw.cast::<PgNode>();
    fd_set(sl, FD_SL_TYPE, PG_SL_EXPR)?;
    fd_set_ptr(sl, FD_SL_SUBSELECT, sub)?;
    fd_set(sl, FD_SL_LOC, (-1i32) as i64 as u64)?;
    Ok(sl)
}
fn wrap_arm_query(
    inner: *mut PgNode,
    alias_name: &str,
    gate_qual: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let arm = expressions::new_query()?.raw.cast::<PgNode>();
    let rte = expressions::new_rte()?.raw.cast::<PgNode>();
    let (mut colnames, mut tlist, mut attno) = (0u64, 0u64, 0i16);
    for &tle in p_list_slice(read::query_target_list(inner).cast()) {
        if read::tle_resjunk(tle as usize as *mut PgNode) != 0 {
            continue;
        }
        attno += 1;
        let rn = fd_ptr(tle as usize as *mut PgNode, FD_TE_RESNAME).cast::<PgNode>();
        colnames = append_column_name(colnames, rn)?;
        let ti =
            expressions::expression_info(PgPtr::new(read::tle_expr(tle as usize as *mut PgNode)))?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)? as usize
            as *mut PgNode;
        let out_te =
            expressions::target_entry(PgPtr::new(v), attno as i64 as u64, PgPtr::new(rn), 0)?
                .raw
                .cast::<PgNode>();
        tlist = p_lappend(tlist, (out_te) as usize as u64)?;
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set_ptr(rte, FD_RTE_SUBQUERY, inner)?;
    fd_set_ptr(
        rte,
        FD_RTE_ALIAS,
        with_cstr(alias_name, |s| {
            expressions::make_alias(PgPtr::new(s), Default::default())
                .map(|p: PgPtr| p.raw.cast::<PgNode>())
        })?,
    )?;
    set_reference_names(rte, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 1)?;
    fd_set(arm, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(arm, FD_Q_HAS_SUBLINKS, 1)?;
    fd_set(arm, FD_Q_RTABLE, p_lappend(0, (rte) as usize as u64)?)?;
    fd_set_ptr(
        arm,
        FD_Q_JOINTREE,
        expressions::from_expr(
            pg_ptr(p_lappend(0, checks::range_ref(1)?)?),
            PgPtr::new(gate_qual),
        )?
        .raw
        .cast::<PgNode>(),
    )?;
    fd_set(arm, FD_Q_TLIST, tlist)?;
    Ok(arm)
}
fn append_column_name(names: u64, name: *mut PgNode) -> Result<u64, SiftError> {
    let string =
        |text| expressions::make_string(PgPtr::new(text)).map(|node| node.raw.cast::<PgNode>());
    let node = if name.is_null() {
        with_cstr("c", string)?
    } else {
        string(name)?
    };
    p_lappend(names, node as usize as u64)
}
fn set_reference_names(rte: *mut PgNode, alias: &str, names: u64) -> Result<(), SiftError> {
    let reference = with_cstr(alias, |text| {
        expressions::make_alias(PgPtr::new(text), pg_ptr(names))
            .map(|node| node.raw.cast::<PgNode>())
    })?;
    fd_set_ptr(rte, FD_RTE_EREF, reference)
}
fn make_setop_arm_rte(arm: *mut PgNode, alias_name: &str) -> Result<u64, SiftError> {
    let rte = expressions::new_rte()?.raw.cast::<PgNode>();
    let mut colnames = 0u64;
    for &tle in p_list_slice(read::query_target_list(arm).cast()) {
        if read::tle_resjunk(tle as usize as *mut PgNode) == 0 {
            let rn = fd_ptr(tle as usize as *mut PgNode, FD_TE_RESNAME).cast::<PgNode>();
            colnames = append_column_name(colnames, rn)?;
        }
    }
    fd_set(rte, FD_RTE_KIND, PG_RTE_SUBQUERY)?;
    fd_set_ptr(rte, FD_RTE_SUBQUERY, arm)?;
    set_reference_names(rte, alias_name, colnames)?;
    fd_set(rte, FD_RTE_IN_FROM, 0)?;
    Ok((rte) as usize as u64)
}
fn build_adaptive_query(
    plain_q: *mut PgNode,
    alt_q: *mut PgNode,
    key_idx: i32,
    threshold: i64,
) -> Result<*mut PgNode, SiftError> {
    let Some(route_name) = unique_route_cte_name(plain_q.cast(), alt_q.cast()) else {
        return Ok(ptr::null_mut());
    };
    let mut lifted_ctes = 0u64;
    let mut lifted_names = Vec::new();
    let plain_ctes = fd_ptr(plain_q, FD_Q_CTES);
    for i in 0..=key_idx {
        let cte = expressions::copy_node(PgPtr::new(p_list_nth(plain_ctes, i as usize)))?
            .raw
            .cast::<PgNode>();
        let rc = fd_get(cte, FD_CTE_REFCOUNT) as i32;
        if i == key_idx {
            fd_set(cte, FD_CTE_MAT, PG_CTE_MAT_ALWAYS)?;
            fd_set(cte, FD_CTE_REFCOUNT, rc.max(3) as u64)?;
        } else {
            fd_set(cte, FD_CTE_REFCOUNT, (rc * 2).max(2) as u64)?;
        }
        lifted_ctes = p_lappend(lifted_ctes, (cte) as usize as u64)?;
        lifted_names.push(cstr_u64(fd_get(cte, FD_CTE_NAME)));
    }
    let key_cte =
        p_list_nth(lifted_ctes as usize as *mut PgNode, key_idx as usize).cast::<PgNode>();
    lifted_ctes = p_lappend(
        lifted_ctes,
        (make_route_cte(&route_name, key_cte, threshold)?) as usize as u64,
    )?;
    let small_q = expressions::copy_node(PgPtr::new(plain_q))?
        .raw
        .cast::<PgNode>();
    let large_q = expressions::copy_node(PgPtr::new(alt_q))?
        .raw
        .cast::<PgNode>();
    for q in [small_q.cast::<PgNode>(), large_q.cast::<PgNode>()] {
        let tail = expressions::copy_tail(
            PgPtr::new(fd_ptr(q, FD_Q_CTES).cast::<PgNode>()),
            (key_idx + 1) as u64,
        )?
        .raw
        .cast::<PgNode>();
        fd_set_ptr(q, FD_Q_CTES, tail)?;
        fd_set(q, FD_Q_SCLAUSE, 0)?;
        fd_set(q, FD_Q_DCLAUSE, 0)?;
        fd_set(q, FD_Q_HAS_DIST_ON, 0)?;
        fd_set_ptr(q, FD_Q_LIMIT_CNT, ptr::null_mut::<c_void>())?;
        fd_set_ptr(q, FD_Q_LIMIT_OFF, ptr::null_mut::<c_void>())?;
        fd_set(q, FD_Q_LIMIT_OPT, PG_LIMIT_COUNT)?;
        shift_lifted_cte_levels(q.cast(), &lifted_names, -1)?;
        let mut host = PgCteHost;
        run_move_readers(&mut host, PgPtr::new(q))?;
    }
    let not_sl = expressions::bool_expr(
        PG_BOOL_NOT,
        pg_ptr(p_lappend(
            0,
            (make_route_sublink(&route_name)?) as usize as u64,
        )?),
    )?
    .raw
    .cast::<PgNode>();
    let arm1 = wrap_arm_query(small_q, ADAPTIVE_SMALL_ALIAS, not_sl.cast())?;
    let arm2 = wrap_arm_query(
        large_q,
        ADAPTIVE_LARGE_ALIAS,
        make_route_sublink(&route_name)?.cast(),
    )?;
    let setop = expressions::new_set_operation()?.raw.cast::<PgNode>();
    fd_set(setop, FD_SET_COMBINE_OP, PG_SET_COMBINE_UNION)?;
    fd_set(setop, FD_SET_COMBINE_ALL, 1)?;
    fd_set(setop, FD_SET_COMBINE_LARG, checks::range_ref(1)?)?;
    fd_set(setop, FD_SET_COMBINE_RARG, checks::range_ref(2)?)?;
    let adaptive = expressions::new_query()?.raw.cast::<PgNode>();
    fd_set(adaptive, FD_Q_CMD_TYPE, PG_CMD_SELECT)?;
    fd_set(adaptive, FD_Q_QUERY_ID, fd_get(plain_q, FD_Q_QUERY_ID))?;
    fd_set_ptr(adaptive, FD_Q_CTES, lifted_ctes as usize as *mut PgNode)?;
    let r1 = make_setop_arm_rte(arm1, "*SELECT* 1")?;
    let r2 = make_setop_arm_rte(arm2, "*SELECT* 2")?;
    fd_set(adaptive, FD_Q_RTABLE, p_lappend(p_lappend(0, r1)?, r2)?)?;
    fd_set_ptr(
        adaptive,
        FD_Q_JOINTREE,
        expressions::from_expr(Default::default(), Default::default())?
            .raw
            .cast::<PgNode>(),
    )?;
    fd_set_ptr(adaptive, FD_Q_SETOPS, setop)?;
    let mut cols = [PgPtr::default(); 3];
    let mut out_tl = 0;
    let mut attno = 0i16;
    for &tle in p_list_slice(read::query_target_list(plain_q).cast()) {
        if read::tle_resjunk(tle as usize as *mut PgNode) != 0 {
            continue;
        }
        attno += 1;
        let ti = append_tle_type_info(tle, &mut cols)?;
        let v = make_var(1, attno, ti[0] as u32, ti[1] as i32, ti[2] as u32, 0)? as usize
            as *mut PgNode;
        let ote = expressions::target_entry(
            PgPtr::new(v),
            attno as i64 as u64,
            PgPtr::new(fd_ptr(tle as usize as *mut PgNode, FD_TE_RESNAME).cast::<PgNode>()),
            0,
        )?
        .raw
        .cast::<PgNode>();
        fd_set(
            ote,
            FD_TE_SGREF,
            fd_get(tle as usize as *mut PgNode, FD_TE_SGREF),
        )?;
        out_tl = p_lappend(out_tl, (ote) as usize as u64)?;
    }
    fd_set_ptr(setop, FD_SET_COMBINE_COLTYPES, cols[0].raw.cast::<PgNode>())?;
    fd_set_ptr(
        setop,
        FD_SET_COMBINE_COLTYPMODS,
        cols[1].raw.cast::<PgNode>(),
    )?;
    fd_set_ptr(setop, FD_SET_COMBINE_COLCOLLS, cols[2].raw.cast::<PgNode>())?;
    fd_set(adaptive, FD_Q_TLIST, out_tl)?;
    for field in [FD_Q_SCLAUSE, FD_Q_DCLAUSE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF] {
        let copied = expressions::copy_node(pg_ptr(fd_get(plain_q, field)))?;
        fd_set(adaptive, field, (copied.raw) as usize as u64)?;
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
                let (_, _, pk) = node_tags(a.cast());
                let mut flags = 0u64;
                if pk == 20 && (expressions::scan_flags(a.cast())? & 2) != 0 {
                    flags |= 1;
                }
                let rt = fd_ptr(a, FD_PLAN_RIGHT);
                if pk == 3
                    && (fd_get(a, FD_NL_PARAMS) != 0
                        || (!rt.is_null() && !p_bms_empty(fd_ptr(rt, FD_PLAN_EXTPARAM))))
                {
                    flags |= 2;
                }
                out[0] = flags;
                out[1] = fd_get(a, FD_PLAN_LEFT);
                out[2] = (rt) as usize as u64;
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
            let subplans = fd_ptr(a, FD_PSTMT_SUBPLANS);
            let nsub = p_list_len(subplans) as i32;
            for &sp in p_list_slice(fd_ptr(b, FD_PLAN_INIT)) {
                if fd_get(sp as usize as *mut PgNode, FD_SP_SL_TYPE) == PG_SL_CTE {
                    let pn = fd_get(sp as usize as *mut PgNode, FD_SP_NAME);
                    let pid = fd_get(sp as usize as *mut PgNode, FD_SP_PLAN_ID) as i32;
                    if pn != 0 && pid >= 1 && pid <= nsub {
                        let s = cstr_u64(pn);
                        if s == pname || s == cname {
                            out[0] = (p_list_nth(subplans, (pid - 1) as usize)) as usize as u64;
                            out[1] = pid as i64 as u64;
                            break;
                        }
                    }
                }
            }
        }
        4 => out[0] = expressions::runs_agg(ac_ptr as usize as *mut PgNode, a.cast())?,
        5 => {
            let ctxs = cte::plan(&[4, ac_ptr, 0, 0, 0, 0, 0, 0])?;
            expressions::switch_context(ctxs[0].cast())?;
            let probe_alt = expressions::copy_node(PgPtr::new(a))?.raw;
            let mut host = PgCteHost;
            run_move_readers(&mut host, PgPtr::new(probe_alt))?;
            out[0] = (cte::plan(&[
                2,
                ac_ptr,
                (probe_alt) as usize as u64,
                (b) as usize as u64,
                0,
                0,
                0,
                0,
            ])?[0]) as usize as u64;
        }
        6 => {
            let ctxs = cte::plan(&[4, ac_ptr, 0, 0, 0, 0, 0, 0])?;
            expressions::switch_context(ctxs[0].cast())?;
            let adaptive = build_adaptive_query(a, b.cast(), d, c as i64)?.cast::<PgNode>();
            if !adaptive.is_null() {
                let mut host = PgCteHost;
                run_prune_materialized_outputs(&mut host, PgPtr::new(adaptive))?;
                run_move_readers(&mut host, PgPtr::new(adaptive))?;
            }
            expressions::switch_context(ctxs[1].cast())?;
            out[0] = (adaptive) as usize as u64;
        }
        7 => {
            let prev = ADAPTIVE_ROUTING_ACTIVE.swap(!b.is_null(), Ordering::Relaxed);
            let res = cte::plan(&[3, ac_ptr, (a) as usize as u64, 0, 0, 0, 0, 0]);
            ADAPTIVE_ROUTING_ACTIVE.store(prev, Ordering::Relaxed);
            out[0] = (res?[0]) as usize as u64;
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
        adaptive_ext(
            (ac_ptr) as usize as u64,
            op,
            a as usize as *mut PgNode,
            b as usize as *mut PgNode,
            c,
            d,
        )
    });
    let host = PtRestHost::new(&_ext);
    run_try_adaptive_key_plan(
        &host,
        (parse) as usize as u64,
        (alt_snap) as usize as u64,
        (plain) as usize as u64,
        (rewritten) as usize as u64,
    )
}
pub fn probe_once_begin_rs() -> Result<bool, SiftError> {
    let already = PROBE_ONCE.with(|p| p.borrow().active);
    if already {
        return Ok(false);
    }
    let mcxt = expressions::current_context()?;
    let prev = cte::plan(&[9, 1, 0, 0, 0, 0, 0, 0])?[0].cast::<PgNode>();
    PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        st.active = true;
        st.prev_hook = (prev) as usize as u64;
        st.mcxt = (mcxt) as usize as u64;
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
fn rel_for_rte_rs(root: *mut PgNode, rte: *mut PgNode) -> u64 {
    if root.is_null() {
        return 0;
    }
    let rtes = fd_ptr(root, FD_PINFO_RTES).cast::<*mut PgNode>();
    // SAFETY: `root` is a live `PlannerInfo`.
    let rels = unsafe { sift_pg_sys::pg_planner_rels(root.cast()) }.cast::<*mut PgNode>();
    // SAFETY: `root` is a live `PlannerInfo`.
    let sz = unsafe { sift_pg_sys::pg_planner_rel_count(root.cast()) } as usize;
    if rtes.is_null() || rels.is_null() || sz <= 1 {
        return 0;
    }
    // SAFETY: `simple_rte_array` and `simple_rel_array` have `simple_rel_array_size` entries.
    let (rte_slice, rel_slice) = unsafe {
        (
            core::slice::from_raw_parts(rtes, sz),
            core::slice::from_raw_parts(rels, sz),
        )
    };
    for rti in 1..sz {
        if rte_slice[rti] == rte {
            let r = crate::plan::join::pg::u64_p(rel_slice[rti]);
            if r != 0 {
                return r;
            }
        }
    }
    0
}
fn shadow_rel_for_rs(
    relid: u32,
    root: u64,
    rel: *mut PgNode,
    mcxt: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let existing = PROBE_ONCE.with(|p| {
        p.borrow()
            .probed
            .iter()
            .find(|(id, _)| *id == relid)
            .and_then(|(_, pr)| {
                pr.shadows
                    .iter()
                    .find(|&&(rt, rl, _)| rt == root && rl as usize as *mut PgNode == rel)
                    .map(|&(_, _, sh)| sh)
            })
    });
    let sizes = expressions::plan_sizes()?;
    let rel_sz = sizes & 0xffff;
    let idx_sz = (sizes >> 16) & 0xffff;
    if let Some(sh) = existing {
        let sh = sh as usize as *mut PgNode;
        let il = fd_ptr(sh, FD_REL_IDXLIST);
        expressions::copy_bytes(sh, rel, rel_sz)?;
        fd_set_ptr(sh, FD_REL_IDXLIST, il)?;
        return Ok(sh);
    }
    let old = expressions::switch_context(mcxt)?;
    let res = (|| -> Result<*mut PgNode, SiftError> {
        let sh = expressions::alloc_zero(rel_sz)?;
        expressions::copy_bytes(sh, rel, rel_sz)?;
        fd_set_ptr(sh, FD_REL_IDXLIST, ptr::null_mut::<c_void>())?;
        let mut il = 0u64;
        let idxs = read::relopt_indexlist(rel);
        for &idx in crate::plan::host::client::ptr_list_slice(idxs.cast_const()) {
            if fd_get(idx as usize as *mut PgNode, FD_IDXOPT_UNIQUE) != 0
                && fd_get(idx as usize as *mut PgNode, FD_IDXOPT_NKEYCOLS) == 1
                && fd_get(idx as usize as *mut PgNode, FD_IDXOPT_INDPRED) == 0
            {
                let u = expressions::alloc_zero(idx_sz)?;
                expressions::copy_bytes(u, idx as usize as *mut PgNode, idx_sz)?;
                let key = expressions::alloc_zero(4)?;
                let k0 = arr_get(
                    fd_ptr(idx as usize as *mut PgNode, FD_IDXOPT_KEYS),
                    4,
                    0,
                    true,
                );
                arr_set(key, 4, 0, k0)?;
                fd_set_ptr(u, FD_IDXOPT_KEYS, key)?;
                fd_set(u, FD_IDXOPT_SORTOPFAM, 0)?;
                fd_set(u, FD_IDXOPT_HYPO, 1)?;
                il = p_lappend(il, (u) as usize as u64)?;
            }
        }
        fd_set_ptr(sh, FD_REL_IDXLIST, il as usize as *mut PgNode)?;
        Ok(sh)
    })();
    let _ = expressions::switch_context(old);
    let sh = res?;
    PROBE_ONCE.with(|p| {
        if let Some((_, pr)) = p
            .borrow_mut()
            .probed
            .iter_mut()
            .find(|(id, _)| *id == relid)
        {
            pr.shadows
                .push((root, (rel) as usize as u64, (sh) as usize as u64));
        }
    });
    Ok(sh)
}
pub fn probe_once_stats_hook_rs(
    root: u64,
    rte: *mut PgNode,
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
            if expressions::relation_stats(
                prev as usize as *mut PgNode,
                root as usize as *mut PgNode,
                rte,
                attnum as i64 as u64,
                vardata as usize as *mut PgNode,
            )? != 0
            {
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
    let vrel = fd_get(vardata as usize as *mut PgNode, FD_VSD_REL);
    let rel = if vrel != 0 && root != 0 {
        let rti = read::relopt_relid(vrel as usize as *mut PgNode) as usize;
        let rtes = fd_ptr(root as usize as *mut PgNode, FD_PINFO_RTES).cast::<*mut PgNode>();
        // SAFETY: `root` is a live `PlannerInfo`.
        let sz = unsafe { sift_pg_sys::pg_planner_rel_count(root as usize as *const _) } as usize;
        if !rtes.is_null() && rti > 0 && rti < sz && unsafe { *rtes.add(rti) } == rte {
            vrel
        } else {
            rel_for_rte_rs(root as usize as *mut PgNode, rte)
        }
    } else {
        rel_for_rte_rs(root as usize as *mut PgNode, rte)
    };
    if rel == 0 {
        return Ok(false);
    }
    let indexes = read::relopt_indexlist(rel as usize as *mut PgNode);
    let f_sortop = sift_pg_sys::pg_ap_field(FD_IDXOPT_SORTOPFAM);
    let f_indpred = sift_pg_sys::pg_ap_field(FD_IDXOPT_INDPRED);
    let has_ordered = crate::plan::host::client::ptr_list_slice(indexes.cast_const())
        .iter()
        .any(|&idx| {
            let idx = idx as usize as *mut PgNode;
            // SAFETY: `idx` is a live `IndexOptInfo` from `rel->indexlist`.
            unsafe {
                f_sortop.read(idx.cast_const().cast()) != 0
                    && f_indpred.read(idx.cast_const().cast()) == 0
            }
        });
    if !has_ordered {
        return Ok(false);
    }
    let relid = read::rte_relid(rte) as u32;
    let is_first = PROBE_ONCE.with(|p| {
        let mut st = p.borrow_mut();
        if let Some((_, en)) = st.probed.iter().find(|(id, _)| *id == relid) {
            en.first_rel == rel
        } else {
            st.probed.push((
                relid,
                ProbedRelRs {
                    first_rel: rel,
                    shadows: Vec::new(),
                },
            ));
            true
        }
    });
    if is_first {
        return Ok(false);
    }
    if vrel == rel {
        let sh = shadow_rel_for_rs(
            relid,
            root,
            rel as usize as *mut PgNode,
            mcxt as usize as *mut PgNode,
        )?;
        fd_set_ptr(vardata as usize as *mut PgNode, FD_VSD_REL, sh)?;
    }
    cte::plan(&[
        11,
        (rte) as usize as u64,
        vardata,
        attnum as i64 as u64,
        0,
        0,
        0,
        0,
    ])?;
    Ok(true)
}
