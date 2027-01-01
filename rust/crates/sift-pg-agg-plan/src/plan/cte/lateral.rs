#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::join;
use crate::plan::bridge::ast_helpers;
use crate::plan::bridge::pg_ast::{NodePtr, pg_equal};
use crate::plan::consts::{F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_UNNEST_ANYARRAY};
use crate::plan::cte::leaf::{
    FD_AGG_FILTER, FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CVIO_ARG, FD_FE_ARGS, FD_FROM_LIST, FD_FROM_QUALS,
    FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE, FD_NTEST_ARG, FD_NTEST_LOC, FD_NTEST_TYPE,
    FD_OPER_ARGS, FD_Q_GCLAUSE, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_TLIST, FD_RELABEL_ARG, FD_RTE_EREF,
    FD_RTE_JTYPE, FD_RTE_LATERAL, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_RTR_RTI, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_TE_EXPR, FD_TE_RESNO, FD_VAR_LVLSUP, FD_VAR_NULLING, NK_AGGREF, NK_CONST, NK_CVIO, NK_FUNC, NK_OP, NK_QUERY,
    NK_RELABEL, NK_SUBLINK, NK_VAR, PG_JOIN_INNER, PG_JOIN_LEFT, PG_NTEST_IS_NOT_NULL, PL_DEFAULT_COLLATION_OID,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, arr_get, arr_set, fd_addr, fd_get,
    fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_add, p_bms_empty, p_bms_free, p_bms_member, p_bms_members, p_lappend,
    p_list_free, p_list_len, p_list_nth, p_list_of, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{
    WalkCtrl, make_bool_const, make_null_const_like, make_tle, make_var, mutate_expr, mutate_query, walk_children,
    walk_expr, walk_query,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use crate::plan::unnest::jsonb;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

use sift_vec::cte_plan::lateral_engine::{
    run_drop_level, run_inline_laterals, run_inline_mappings, run_lateral_raising_ok, run_place_dimension_unnests,
};
use sift_vec::cte_plan::pg::PgAstHost;

struct InlineSpec<'pg> {
    rti: u32,
    outer_oj: u32,
    elem_rti: u32,
    dim_rti: u32,
    cols: Vec<NodeOpt<'pg>>,
}

fn split_null_mut_rec<'pg>(
    node: NodeOpt<'pg>,
    elem_rti: u32,
    dim_rti: u32,
    elem_null: NodeOpt<'pg>,
    dim_null: NodeOpt<'pg>,
    depth: i32,
) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_QUERY {
        return mutate_query(node.node(), 0, &mut |c| {
            Ok(Some(
                split_null_mut_rec(unsafe { borrow_node(c) }, elem_rti, dim_rti, elem_null, dim_null, depth + 1)?
                    .node(),
            ))
        })
        .map(|p| unsafe { borrow_node(p) });
    }
    mutate_expr(node.node(), &mut |n| {
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR {
            let v = expressions::copy_node(unsafe { borrow_node(n) })?.node();
            if read::var_levelsup(v) as i32 == depth {
                let vno = read::var_no(v) as u32;
                let nr = read::var_nulling(v).cast::<PgNode>();
                if vno == dim_rti {
                    fd_set_ptr(
                        v,
                        FD_VAR_NULLING,
                        expressions::bitmap_union(unsafe { borrow_node(nr) }, dim_null)?.node(),
                    );
                } else if vno == elem_rti {
                    fd_set_ptr(
                        v,
                        FD_VAR_NULLING,
                        expressions::bitmap_union(unsafe { borrow_node(nr) }, elem_null)?.node(),
                    );
                }
            }
            return Ok(Some(v));
        }
        if nk == NK_QUERY {
            return Ok(Some(
                split_null_mut_rec(unsafe { borrow_node(n) }, elem_rti, dim_rti, elem_null, dim_null, depth)?.node(),
            ));
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}

fn inline_mut_rec<'pg>(
    node: NodeOpt<'pg>,
    spec: &InlineSpec<'pg>,
    depth: i32,
    qtw_flags: u64,
) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_QUERY {
        return mutate_query(node.node(), qtw_flags, &mut |c| {
            Ok(Some(inline_mut_rec(unsafe { borrow_node(c) }, spec, depth + 1, 0)?.node()))
        })
        .map(|p| unsafe { borrow_node(p) });
    }
    mutate_expr(node.node(), &mut |n| {
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR && read::var_levelsup(n) as i32 == depth && read::var_no(n) as u32 == spec.rti {
            let att = read::var_attno(n) as i32;
            if att >= 1
                && let Some(&col_expr) = spec.cols.get((att - 1) as usize)
                && col_expr.is_some()
            {
                let col = expressions::copy_node(col_expr)?;
                let vnull = read::var_nulling(n).cast::<PgNode>();
                let r = if spec.dim_rti != 0 && spec.outer_oj != 0 {
                    let e_null = expressions::bitmap_delete(
                        expressions::bitmap_copy(unsafe { borrow_node(vnull) })?,
                        u64::from(spec.rti),
                    )?;
                    let d_null = expressions::bitmap_delete(
                        expressions::bitmap_delete(
                            expressions::bitmap_copy(unsafe { borrow_node(vnull) })?,
                            u64::from(spec.rti),
                        )?,
                        u64::from(spec.outer_oj),
                    )?;
                    split_null_mut_rec(col, spec.elem_rti, spec.dim_rti, e_null, d_null, 0)?.node()
                } else {
                    let sing = expressions::bitmap_singleton(u64::from(spec.rti))?;
                    expressions::add_nulling(col, sing, unsafe { borrow_node(vnull) })?.node()
                };
                pg::ast_increment_levels(r, i64::from(depth), 0)?;
                return Ok(Some(r));
            }
        }
        if nk == NK_QUERY {
            return Ok(Some(inline_mut_rec(unsafe { borrow_node(n) }, spec, depth, 0)?.node()));
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}

fn cols_walk_rec<'pg>(
    node: NodeOpt<'pg>,
    rti: u32,
    jrti: u32,
    raising: NodeOpt<'pg>,
    depth: i32,
    whole: &mut bool,
    read: &mut NodeOpt<'pg>,
) -> Result<(), SiftError> {
    if node.is_none() {
        return Ok(());
    }
    pg::ast_check_stack()?;
    if expressions::const_list(node)? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_VAR && read::var_levelsup(node.node()) as i32 == depth {
        let vno = read::var_no(node.node()) as u32;
        if jrti != 0 && vno == jrti {
            *whole = true;
        }
        if vno == rti {
            let att = read::var_attno(node.node()) as i32;
            if att <= 0 {
                *whole = true;
            } else if p_bms_member(raising.node(), att) {
                *read = unsafe { borrow_node(p_bms_add(read.node(), att)?) };
            }
            return Ok(());
        }
    }
    if k == NK_QUERY {
        for c in walk_children(node.node(), true, 0)? {
            cols_walk_rec(unsafe { borrow_node(c) }, rti, jrti, raising, depth + 1, whole, read)?;
        }
        return Ok(());
    }
    for c in walk_children(node.node(), false, 0)? {
        cols_walk_rec(unsafe { borrow_node(c) }, rti, jrti, raising, depth, whole, read)?;
    }
    Ok(())
}

fn always_read_rec<'pg>(n: NodeOpt<'pg>, rti: u32, always: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
    if n.is_none() {
        return Ok(());
    }
    let (_, k, _) = node_tags(n.node());
    if k == NK_VAR {
        if read::var_levelsup(n.node()) == 0 && read::var_no(n.node()) as u32 == rti {
            let att = read::var_attno(n.node()) as i32;
            if att > 0 {
                *always = unsafe { borrow_node(p_bms_add(always.node(), att)?) };
            }
        }
    } else if k == NK_FUNC || k == NK_OP {
        let args = fd_ptr(n.node(), if k == NK_FUNC { FD_FE_ARGS } else { FD_OPER_ARGS });
        for &a in p_list_slice(args) {
            always_read_rec(unsafe { borrow_node(a) }, rti, always)?;
        }
    } else if k == NK_RELABEL {
        always_read_rec(crate::plan::cte::leaf::child(n, FD_RELABEL_ARG), rti, always)?;
    } else if k == NK_CVIO {
        always_read_rec(crate::plan::cte::leaf::child(n, FD_CVIO_ARG), rti, always)?;
    }
    Ok(())
}

fn agg_args_walk<'pg>(node: NodeOpt<'pg>, rti: u32, always: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
    walk_expr(node.node(), true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
            if fd_ptr(n, FD_AGG_FILTER).is_null() {
                for &te in p_list_slice(read::agg_args(n).cast()) {
                    always_read_rec(unsafe { borrow_node(read::tle_expr(te)) }, rti, always)?;
                }
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}

fn lifted_expr<'pg>(e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let cp = expressions::copy_node(e)?;
    pg::ast_increment_levels(cp.node(), -1, 1)?;
    Ok(cp)
}

fn output_of(s: NodeOpt<'_>, rte: NodeOpt<'_>, e: NodeOpt<'_>, name: &str) -> Result<i16, SiftError> {
    let mut at = 0usize;
    let tlist = read::query_target_list(s.node()).cast::<PgNode>();
    for &o in p_list_slice(tlist) {
        let rj = read::tle_resjunk(o) != 0;
        if !rj && pg_equal(unsafe { borrow_node(read::tle_expr(o)) }, e)? {
            return Ok(read::tle_resno(o) as i16);
        }
        if !rj {
            at += 1;
        }
    }
    let te = make_tle(expressions::copy_node(e)?, (at + 1) as i16, Some(name), false)?;
    let new_tl = expressions::insert(unsafe { borrow_node(tlist) }, at as u64, unsafe { borrow_node(te) })?.node();
    fd_set_ptr(s.node(), FD_Q_TLIST, new_tl);
    let eref = fd_ptr(rte.node(), FD_RTE_EREF);
    let sn = with_cstr(name, |sp| expressions::make_string(unsafe { borrow_node(sp) }).map(|p: NodeOpt<'_>| p.node()))?;
    fd_set_ptr(eref, FD_ALIAS_COLNAMES, p_lappend(fd_ptr(eref, FD_ALIAS_COLNAMES), sn)?);
    for (idx, &o) in p_list_slice(new_tl).iter().enumerate() {
        fd_set(o, FD_TE_RESNO, (idx + 1) as u64);
    }
    Ok(read::tle_resno(te) as i16)
}

fn hoist_mut<'pg>(node: NodeOpt<'pg>, rti: u32, s: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    mutate_expr(node.node(), &mut |n| {
        if node_tags(n).1 == NK_VAR {
            let lvl = read::var_levelsup(n);
            if lvl == 0 {
                let att = output_of(s, rte, unsafe { borrow_node(n) }, "sift_col")?;
                let v = make_var(
                    rti,
                    att,
                    read::var_type(n) as u32,
                    expressions::expression_info(unsafe { borrow_node(n) })?[1] as i32,
                    read::var_collid(n) as u32,
                    0,
                )?;
                return Ok(Some(crate::pg::node_ptr(v)));
            }
            let cp = expressions::copy_node(unsafe { borrow_node(n) })?.node();
            fd_set(cp, FD_VAR_LVLSUP, lvl - 1);
            return Ok(Some(cp));
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}

fn gate_each_expr<'pg>(elem_rti: u32, dim_rti: u32, e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let null_without = if node_tags(e.node()).1 == NK_VAR {
        let vno = read::var_no(e.node()) as u32;
        read::var_levelsup(e.node()) == 0 && (vno == elem_rti || vno == dim_rti)
    } else if checks::nonstrict(e)? != 0 {
        false
    } else {
        let rels = expressions::varnos(e)?.node();
        p_bms_member(rels, elem_rti as i32) || p_bms_member(rels, dim_rti as i32)
    };
    if null_without {
        return Ok(e);
    }
    let nt = expressions::new_null_test()?.node();
    fd_set_ptr(nt, FD_NTEST_ARG, crate::pg::node_ptr(make_var(elem_rti, 1, TEXTOID, -1, PL_DEFAULT_COLLATION_OID, 0)?));
    fd_set(nt, FD_NTEST_TYPE, PG_NTEST_IS_NOT_NULL);
    fd_set(nt, FD_NTEST_LOC, (-1i32) as i64 as u64);
    checks::case_when(u64_p(nt), e.node()).map(|p| unsafe { borrow_node(p) })
}

fn reads_walk_rec(node: NodeOpt<'_>, rti: u32, jrti: u32, around: NodeOpt<'_>, level: i32) -> Result<bool, SiftError> {
    crate::plan::cte::tree::walk_with_depth(node, level, QTW_IGNORE_JOINALIASES, &mut |n, d| {
        if node_tags(n).1 == NK_VAR {
            let vno = read::var_no(n) as u32;
            let hit = read::var_levelsup(n) as i32 == d
                && (vno == rti || (jrti != 0 && vno == jrti) || p_bms_member(around.node(), vno as i32));
            return Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        Ok(WalkCtrl::Recurse)
    })
}

struct LatHost;
impl PgAstHost for LatHost {
    type Error = SiftError;
    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost(core::marker::PhantomData)
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        let a_ptr = crate::pg::node_ptr(a);
        let b_ptr = crate::pg::node_ptr(b);
        let arg = |idx: usize| crate::pg::node_ptr(in_u64.get(idx).copied().unwrap_or(0));
        match op {
            400 => match c {
                0 => out[0] = arr_get(a_ptr, 8, 0, false),
                1 => {
                    out[0] = u64_p(fd_addr(a_ptr, FD_JOIN_LARG));
                    out[1] = u64_p(fd_addr(a_ptr, FD_JOIN_RARG));
                }
                -1 => arr_set(a_ptr, 8, 0, b)?,
                k if k >= 2 => out[0] = u64_p(expressions::list_slot(unsafe { borrow_node(a_ptr) }, (k - 2) as u64)?),
                _ => {}
            },
            401 => {
                let ev = pg::evaluate_node(0, fd_ptr(a_ptr, FD_Q_LIMIT_CNT))?;
                if ev.ok != 0 && !ev.node.is_null() && node_tags(ev.node).1 == NK_CONST {
                    let ci = pg::constant_value(ev.node, 0)?;
                    out[0] = u64::from(ci.is_null == 0 && ci.ty as u32 == INT8OID && ci.value == 1);
                }
            }
            402 | 411 => {
                let mut whole = false;
                let mut read_cols = None;
                if op == 411 {
                    for ch in walk_children(a_ptr, true, QTW_IGNORE_JOINALIASES)? {
                        cols_walk_rec(
                            unsafe { borrow_node(ch) },
                            c as u32,
                            b as u32,
                            None,
                            0,
                            &mut whole,
                            &mut read_cols,
                        )?;
                    }
                    out[0] = u64::from(whole);
                } else {
                    let raising = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                    let tl = read::query_target_list(a_ptr).cast::<PgNode>();
                    let hv = fd_ptr(a_ptr, FD_Q_HAVING);
                    cols_walk_rec(
                        unsafe { borrow_node(tl) },
                        c as u32,
                        b as u32,
                        unsafe { borrow_node(raising) },
                        0,
                        &mut whole,
                        &mut read_cols,
                    )?;
                    cols_walk_rec(
                        unsafe { borrow_node(hv) },
                        c as u32,
                        b as u32,
                        unsafe { borrow_node(raising) },
                        0,
                        &mut whole,
                        &mut read_cols,
                    )?;
                    let mut always = None;
                    for &sgc in p_list_slice(fd_ptr(a_ptr, FD_Q_GCLAUSE)) {
                        let e = expressions::sort_expression(unsafe { borrow_node(sgc) }, unsafe { borrow_node(tl) })?
                            .node();
                        let ug = checks::ungroup_expr(a_ptr, e)?;
                        always_read_rec(unsafe { borrow_node(ug) }, c as u32, &mut always)?;
                    }
                    agg_args_walk(unsafe { borrow_node(tl) }, c as u32, &mut always)?;
                    agg_args_walk(unsafe { borrow_node(hv) }, c as u32, &mut always)?;
                    out[0] = expressions::bitmap_subset(read_cols, always)?;
                    p_bms_free(raising);
                    p_bms_free(read_cols.node());
                    p_bms_free(always.node());
                }
            }
            403 => {
                let j = arg(0);
                let rte = arg(1);
                let mode = in_u64.get(2).copied().unwrap_or(0);
                let sub = fd_ptr(rte, FD_RTE_SUBQUERY);
                let jrti = fd_get(j, FD_JOIN_RTI) as u32;
                let mut cols: Vec<NodeOpt<'_>> = Vec::new();
                if mode == 0 {
                    let found_att = output_of(
                        unsafe { borrow_node(sub) },
                        unsafe { borrow_node(rte) },
                        unsafe { borrow_node(make_bool_const(true)?) },
                        "sift_found",
                    )?;
                    let found = make_var(c as u32, found_att, BOOLOID, -1, 0, 0)?;
                    let n_tl = p_list_len(read::query_target_list(sub).cast());
                    cols.resize(n_tl, None);
                    for &idx in in_i32 {
                        let te = p_list_nth(read::query_target_list(sub).cast(), (idx - 1) as usize);
                        let orig = read::tle_expr(te);
                        let hoisted =
                            hoist_mut(unsafe { borrow_node(orig) }, c as u32, unsafe { borrow_node(sub) }, unsafe {
                                borrow_node(rte)
                            })?;
                        cols[(idx - 1) as usize] = unsafe { borrow_node(checks::case_when(found, hoisted.node())?) };
                        fd_set_ptr(te, FD_TE_EXPR, make_null_const_like(unsafe { borrow_node(orig) })?);
                    }
                } else {
                    let sub_quals = fd_ptr(fd_ptr(sub, FD_Q_JOINTREE), FD_FROM_QUALS);
                    let jtype = fd_get(j, FD_JOIN_TYPE);
                    for &te in p_list_slice(read::query_target_list(sub).cast()) {
                        let e = lifted_expr(unsafe { borrow_node(read::tle_expr(te)) })?;
                        let col = if !sub_quals.is_null() && jtype == PG_JOIN_LEFT {
                            unsafe {
                                borrow_node(checks::case_when(
                                    u64_p(lifted_expr(borrow_node(sub_quals))?.node()),
                                    e.node(),
                                )?)
                            }
                        } else {
                            e
                        };
                        cols.push(col);
                    }
                    if jtype == PG_JOIN_INNER {
                        let qjt = fd_ptr(a_ptr, FD_Q_JOINTREE);
                        let mut conds =
                            expressions::implicit_ands(unsafe { borrow_node(fd_ptr(qjt, FD_FROM_QUALS)) })?.node();
                        let jq = fd_ptr(j, FD_JOIN_QUALS);
                        if !jq.is_null() {
                            conds = p_lappend(conds, jq)?;
                        }
                        if !sub_quals.is_null() {
                            conds = p_lappend(conds, lifted_expr(unsafe { borrow_node(sub_quals) })?.node())?;
                        }
                        fd_set_ptr(
                            qjt,
                            FD_FROM_QUALS,
                            if conds.is_null() {
                                ptr::null_mut()
                            } else {
                                expressions::explicit_ands(unsafe { borrow_node(conds) })?.node()
                            },
                        );
                    }
                    if jrti != 0 {
                        let jrte = p_list_nth(read::query_rtable(a_ptr).cast(), (jrti - 1) as usize);
                        fd_set(jrte, FD_RTE_JTYPE, PG_JOIN_INNER);
                    }
                    arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                }
                let spec = InlineSpec { rti: c as u32, outer_oj: 0, elem_rti: 0, dim_rti: 0, cols };
                let new_q = inline_mut_rec(unsafe { borrow_node(a_ptr) }, &spec, -1, 0)?.node();
                let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
                expressions::copy_bytes(a_ptr, new_q, q_sz)?;
            }
            404 => {
                let rls = checks::rte_has_rls(unsafe { borrow_node(b_ptr) }, unsafe { borrow_node(arg(0)) })? != 0;
                if !rls {
                    let mut ur = join::CSiftAggElemRte::default();
                    // SAFETY: the lateral pass supplies a live range function and its input.
                    let valid = unsafe {
                        jsonb::unnest_rte_function_inner(
                            sift_pg_base::pg::planner::live(arg(1))?,
                            PgRef::from_raw(arg(2).cast()),
                            &mut ur,
                        )?
                    };
                    if valid {
                        let l2 = p_list_of(&[unsafe { borrow_node(read::query_target_list(a_ptr)) }, unsafe {
                            borrow_node(fd_ptr(a_ptr, FD_Q_HAVING))
                        }])?;
                        let cast = walk_expr(l2, false, &mut |n| {
                            if node_tags(n).1 == NK_FUNC {
                                let fid = read::func_id(n) as u32;
                                if matches!(fid, F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB) {
                                    let a0 = p_list_nth(read::func_args(n).cast(), 0);
                                    if node_tags(a0).1 == NK_VAR
                                        && read::var_levelsup(a0) == 0
                                        && read::var_no(a0) as i32 == c
                                    {
                                        return Ok(WalkCtrl::Stop);
                                    }
                                }
                            }
                            Ok(WalkCtrl::Recurse)
                        })?;
                        p_list_free(l2);
                        out[0] = u64::from(!cast);
                        out[1] = u64::from(
                            !cast
                                && matches!(
                                    ur.r#fn,
                                    crate::plan::consts::SAGG_E_EACH | crate::plan::consts::SAGG_E_EACH_TEXT
                                ),
                        );
                    }
                }
            }
            405 => {
                let outer = arg(0);
                let s = expressions::copy_node(unsafe { borrow_node(arg(1)) })?.node();
                let nrt = p_list_len(read::query_rtable(a_ptr).cast()) as i32;
                pg::ast_offset_vars(s, i64::from(nrt), 0)?;
                pg::ast_increment_levels(s, -1, 1)?;
                let map = p_list_nth(fd_ptr(fd_ptr(s, FD_Q_JOINTREE), FD_FROM_LIST), 0);
                let elem_rti = fd_get(fd_ptr(map, FD_JOIN_LARG), FD_RTR_RTI) as u32;
                let dim_rti = fd_get(fd_ptr(map, FD_JOIN_RARG), FD_RTR_RTI) as u32;
                let is_left = fd_get(outer, FD_JOIN_TYPE) == PG_JOIN_LEFT;
                let mut cols = Vec::new();
                for &te in p_list_slice(read::query_target_list(s).cast()) {
                    let e = unsafe { borrow_node(read::tle_expr(te)) };
                    cols.push(if is_left { gate_each_expr(elem_rti, dim_rti, e)? } else { e });
                }
                fd_set_ptr(outer, FD_JOIN_RARG, fd_ptr(map, FD_JOIN_LARG));
                fd_set_ptr(map, FD_JOIN_LARG, outer);
                arr_set(b_ptr, 8, 0, u64_p(map))?;
                pg::ast_combine_tables(a_ptr, s)?;
                let erte = p_list_nth(read::query_rtable(a_ptr).cast(), (elem_rti - 1) as usize);
                fd_set(erte, FD_RTE_LATERAL, 1);
                let spec = InlineSpec {
                    rti: c as u32,
                    outer_oj: if is_left { fd_get(outer, FD_JOIN_RTI) as u32 } else { 0 },
                    elem_rti: if is_left { elem_rti } else { 0 },
                    dim_rti: if is_left { dim_rti } else { 0 },
                    cols,
                };
                let new_q = inline_mut_rec(unsafe { borrow_node(a_ptr) }, &spec, -1, QTW_IGNORE_CTE_SUBQUERIES)?.node();
                let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
                expressions::copy_bytes(a_ptr, new_q, q_sz)?;
            }
            406 => {
                let f = fd_ptr(a_ptr, FD_RTF_EXPR);
                if node_tags(f).1 == NK_FUNC && read::func_id(f) as u32 == F_UNNEST_ANYARRAY {
                    out[0] = 1;
                    out[1] = u64_p(p_list_nth(read::func_args(f).cast(), 0));
                }
            }
            407 => {
                let j = arg(0);
                let member = arg(1);
                let arr = arg(2);
                let crossed = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                let nr = read::var_nulling(arr).cast::<PgNode>();
                fd_set_ptr(
                    arr,
                    FD_VAR_NULLING,
                    expressions::bitmap_remove(expressions::bitmap_copy(unsafe { borrow_node(nr) })?, unsafe {
                        borrow_node(crossed)
                    })?
                    .node(),
                );
                arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                fd_set_ptr(j, FD_JOIN_LARG, crate::pg::node_ptr(arr_get(member, 8, 0, false)));
                arr_set(member, 8, 0, u64_p(j))?;
                if !p_bms_empty(crossed) {
                    ast_helpers::add_nulling_relids_impl(a_ptr, c as u32, crossed)?;
                }
            }
            408 => {
                let around = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                let l2 = p_list_of(&[unsafe { borrow_node(arg(0)) }, unsafe { borrow_node(arg(1)) }])?;
                let mut bad = checks::dropped_raises(unsafe { borrow_node(a_ptr) }, unsafe { borrow_node(l2) })? != 0;
                p_list_free(l2);
                if !bad {
                    let quals = fd_get(b_ptr, FD_JOIN_QUALS);
                    fd_set(b_ptr, FD_JOIN_QUALS, 0);
                    let jrti = fd_get(b_ptr, FD_JOIN_RTI) as u32;
                    let found = (|| -> Result<bool, SiftError> {
                        for ch in walk_children(a_ptr, true, QTW_IGNORE_JOINALIASES)? {
                            if reads_walk_rec(
                                unsafe { borrow_node(ch) },
                                c as u32,
                                jrti,
                                unsafe { borrow_node(around) },
                                0,
                            )? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    })();
                    fd_set(b_ptr, FD_JOIN_QUALS, quals);
                    bad = found?;
                }
                p_bms_free(around);
                out[0] = u64::from(bad);
            }
            409 => {
                let rte = p_list_nth(read::query_rtable(a_ptr).cast(), (c as usize).saturating_sub(1));
                fd_set(rte, FD_RTE_JTYPE, PG_JOIN_INNER);
            }
            410 => {
                let mut qs = None;
                let drop_sl = c != 0;
                fn collect_q<'pg>(n: NodeOpt<'pg>, drop_sl: bool, qs: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
                    walk_expr(n.node(), true, &mut |x| {
                        let (_, k, _) = node_tags(x);
                        if k == NK_SUBLINK {
                            let sub = fd_ptr(x, FD_SL_SUBSELECT);
                            if !sub.is_null() && node_tags(sub).1 == NK_QUERY {
                                *qs = unsafe { borrow_node(p_lappend(qs.node(), sub)?) };
                            }
                            if drop_sl {
                                collect_q(unsafe { borrow_node(fd_ptr(x, FD_SL_TESTEXPR)) }, drop_sl, qs)?;
                                return Ok(WalkCtrl::Skip);
                            }
                            return Ok(WalkCtrl::Recurse);
                        }
                        if k == NK_QUERY {
                            *qs = unsafe { borrow_node(p_lappend(qs.node(), x)?) };
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                walk_query(a_ptr, QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES, true, &mut |x| {
                    collect_q(unsafe { borrow_node(x) }, drop_sl, &mut qs)?;
                    Ok(WalkCtrl::Skip)
                })?;
                out[0] = u64_p(qs.node());
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn lateral_inline_laterals_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_inline_laterals(&mut h, q)
}
pub fn lateral_raising_ok_rs(q: u64, rti: u32, raising_bms: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let rs: Vec<i32> = p_bms_members(raising_bms).into_iter().map(|x| x as i32).collect();
    let mut h = LatHost;
    run_lateral_raising_ok(&mut h, q, rti as i32, &rs)
}
pub fn lateral_inline_mappings_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_inline_mappings(&mut h, q)
}
pub fn lateral_place_dimension_unnests_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_place_dimension_unnests(&mut h, q)
}
pub fn lateral_drop_unused_rs(q: u64) -> Result<(), SiftError> {
    if q != 0 {
        let mut h = LatHost;
        run_drop_level(&mut h, q)?;
    }
    Ok(())
}
