#![cfg(feature = "host-pg")]
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::{node_kind, pg_contain_volatile, pg_equal};
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::leaf::{
    FD_BOOL_ARGS, FD_BOOL_OP, FD_BTEST_ARG, FD_BTEST_TYPE, FD_FE_ARGS, FD_GF_LVLSUP, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_NTEST_TYPE, FD_OPER_ARGS, FD_OPER_FUNCID, FD_PHV_EXPR, FD_PHV_LVLSUP, FD_PHV_NULLING, FD_Q_CMD_TYPE,
    FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_GDISTINCT, FD_Q_GSETS, FD_Q_HAS_AGGS, FD_Q_HAS_DIST_ON, FD_Q_HAS_GROUP_RTE,
    FD_Q_HAS_MOD_CTE, FD_Q_HAS_SRFS, FD_Q_HAS_WIN, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF,
    FD_Q_ROWMARKS, FD_Q_SETOPS, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RELABEL_ARG, FD_RTE_LATERAL, FD_SCALAR_ARR_ARGS,
    FD_SCALAR_ARR_FUNCID, FD_SCALAR_ARR_OPNO, FD_SCALAR_ARR_USEOR, FD_SGC_REF, FD_SL_TESTEXPR, FD_SL_TYPE, FD_TE_SGREF,
    FD_VAR_LVLSUP, FD_VAR_NULLING, FD_WC_END, FD_WC_PART, FD_WC_START, NK_BOOL, NK_BOOLTEST, NK_FUNC, NK_GF,
    NK_NULLTEST, NK_OP, NK_PHV, NK_QUERY, NK_RELABEL, NK_SAOP, NK_SUBLINK, NK_VAR, PG_BOOL_AND, PG_BOOL_OR,
    PG_BTEST_IS_FALSE, PG_BTEST_IS_TRUE, PG_CMD_SELECT, PG_GSET_EMPTY, PG_GSET_SETS, PG_GSET_SIMPLE,
    PG_NTEST_IS_NOT_NULL, PG_RTE_GROUP, PG_SL_ANY, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_member,
    p_lappend, p_list_len, p_list_slice, pg_is_18_plus,
};
use crate::plan::cte::tree::{WalkCtrl, borrowed_children, postagg_raises};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, cte, pg};
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgRef};
use sift_plan_ir::gsets_driver::{GsetHost, GsetHostExpr};
use sift_plan_ir::gsets_prune::{GsetBoolOp, GsetTargetIr};
use sift_plan_ir::pg_ast::{PG_NODE_LIST, PG_NODE_VAR};
fn window_clauses_volatile(q: PgRef<'_, PgNode>) -> Result<bool, SiftError> {
    for &wc in p_list_slice(fd_ptr(q.as_ptr(), FD_Q_WCLAUSE)) {
        if pg_contain_volatile(unsafe { borrow_node(fd_ptr(wc, FD_WC_START)) })?
            || pg_contain_volatile(unsafe { borrow_node(fd_ptr(wc, FD_WC_END)) })?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rtable_has_lateral(q: PgRef<'_, PgNode>) -> bool {
    p_list_slice(read::query_rtable(q.as_ptr()).cast()).iter().copied().any(|rte| fd_get(rte, FD_RTE_LATERAL) != 0)
}
pub fn window_isolates_key_rs(
    q: Option<PgRef<'_, PgNode>>,
    tref: u32,
    key_ungrouped: Option<PgRef<'_, PgNode>>,
) -> Result<bool, SiftError> {
    let Some(q) = q else {
        return Ok(false);
    };
    let q = q.as_ptr();
    let key_ungrouped = key_ungrouped.map_or(core::ptr::null_mut(), PgRef::as_ptr);
    let wcs = p_list_slice(fd_ptr(q, FD_Q_WCLAUSE));
    if wcs.is_empty() {
        return Ok(false);
    }
    let tlist = read::query_target_list(q).cast::<PgNode>();
    for &wc in wcs {
        let parts = p_list_slice(fd_ptr(wc, FD_WC_PART));
        if parts.is_empty() {
            return Ok(false);
        }
        let mut matched = false;
        for &sgc in parts {
            if fd_get(sgc, FD_SGC_REF) as u32 == tref {
                matched = true;
                break;
            }
            let ex = expressions::sort_expression(unsafe { borrow_node(sgc) }, unsafe { borrow_node(tlist) })?.node();
            let ug = checks::ungroup_expr(q, ex)?;
            if pg_equal(unsafe { borrow_node(ug) }, unsafe { borrow_node(key_ungrouped) })? {
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(false);
        }
    }
    Ok(true)
}
fn grouping_func_walk(node: Option<PgRef<'_, PgNode>>, depth: i32) -> Result<bool, SiftError> {
    let Some(node) = node else { return Ok(false) };
    pg::ast_check_stack()?;
    if expressions::const_list(Some(node))? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node.as_ptr());
    if k == NK_GF {
        return Ok(fd_get(node.as_ptr(), FD_GF_LVLSUP) as i32 == depth);
    }
    let kids = borrowed_children(node, k == NK_QUERY, 0)?;
    let nd = if k == NK_QUERY { depth + 1 } else { depth };
    for c in kids {
        if grouping_func_walk(Some(c), nd)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn strip_nulling_field(
    node: PgRef<'_, PgNode>,
    lvl_fd: u16,
    null_fd: u16,
    group_rti: i32,
    depth: i32,
) -> Result<(), SiftError> {
    if fd_get(node.as_ptr(), lvl_fd) as i32 == depth {
        let nr = fd_ptr(node.as_ptr(), null_fd);
        if p_bms_member(nr, group_rti) {
            let del =
                expressions::bitmap_delete(expressions::bitmap_copy(unsafe { borrow_node(nr) })?, group_rti as u64)?
                    .node();
            fd_set_ptr(node.as_ptr(), null_fd, del);
        }
    }
    Ok(())
}
fn strip_group_nulling_walk(node: Option<PgRef<'_, PgNode>>, group_rti: i32, depth: i32) -> Result<(), SiftError> {
    let Some(node) = node else { return Ok(()) };
    crate::plan::cte::tree::walk_with_depth(Some(node), depth, 0, &mut |n, d| {
        let Some(current) = (unsafe { PgRef::from_raw(n) }) else { return Ok(WalkCtrl::Skip) };
        let (_, k, _) = node_tags(n.cast());
        if k == NK_VAR {
            strip_nulling_field(current, FD_VAR_LVLSUP, FD_VAR_NULLING, group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_PHV {
            strip_nulling_field(current, FD_PHV_LVLSUP, FD_PHV_NULLING, group_rti, d)?;
            strip_group_nulling_walk(unsafe { PgRef::from_raw(fd_ptr(n, FD_PHV_EXPR)) }, group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl GsetHost for PlannerTree<'_> {
    fn expanded_sets(&self, sets: Self::List) -> Vec<Vec<u32>> {
        sets.iter()
            .map(|item| {
                let refs = item.map_or(PgIntList::NIL, |n| unsafe { PgIntList::from_raw(n.as_ptr().cast()) });
                refs.iter().map(|id| id as u32).collect()
            })
            .collect()
    }

    fn query_props(
        &mut self,
        q: Self::Node,
        want_quals_pass: bool,
        want_prune: bool,
    ) -> Result<(bool, bool, bool), SiftError> {
        let p = q.as_ptr();
        let (mut qs, mut ps, mut pe) = (false, false, false);
        let jt = fd_ptr(p, FD_Q_JOINTREE).cast::<PgNode>();
        if want_quals_pass
            && !rtable_has_lateral(q)
            && (jt.is_null()
                || (!pg_contain_volatile(unsafe { borrow_node(jt) })?
                    && checks::query_qual_raises(unsafe { borrow_node(p) }, unsafe { borrow_node(jt) })? == 0))
        {
            qs = true;
            let tl = read::query_target_list(p).cast::<PgNode>();
            if fd_ptr(p, FD_Q_LIMIT_CNT).is_null()
                && fd_ptr(p, FD_Q_LIMIT_OFF).is_null()
                && fd_get(p, FD_Q_ROWMARKS) == 0
                && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
                && fd_get(p, FD_Q_HAS_SRFS) == 0
                && fd_get(p, FD_Q_HAS_AGGS) == 0
                && fd_ptr(p, FD_Q_GCLAUSE).is_null()
                && fd_get(p, FD_Q_GSETS) == 0
                && fd_ptr(p, FD_Q_HAVING).is_null()
                && fd_get(p, FD_Q_DCLAUSE) == 0
                && fd_get(p, FD_Q_HAS_DIST_ON) == 0
                && !pg_contain_volatile(unsafe { borrow_node(tl) })?
                && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(q)?)
                && checks::sorts_raise(unsafe { borrow_node(p) })? == 0
            {
                let stripped = checks::strip_arithmetic(Some(q), unsafe { borrow_node(tl) })?.cast::<PgNode>();
                ps = checks::query_expr_raises(unsafe { borrow_node(p) }, unsafe { borrow_node(stripped) })? == 0;
            }
        }
        if want_prune
            && fd_get(p, FD_Q_CMD_TYPE) == PG_CMD_SELECT
            && fd_get(p, FD_Q_SETOPS) == 0
            && fd_ptr(p, FD_Q_LIMIT_CNT).is_null()
            && fd_ptr(p, FD_Q_LIMIT_OFF).is_null()
            && fd_get(p, FD_Q_ROWMARKS) == 0
            && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
            && fd_get(p, FD_Q_HAS_SRFS) == 0
            && fd_get(p, FD_Q_DCLAUSE) == 0
            && fd_get(p, FD_Q_HAS_DIST_ON) == 0
            && checks::having_safe(Some(q))? != 0
            && !pg_contain_volatile(unsafe { borrow_node(read::query_target_list(p)) })?
            && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(q)?)
            && checks::sorts_raise(unsafe { borrow_node(p) })? == 0
        {
            let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
            let chk = expressions::alloc_zero(q_sz)?;
            expressions::copy_bytes(chk, p.cast(), q_sz)?;
            fd_set(
                chk,
                FD_Q_TLIST,
                (checks::strip_arithmetic(Some(q), unsafe { borrow_node(read::query_target_list(p)) })?) as usize
                    as u64,
            );
            fd_set_ptr(
                chk,
                FD_Q_HAVING,
                expressions::copy_node(unsafe { borrow_node(fd_ptr(p, FD_Q_HAVING).cast::<PgNode>()) })?
                    .cast::<PgNode>(),
            );
            pe = !postagg_raises(unsafe { borrow_node(chk) }, false, false, true)?;
            pg::free(chk)?;
        }
        Ok((qs, ps, pe))
    }
    fn expr_step(&mut self, n: Self::Node) -> Result<GsetHostExpr<Self::Node, Self::List>, SiftError> {
        let p = n.as_ptr();
        match node_kind(unsafe { borrow_node(p) }) {
            PG_NODE_VAR => {
                let v = crate::plan::bridge::pg_ast::var_snapshot(n);
                return Ok(if v.levelsup == 0 && v.varattno > 0 {
                    GsetHostExpr::Var { rti: v.varno, attno: v.varattno }
                } else {
                    GsetHostExpr::Opaque
                });
            }
            PG_NODE_LIST => {
                return Ok(GsetHostExpr::BoolOp {
                    op: GsetBoolOp::And,
                    args_list: unsafe { PgListRef::from_raw(p.cast()) },
                });
            }
            _ => {}
        }
        let (_, k, _) = node_tags(p);
        let arg = |field| unsafe { PgRef::from_raw(fd_ptr(p, field)) };
        let args = |field| unsafe { PgListRef::from_raw(fd_ptr(p, field).cast()) };
        Ok(match k {
            NK_RELABEL => GsetHostExpr::Relabel(arg(FD_RELABEL_ARG)),
            NK_OP | NK_FUNC => {
                let is_op = k == NK_OP;
                let fid = if is_op {
                    let f = fd_get(p, FD_OPER_FUNCID);
                    if f != 0 { f } else { expressions::operator_function(read::op_no(p))? }
                } else {
                    read::func_id(p)
                };
                if fid != 0 && (cte::procedure_flags(fid)? & 1) != 0 {
                    GsetHostExpr::StrictCall(args(if is_op { FD_OPER_ARGS } else { FD_FE_ARGS }))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_NULLTEST if fd_get(p, FD_NTEST_ISROW) == 0 => GsetHostExpr::NullTest {
                is_not_null: fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL,
                arg: arg(FD_NTEST_ARG),
            },
            NK_BOOL => {
                let op = match fd_get(p, FD_BOOL_OP) {
                    PG_BOOL_AND => GsetBoolOp::And,
                    PG_BOOL_OR => GsetBoolOp::Or,
                    _ => GsetBoolOp::Not,
                };
                GsetHostExpr::BoolOp { op, args_list: args(FD_BOOL_ARGS) }
            }
            NK_BOOLTEST => {
                let bt = fd_get(p, FD_BTEST_TYPE);
                if bt == PG_BTEST_IS_TRUE || bt == PG_BTEST_IS_FALSE {
                    GsetHostExpr::BoolTestTrueFalse(arg(FD_BTEST_ARG))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SAOP => {
                let args = args(FD_SCALAR_ARR_ARGS);
                let mut fid = fd_get(p, FD_SCALAR_ARR_FUNCID);
                if fid == 0 {
                    fid = expressions::operator_function(fd_get(p, FD_SCALAR_ARR_OPNO))?;
                }
                if fd_get(p, FD_SCALAR_ARR_USEOR) != 0
                    && args.len() == 2
                    && fid != 0
                    && (cte::procedure_flags(fid)? & 1) != 0
                {
                    GsetHostExpr::SaopAnyStrict(args.get(0))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SUBLINK if fd_get(p, FD_SL_TYPE) == PG_SL_ANY && !fd_ptr(p, FD_SL_TESTEXPR).is_null() => {
                GsetHostExpr::SubLinkAny(arg(FD_SL_TESTEXPR))
            }
            _ => GsetHostExpr::Opaque,
        })
    }
    fn target_info(
        &mut self,
        q: Self::Node,
        te: Self::Node,
        want_plain: bool,
        want_group: bool,
    ) -> Result<GsetTargetIr, SiftError> {
        let p = q.as_ptr();
        let t = te.as_ptr();
        let resno = read::tle_resno(t) as i16;
        let resjunk = read::tle_resjunk(t) != 0;
        let mut out = GsetTargetIr { resno, resjunk, plain_var_rti: 0, plain_var_attno: 0, group_ref: 0 };
        if resjunk {
            return Ok(out);
        }
        let expr = read::tle_expr(t).cast::<PgNode>();
        if want_plain {
            let v = crate::pg::node_ptr(checks::plain_var(expr)?);
            if !v.is_null() {
                let att = read::var_attno(v) as i16;
                if att > 0 {
                    out.plain_var_rti = read::var_no(v) as u32;
                    out.plain_var_attno = att;
                }
            }
        }
        if want_group {
            let sgref = fd_get(t, FD_TE_SGREF) as u32;
            let ku = checks::ungroup_expr(p, expr)?;
            let tl = read::query_target_list(p).cast::<PgNode>();
            let mut mref = 0u32;
            for &sgc in p_list_slice(fd_ptr(p, FD_Q_GCLAUSE)) {
                let r = fd_get(sgc, FD_SGC_REF) as u32;
                if (sgref != 0 && r == sgref)
                    || pg_equal(unsafe { borrow_node(ku) }, unsafe {
                        borrow_node(checks::ungroup_expr(
                            p,
                            expressions::sort_expression(borrow_node(sgc), borrow_node(tl))?.node(),
                        )?)
                    })?
                {
                    mref = r;
                    break;
                }
            }
            if mref != 0
                && (fd_get(p, FD_Q_HAS_WIN) == 0
                    // SAFETY: `p` and `ku` are live PG nodes from `GsetHost`.
                    || window_isolates_key_rs(
                        Some(q),
                        mref,
                        unsafe { PgRef::from_raw(ku) },
                    )?)
            {
                out.group_ref = mref;
            }
        }
        Ok(out)
    }
    fn window_plain_var(&mut self, q: Self::Node, sgc: Self::Node) -> Result<(u32, i16), SiftError> {
        let ex = expressions::sort_expression(Some(sgc), unsafe { borrow_node(read::query_target_list(q.as_ptr())) })?
            .cast::<PgNode>();
        let v = crate::pg::node_ptr(checks::plain_var(ex)?);
        if !v.is_null() {
            let att = read::var_attno(v) as i16;
            if att > 0 {
                return Ok((read::var_no(v) as u32, att));
            }
        }
        Ok((0, 0))
    }
    fn asks_grouping(&mut self, q: Self::Node) -> Result<bool, SiftError> {
        let kids = borrowed_children(q, true, 0)?;
        for c in kids {
            if grouping_func_walk(Some(c), 0)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn expand_sets(&mut self, q: Self::Node, max_sets: i32) -> Result<Self::List, SiftError> {
        let sets = expressions::group_sets(Some(q), max_sets as i64 as u64)?;
        Ok(unsafe { PgListRef::from_raw(sets.cast()) })
    }
    fn clear_plain_gsets(&mut self, q: Self::Node) -> Result<(), SiftError> {
        client::fd_set(q.as_ptr(), FD_Q_GSETS, 0);
        client::fd_set(q.as_ptr(), FD_Q_GDISTINCT, 0);
        if pg_is_18_plus() && client::fd_get(q.as_ptr(), FD_Q_HAS_GROUP_RTE) != 0 {
            for (idx, &rte) in p_list_slice(read::query_rtable(q.as_ptr()).cast()).iter().enumerate() {
                if read::rte_kind(rte) == PG_RTE_GROUP {
                    let group_rti = (idx + 1) as i32;
                    for c in borrowed_children(q, true, 0)? {
                        strip_group_nulling_walk(Some(c), group_rti, 0)?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    fn apply_kept_sets(&mut self, q: Self::Node, sets_list: Self::List, kept_indices: &[u32]) -> Result<(), SiftError> {
        let mut out = core::ptr::null_mut();
        for &idx in kept_indices {
            let s = sets_list.get(idx as usize).map_or(core::ptr::null_mut(), PgRef::as_ptr);
            let kind = if s.is_null() { PG_GSET_EMPTY } else { PG_GSET_SIMPLE };
            let cp_node = expressions::copy_list(unsafe { borrow_node(s) })?;

            let gs = expressions::grouping_set(kind, cp_node)?.node();
            out = p_lappend(out, gs)?;
        }
        let final_gs = if p_list_len(out) == 1 {
            out
        } else {
            p_lappend(
                core::ptr::null_mut(),
                expressions::grouping_set(PG_GSET_SETS, unsafe { borrow_node(out) })?.node(),
            )?
        };
        client::fd_set_ptr(q.as_ptr(), FD_Q_GSETS, final_gs);
        client::fd_set(q.as_ptr(), FD_Q_GDISTINCT, 0);
        Ok(())
    }
}
