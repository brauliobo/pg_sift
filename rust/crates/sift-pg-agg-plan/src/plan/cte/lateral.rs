#![cfg(feature = "host-pg")]
use crate::plan::abi::join;
use crate::plan::bridge::ast_helpers;
use crate::plan::bridge::pg_ast::pg_equal;
use crate::plan::consts::{F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_UNNEST_ANYARRAY};
use crate::plan::cte::leaf::{
    FD_AGG_FILTER, FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CVIO_ARG, FD_FE_ARGS, FD_FROM_LIST,
    FD_FROM_QUALS, FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE,
    FD_NTEST_ARG, FD_NTEST_LOC, FD_NTEST_TYPE, FD_OPER_ARGS, FD_Q_GCLAUSE, FD_Q_HAVING,
    FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_TLIST, FD_RELABEL_ARG, FD_RTE_EREF, FD_RTE_JTYPE,
    FD_RTE_LATERAL, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_RTR_RTI, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_TE_EXPR, FD_TE_RESNO, FD_VAR_LVLSUP, FD_VAR_NULLING, NK_AGGREF, NK_CONST, NK_CVIO, NK_FUNC,
    NK_OP, NK_QUERY, NK_RELABEL, NK_SUBLINK, NK_VAR, PG_JOIN_INNER, PG_JOIN_LEFT,
    PG_NTEST_IS_NOT_NULL, PL_DEFAULT_COLLATION_OID, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, arr_get, arr_set, fd_addr, fd_get, fd_ptr,
    fd_set, fd_set_ptr, node_tags, p_bms_add, p_bms_empty, p_bms_free, p_bms_member, p_bms_members,
    p_lappend, p_list_free, p_list_len, p_list_make2, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{
    WalkCtrl, make_bool_const, make_null_const_like, make_tle, make_var, mutate_expr, mutate_query,
    walk_children, walk_expr, walk_query,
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
use sift_plan_ir::pg_ast::PgPtr;
use sift_vec::cte_plan::lateral_engine::{
    run_drop_level, run_inline_laterals, run_inline_mappings, run_lateral_raising_ok,
    run_place_dimension_unnests,
};
use sift_vec::cte_plan::pg::PgAstHost;

struct InlineSpec {
    rti: u32,
    outer_oj: u32,
    elem_rti: u32,
    dim_rti: u32,
    cols: Vec<*mut PgNode>,
}

fn split_null_mut_rec(
    node: *mut PgNode,
    elem_rti: u32,
    dim_rti: u32,
    elem_null: *mut PgNode,
    dim_null: *mut PgNode,
    depth: i32,
) -> Result<*mut PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let (_, k, _) = node_tags(node);
    if k == NK_QUERY {
        return mutate_query(node, 0, &mut |c| {
            Ok(Some(split_null_mut_rec(
                c,
                elem_rti,
                dim_rti,
                elem_null,
                dim_null,
                depth + 1,
            )?))
        });
    }
    mutate_expr(node, &mut |n| {
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR {
            let v = expressions::copy_node(PgPtr::new(n))?.raw;
            if read::var_levelsup(v) as i32 == depth {
                let vno = read::var_no(v) as u32;
                let nr = read::var_nulling(v).cast::<PgNode>();
                if vno == dim_rti {
                    fd_set_ptr(
                        v,
                        FD_VAR_NULLING,
                        expressions::bitmap_union(PgPtr::new(nr), PgPtr::new(dim_null))?.raw,
                    );
                } else if vno == elem_rti {
                    fd_set_ptr(
                        v,
                        FD_VAR_NULLING,
                        expressions::bitmap_union(PgPtr::new(nr), PgPtr::new(elem_null))?.raw,
                    );
                }
            }
            return Ok(Some(v));
        }
        if nk == NK_QUERY {
            return Ok(Some(split_null_mut_rec(
                n, elem_rti, dim_rti, elem_null, dim_null, depth,
            )?));
        }
        Ok(None)
    })
}

fn inline_mut_rec(
    node: *mut PgNode,
    spec: &InlineSpec,
    depth: i32,
    qtw_flags: u64,
) -> Result<*mut PgNode, SiftError> {
    if node.is_null() {
        return Ok(ptr::null_mut());
    }
    let (_, k, _) = node_tags(node);
    if k == NK_QUERY {
        return mutate_query(node, qtw_flags, &mut |c| {
            Ok(Some(inline_mut_rec(c, spec, depth + 1, 0)?))
        });
    }
    mutate_expr(node, &mut |n| {
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR
            && read::var_levelsup(n) as i32 == depth
            && read::var_no(n) as u32 == spec.rti
        {
            let att = read::var_attno(n) as i32;
            if att >= 1
                && let Some(&col_expr) = spec.cols.get((att - 1) as usize)
                && !col_expr.is_null()
            {
                let col = expressions::copy_node(PgPtr::new(col_expr))?.raw;
                let vnull = read::var_nulling(n).cast::<PgNode>();
                let r = if spec.dim_rti != 0 && spec.outer_oj != 0 {
                    let e_null = expressions::bitmap_delete(
                        expressions::bitmap_copy(PgPtr::new(vnull))?,
                        u64::from(spec.rti),
                    )?
                    .raw;
                    let d_null = expressions::bitmap_delete(
                        expressions::bitmap_delete(
                            expressions::bitmap_copy(PgPtr::new(vnull))?,
                            u64::from(spec.rti),
                        )?,
                        u64::from(spec.outer_oj),
                    )?
                    .raw;
                    split_null_mut_rec(col, spec.elem_rti, spec.dim_rti, e_null, d_null, 0)?
                } else {
                    let sing = expressions::bitmap_singleton(u64::from(spec.rti))?.raw;
                    expressions::add_nulling(PgPtr::new(col), PgPtr::new(sing), PgPtr::new(vnull))?
                        .raw
                };
                pg::ast_increment_levels(r, i64::from(depth), 0)?;
                return Ok(Some(r));
            }
        }
        if nk == NK_QUERY {
            return Ok(Some(inline_mut_rec(n, spec, depth, 0)?));
        }
        Ok(None)
    })
}

fn cols_walk_rec(
    node: *mut PgNode,
    rti: u32,
    jrti: u32,
    raising: *mut PgNode,
    depth: i32,
    whole: &mut bool,
    read: &mut *mut PgNode,
) -> Result<(), SiftError> {
    if node.is_null() {
        return Ok(());
    }
    pg::ast_check_stack()?;
    if expressions::const_list(PgPtr::new(node))? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(node);
    if k == NK_VAR && read::var_levelsup(node) as i32 == depth {
        let vno = read::var_no(node) as u32;
        if jrti != 0 && vno == jrti {
            *whole = true;
        }
        if vno == rti {
            let att = read::var_attno(node) as i32;
            if att <= 0 {
                *whole = true;
            } else if p_bms_member(raising, att) {
                *read = p_bms_add(*read, att)?;
            }
            return Ok(());
        }
    }
    if k == NK_QUERY {
        for c in walk_children(node, true, 0)? {
            cols_walk_rec(c, rti, jrti, raising, depth + 1, whole, read)?;
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        cols_walk_rec(c, rti, jrti, raising, depth, whole, read)?;
    }
    Ok(())
}

fn always_read_rec(n: *mut PgNode, rti: u32, always: &mut *mut PgNode) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let (_, k, _) = node_tags(n);
    if k == NK_VAR {
        if read::var_levelsup(n) == 0 && read::var_no(n) as u32 == rti {
            let att = read::var_attno(n) as i32;
            if att > 0 {
                *always = p_bms_add(*always, att)?;
            }
        }
    } else if k == NK_FUNC || k == NK_OP {
        let args = fd_ptr(
            n,
            if k == NK_FUNC {
                FD_FE_ARGS
            } else {
                FD_OPER_ARGS
            },
        );
        for &a in p_list_slice(args) {
            always_read_rec(a, rti, always)?;
        }
    } else if k == NK_RELABEL {
        always_read_rec(fd_ptr(n, FD_RELABEL_ARG), rti, always)?;
    } else if k == NK_CVIO {
        always_read_rec(fd_ptr(n, FD_CVIO_ARG), rti, always)?;
    }
    Ok(())
}

fn agg_args_walk(node: *mut PgNode, rti: u32, always: &mut *mut PgNode) -> Result<(), SiftError> {
    walk_expr(node, true, &mut |n| {
        let (_, k, _) = node_tags(n);
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
            if fd_ptr(n, FD_AGG_FILTER).is_null() {
                for &te in p_list_slice(read::agg_args(n).cast()) {
                    always_read_rec(read::tle_expr(te), rti, always)?;
                }
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}

fn lifted_expr(e: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let cp = expressions::copy_node(PgPtr::new(e))?.raw;
    pg::ast_increment_levels(cp, -1, 1)?;
    Ok(cp)
}

fn output_of(
    s: *mut PgNode,
    rte: *mut PgNode,
    e: *mut PgNode,
    name: &str,
) -> Result<i16, SiftError> {
    let mut at = 0usize;
    let tlist = read::query_target_list(s).cast::<PgNode>();
    for &o in p_list_slice(tlist) {
        let rj = read::tle_resjunk(o) != 0;
        if !rj && pg_equal(PgPtr::new(read::tle_expr(o)), PgPtr::new(e))? {
            return Ok(read::tle_resno(o) as i16);
        }
        if !rj {
            at += 1;
        }
    }
    let te = make_tle(
        expressions::copy_node(PgPtr::new(e))?.raw,
        (at + 1) as i16,
        Some(name),
        false,
    )?;
    let new_tl = expressions::insert(PgPtr::new(tlist), at as u64, PgPtr::new(te))?.raw;
    fd_set_ptr(s, FD_Q_TLIST, new_tl);
    let eref = fd_ptr(rte, FD_RTE_EREF);
    let sn = with_cstr(name, |sp| {
        expressions::make_string(PgPtr::new(sp)).map(|p: PgPtr| p.raw)
    })?;
    fd_set_ptr(
        eref,
        FD_ALIAS_COLNAMES,
        p_lappend(fd_ptr(eref, FD_ALIAS_COLNAMES), sn)?,
    );
    for (idx, &o) in p_list_slice(new_tl).iter().enumerate() {
        fd_set(o, FD_TE_RESNO, (idx + 1) as u64);
    }
    Ok(read::tle_resno(te) as i16)
}

fn hoist_mut(
    node: *mut PgNode,
    rti: u32,
    s: *mut PgNode,
    rte: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    mutate_expr(node, &mut |n| {
        if node_tags(n).1 == NK_VAR {
            let lvl = read::var_levelsup(n);
            if lvl == 0 {
                let att = output_of(s, rte, n, "sift_col")?;
                let v = make_var(
                    rti,
                    att,
                    read::var_type(n) as u32,
                    expressions::expression_info(PgPtr::new(n))?[1] as i32,
                    read::var_collid(n) as u32,
                    0,
                )?;
                return Ok(Some(crate::pg::node_ptr(v)));
            }
            let cp = expressions::copy_node(PgPtr::new(n))?.raw;
            fd_set(cp, FD_VAR_LVLSUP, lvl - 1);
            return Ok(Some(cp));
        }
        Ok(None)
    })
}

fn gate_each_expr(elem_rti: u32, dim_rti: u32, e: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let null_without = if node_tags(e).1 == NK_VAR {
        let vno = read::var_no(e) as u32;
        read::var_levelsup(e) == 0 && (vno == elem_rti || vno == dim_rti)
    } else if checks::nonstrict(PgPtr::new(e))? != 0 {
        false
    } else {
        let rels = expressions::varnos(PgPtr::new(e))?.raw;
        p_bms_member(rels, elem_rti as i32) || p_bms_member(rels, dim_rti as i32)
    };
    if null_without {
        return Ok(e);
    }
    let nt = expressions::new_null_test()?.raw;
    fd_set_ptr(
        nt,
        FD_NTEST_ARG,
        crate::pg::node_ptr(make_var(
            elem_rti,
            1,
            TEXTOID,
            -1,
            PL_DEFAULT_COLLATION_OID,
            0,
        )?),
    );
    fd_set(nt, FD_NTEST_TYPE, PG_NTEST_IS_NOT_NULL);
    fd_set(nt, FD_NTEST_LOC, (-1i32) as i64 as u64);
    checks::case_when(u64_p(nt), e)
}

fn reads_walk_rec(
    node: *mut PgNode,
    rti: u32,
    jrti: u32,
    around: *mut PgNode,
    level: i32,
) -> Result<bool, SiftError> {
    crate::plan::cte::tree::walk_with_depth(node, level, QTW_IGNORE_JOINALIASES, &mut |n, d| {
        if node_tags(n).1 == NK_VAR {
            let vno = read::var_no(n) as u32;
            let hit = read::var_levelsup(n) as i32 == d
                && (vno == rti || (jrti != 0 && vno == jrti) || p_bms_member(around, vno as i32));
            return Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        Ok(WalkCtrl::Recurse)
    })
}

struct LatHost;
impl PgAstHost for LatHost {
    type Error = SiftError;
    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost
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
                k if k >= 2 => {
                    out[0] = u64_p(expressions::list_slot(PgPtr::new(a_ptr), (k - 2) as u64)?)
                }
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
                let mut read_cols = ptr::null_mut::<PgNode>();
                if op == 411 {
                    for ch in walk_children(a_ptr, true, QTW_IGNORE_JOINALIASES)? {
                        cols_walk_rec(
                            ch,
                            c as u32,
                            b as u32,
                            ptr::null_mut(),
                            0,
                            &mut whole,
                            &mut read_cols,
                        )?;
                    }
                    out[0] = u64::from(whole);
                } else {
                    let mut raising = ptr::null_mut::<PgNode>();
                    for &x in in_i32 {
                        raising = p_bms_add(raising, x)?;
                    }
                    let tl = read::query_target_list(a_ptr).cast::<PgNode>();
                    let hv = fd_ptr(a_ptr, FD_Q_HAVING);
                    cols_walk_rec(
                        tl,
                        c as u32,
                        b as u32,
                        raising,
                        0,
                        &mut whole,
                        &mut read_cols,
                    )?;
                    cols_walk_rec(
                        hv,
                        c as u32,
                        b as u32,
                        raising,
                        0,
                        &mut whole,
                        &mut read_cols,
                    )?;
                    let mut always = ptr::null_mut::<PgNode>();
                    for &sgc in p_list_slice(fd_ptr(a_ptr, FD_Q_GCLAUSE)) {
                        let e = expressions::sort_expression(PgPtr::new(sgc), PgPtr::new(tl))?.raw;
                        let ug = checks::ungroup_expr(a_ptr, e)?;
                        always_read_rec(ug, c as u32, &mut always)?;
                    }
                    agg_args_walk(tl, c as u32, &mut always)?;
                    agg_args_walk(hv, c as u32, &mut always)?;
                    out[0] = expressions::bitmap_subset(PgPtr::new(read_cols), PgPtr::new(always))?;
                    p_bms_free(raising);
                    p_bms_free(read_cols);
                    p_bms_free(always);
                }
            }
            403 => {
                let j = arg(0);
                let rte = arg(1);
                let mode = in_u64.get(2).copied().unwrap_or(0);
                let sub = fd_ptr(rte, FD_RTE_SUBQUERY);
                let jrti = fd_get(j, FD_JOIN_RTI) as u32;
                let mut cols: Vec<*mut PgNode> = Vec::new();
                if mode == 0 {
                    let found_att = output_of(sub, rte, make_bool_const(true)?, "sift_found")?;
                    let found = make_var(c as u32, found_att, BOOLOID, -1, 0, 0)?;
                    let n_tl = p_list_len(read::query_target_list(sub).cast());
                    cols.resize(n_tl, ptr::null_mut());
                    for &idx in in_i32 {
                        let te =
                            p_list_nth(read::query_target_list(sub).cast(), (idx - 1) as usize);
                        let orig = read::tle_expr(te);
                        let hoisted = hoist_mut(orig, c as u32, sub, rte)?;
                        cols[(idx - 1) as usize] = checks::case_when(found, hoisted)?;
                        fd_set_ptr(te, FD_TE_EXPR, make_null_const_like(orig)?);
                    }
                } else {
                    let sub_quals = fd_ptr(fd_ptr(sub, FD_Q_JOINTREE), FD_FROM_QUALS);
                    let jtype = fd_get(j, FD_JOIN_TYPE);
                    for &te in p_list_slice(read::query_target_list(sub).cast()) {
                        let e = lifted_expr(read::tle_expr(te))?;
                        let col = if !sub_quals.is_null() && jtype == PG_JOIN_LEFT {
                            checks::case_when(u64_p(lifted_expr(sub_quals)?), e)?
                        } else {
                            e
                        };
                        cols.push(col);
                    }
                    if jtype == PG_JOIN_INNER {
                        let qjt = fd_ptr(a_ptr, FD_Q_JOINTREE);
                        let mut conds =
                            expressions::implicit_ands(PgPtr::new(fd_ptr(qjt, FD_FROM_QUALS)))?.raw;
                        let jq = fd_ptr(j, FD_JOIN_QUALS);
                        if !jq.is_null() {
                            conds = p_lappend(conds, jq)?;
                        }
                        if !sub_quals.is_null() {
                            conds = p_lappend(conds, lifted_expr(sub_quals)?)?;
                        }
                        fd_set_ptr(
                            qjt,
                            FD_FROM_QUALS,
                            if conds.is_null() {
                                ptr::null_mut()
                            } else {
                                expressions::explicit_ands(PgPtr::new(conds))?.raw
                            },
                        );
                    }
                    if jrti != 0 {
                        let jrte =
                            p_list_nth(read::query_rtable(a_ptr).cast(), (jrti - 1) as usize);
                        fd_set(jrte, FD_RTE_JTYPE, PG_JOIN_INNER);
                    }
                    arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                }
                let spec = InlineSpec {
                    rti: c as u32,
                    outer_oj: 0,
                    elem_rti: 0,
                    dim_rti: 0,
                    cols,
                };
                let new_q = inline_mut_rec(a_ptr, &spec, -1, 0)?;
                let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
                expressions::copy_bytes(a_ptr, new_q, q_sz)?;
            }
            404 => {
                let rls = checks::rte_has_rls(PgPtr::new(b_ptr), PgPtr::new(arg(0)))? != 0;
                if !rls {
                    let mut ur = join::CSiftAggElemRte::default();
                    let valid =
                        jsonb::unnest_rte_function_inner(arg(1).cast(), arg(2).cast(), &mut ur)?;
                    if valid {
                        let l2 = p_list_make2(
                            read::query_target_list(a_ptr).cast(),
                            fd_ptr(a_ptr, FD_Q_HAVING),
                        )?;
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
                                    crate::plan::consts::SAGG_E_EACH
                                        | crate::plan::consts::SAGG_E_EACH_TEXT
                                ),
                        );
                    }
                }
            }
            405 => {
                let outer = arg(0);
                let s = expressions::copy_node(PgPtr::new(arg(1)))?.raw;
                let nrt = p_list_len(read::query_rtable(a_ptr).cast()) as i32;
                pg::ast_offset_vars(s, i64::from(nrt), 0)?;
                pg::ast_increment_levels(s, -1, 1)?;
                let map = p_list_nth(fd_ptr(fd_ptr(s, FD_Q_JOINTREE), FD_FROM_LIST), 0);
                let elem_rti = fd_get(fd_ptr(map, FD_JOIN_LARG), FD_RTR_RTI) as u32;
                let dim_rti = fd_get(fd_ptr(map, FD_JOIN_RARG), FD_RTR_RTI) as u32;
                let is_left = fd_get(outer, FD_JOIN_TYPE) == PG_JOIN_LEFT;
                let mut cols = Vec::new();
                for &te in p_list_slice(read::query_target_list(s).cast()) {
                    let e = read::tle_expr(te);
                    cols.push(if is_left {
                        gate_each_expr(elem_rti, dim_rti, e)?
                    } else {
                        e
                    });
                }
                fd_set_ptr(outer, FD_JOIN_RARG, fd_ptr(map, FD_JOIN_LARG));
                fd_set_ptr(map, FD_JOIN_LARG, outer);
                arr_set(b_ptr, 8, 0, u64_p(map))?;
                pg::ast_combine_tables(a_ptr, s)?;
                let erte = p_list_nth(read::query_rtable(a_ptr).cast(), (elem_rti - 1) as usize);
                fd_set(erte, FD_RTE_LATERAL, 1);
                let spec = InlineSpec {
                    rti: c as u32,
                    outer_oj: if is_left {
                        fd_get(outer, FD_JOIN_RTI) as u32
                    } else {
                        0
                    },
                    elem_rti: if is_left { elem_rti } else { 0 },
                    dim_rti: if is_left { dim_rti } else { 0 },
                    cols,
                };
                let new_q = inline_mut_rec(a_ptr, &spec, -1, QTW_IGNORE_CTE_SUBQUERIES)?;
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
                let mut crossed = ptr::null_mut::<PgNode>();
                for &x in in_i32 {
                    crossed = p_bms_add(crossed, x)?;
                }
                let nr = read::var_nulling(arr).cast::<PgNode>();
                fd_set_ptr(
                    arr,
                    FD_VAR_NULLING,
                    expressions::bitmap_remove(
                        expressions::bitmap_copy(PgPtr::new(nr))?,
                        PgPtr::new(crossed),
                    )?
                    .raw,
                );
                arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                fd_set_ptr(
                    j,
                    FD_JOIN_LARG,
                    crate::pg::node_ptr(arr_get(member, 8, 0, false)),
                );
                arr_set(member, 8, 0, u64_p(j))?;
                if !p_bms_empty(crossed) {
                    ast_helpers::add_nulling_relids_impl(a_ptr, c as u32, crossed)?;
                }
            }
            408 => {
                let mut around = ptr::null_mut::<PgNode>();
                for &x in in_i32 {
                    around = p_bms_add(around, x)?;
                }
                let l2 = p_list_make2(arg(0), arg(1))?;
                let mut bad = checks::dropped_raises(a_ptr, l2)? != 0;
                p_list_free(l2);
                if !bad {
                    let quals = fd_get(b_ptr, FD_JOIN_QUALS);
                    fd_set(b_ptr, FD_JOIN_QUALS, 0);
                    let jrti = fd_get(b_ptr, FD_JOIN_RTI) as u32;
                    let found = (|| -> Result<bool, SiftError> {
                        for ch in walk_children(a_ptr, true, QTW_IGNORE_JOINALIASES)? {
                            if reads_walk_rec(ch, c as u32, jrti, around, 0)? {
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
                let rte = p_list_nth(
                    read::query_rtable(a_ptr).cast(),
                    (c as usize).saturating_sub(1),
                );
                fd_set(rte, FD_RTE_JTYPE, PG_JOIN_INNER);
            }
            410 => {
                let mut qs = ptr::null_mut::<PgNode>();
                let drop_sl = c != 0;
                fn collect_q(
                    n: *mut PgNode,
                    drop_sl: bool,
                    qs: &mut *mut PgNode,
                ) -> Result<(), SiftError> {
                    walk_expr(n, true, &mut |x| {
                        let (_, k, _) = node_tags(x);
                        if k == NK_SUBLINK {
                            let sub = fd_ptr(x, FD_SL_SUBSELECT);
                            if !sub.is_null() && node_tags(sub).1 == NK_QUERY {
                                *qs = p_lappend(*qs, sub)?;
                            }
                            if drop_sl {
                                collect_q(fd_ptr(x, FD_SL_TESTEXPR), drop_sl, qs)?;
                                return Ok(WalkCtrl::Skip);
                            }
                            return Ok(WalkCtrl::Recurse);
                        }
                        if k == NK_QUERY {
                            *qs = p_lappend(*qs, x)?;
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                walk_query(
                    a_ptr,
                    QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES,
                    true,
                    &mut |x| {
                        collect_q(x, drop_sl, &mut qs)?;
                        Ok(WalkCtrl::Skip)
                    },
                )?;
                out[0] = u64_p(qs);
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
pub fn lateral_raising_ok_rs(
    q: u64,
    rti: u32,
    raising_bms: *mut PgNode,
) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let rs: Vec<i32> = p_bms_members(raising_bms)
        .into_iter()
        .map(|x| x as i32)
        .collect();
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
