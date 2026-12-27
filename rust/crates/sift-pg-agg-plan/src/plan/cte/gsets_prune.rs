#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::bridge::pg_ast::{
    PgCteHost, node_kind, pg_contain_volatile, pg_equal, var_fields,
};
use crate::plan::cte::leaf::{
    FD_BOOL_ARGS, FD_BOOL_OP, FD_BTEST_ARG, FD_BTEST_TYPE, FD_FE_ARGS, FD_GF_LVLSUP, FD_NTEST_ARG,
    FD_NTEST_ISROW, FD_NTEST_TYPE, FD_OPER_ARGS, FD_OPER_FUNCID, FD_PHV_EXPR, FD_PHV_LVLSUP,
    FD_PHV_NULLING, FD_Q_CMD_TYPE, FD_Q_DCLAUSE, FD_Q_GCLAUSE, FD_Q_GDISTINCT, FD_Q_GSETS,
    FD_Q_HAS_AGGS, FD_Q_HAS_DIST_ON, FD_Q_HAS_GROUP_RTE, FD_Q_HAS_MOD_CTE, FD_Q_HAS_SRFS,
    FD_Q_HAS_WIN, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_LIMIT_OFF, FD_Q_ROWMARKS,
    FD_Q_SETOPS, FD_Q_TLIST, FD_Q_WCLAUSE, FD_RELABEL_ARG, FD_RTE_LATERAL, FD_SCALAR_ARR_ARGS,
    FD_SCALAR_ARR_FUNCID, FD_SCALAR_ARR_OPNO, FD_SCALAR_ARR_USEOR, FD_SGC_REF, FD_SL_TESTEXPR,
    FD_SL_TYPE, FD_TE_SGREF, FD_VAR_LVLSUP, FD_VAR_NULLING, FD_WC_END, FD_WC_PART, FD_WC_START,
    NK_BOOL, NK_BOOLTEST, NK_FUNC, NK_GF, NK_NULLTEST, NK_OP, NK_PHV, NK_QUERY, NK_RELABEL,
    NK_SAOP, NK_SUBLINK, NK_VAR, PG_BOOL_AND, PG_BOOL_OR, PG_BTEST_IS_FALSE, PG_BTEST_IS_TRUE,
    PG_CMD_SELECT, PG_GSET_EMPTY, PG_GSET_SETS, PG_GSET_SIMPLE, PG_NTEST_IS_NOT_NULL, PG_RTE_GROUP,
    PG_SL_ANY, fd_get, fd_set, node_tags, p_bms_member, p_lappend, p_list_len, p_list_nth,
    p_list_vec, pg_is_18_plus,
};
use crate::plan::cte::tree::{WalkCtrl, postagg_raises, walk_children, walk_expr};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use sift_host::SiftError;
use sift_plan_ir::gsets_driver::{GsetHost, GsetHostExpr};
use sift_plan_ir::gsets_prune::{GsetBoolOp, GsetTargetIr};
use sift_plan_ir::pg_ast::{PG_NODE_LIST, PG_NODE_VAR, PgPtr};
fn window_clauses_volatile(q: u64) -> Result<bool, SiftError> {
    for wc in p_list_vec(fd_get(q, FD_Q_WCLAUSE)) {
        if pg_contain_volatile(pg_ptr(fd_get(wc, FD_WC_START)))?
            || pg_contain_volatile(pg_ptr(fd_get(wc, FD_WC_END)))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rtable_has_lateral(q: u64) -> bool {
    p_list_vec(read::query_rtable(q))
        .into_iter()
        .any(|rte| fd_get(rte, FD_RTE_LATERAL) != 0)
}
pub fn window_isolates_key_rs(q: u64, tref: u32, key_ungrouped: u64) -> Result<bool, SiftError> {
    let wcs = p_list_vec(fd_get(q, FD_Q_WCLAUSE));
    if wcs.is_empty() {
        return Ok(false);
    }
    let tlist = read::query_target_list(q);
    for wc in wcs {
        let parts = p_list_vec(fd_get(wc, FD_WC_PART));
        if parts.is_empty() {
            return Ok(false);
        }
        let mut matched = false;
        for sgc in parts {
            if fd_get(sgc, FD_SGC_REF) as u32 == tref {
                matched = true;
                break;
            }
            let ex = ptr_u(expressions::sort_expression(pg_ptr(sgc), pg_ptr(tlist))?);
            let ug = checks::ungroup_expr(q, ex)?;
            if pg_equal(pg_ptr(ug), pg_ptr(key_ungrouped))? {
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
fn grouping_func_walk(node: u64, depth: i32) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    pg::ast_check_stack()?;
    if expressions::const_list(pg_ptr(node))? != 0 {
        return Ok(false);
    }
    let (_, k, _) = node_tags(node);
    if k == NK_GF {
        return Ok(fd_get(node, FD_GF_LVLSUP) as i32 == depth);
    }
    let kids = walk_children(node, k == NK_QUERY, 0)?;
    let nd = if k == NK_QUERY { depth + 1 } else { depth };
    for c in kids {
        if grouping_func_walk(c, nd)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn strip_nulling_field(
    node: u64,
    lvl_fd: u16,
    null_fd: u16,
    group_rti: i32,
    depth: i32,
) -> Result<(), SiftError> {
    if fd_get(node, lvl_fd) as i32 == depth {
        let nr = fd_get(node, null_fd);
        if p_bms_member(nr, group_rti) {
            let del = ptr_u(expressions::bitmap_delete(
                expressions::bitmap_copy(pg_ptr(nr))?,
                group_rti as u64,
            )?);
            fd_set(node, null_fd, del)?;
        }
    }
    Ok(())
}
fn strip_group_nulling_walk(node: u64, group_rti: i32, depth: i32) -> Result<(), SiftError> {
    crate::plan::cte::tree::walk_with_depth(node, depth, 0, &mut |n, d| {
        let (_, k, _) = node_tags(n);
        if k == NK_VAR {
            strip_nulling_field(n, FD_VAR_LVLSUP, FD_VAR_NULLING, group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_PHV {
            strip_nulling_field(n, FD_PHV_LVLSUP, FD_PHV_NULLING, group_rti, d)?;
            strip_group_nulling_walk(fd_get(n, FD_PHV_EXPR), group_rti, d)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}
impl GsetHost for PgCteHost {
    fn query_props(
        &mut self,
        q: PgPtr,
        want_quals_pass: bool,
        want_prune: bool,
    ) -> Result<(bool, bool, bool), SiftError> {
        let p = ptr_u(q);
        let (mut qs, mut ps, mut pe) = (false, false, false);
        let jt = fd_get(p, FD_Q_JOINTREE);
        if want_quals_pass
            && !rtable_has_lateral(p)
            && (jt == 0
                || (!pg_contain_volatile(pg_ptr(jt))?
                    && checks::query_qual_raises(pg_ptr(p), pg_ptr(jt))? == 0))
        {
            qs = true;
            let tl = read::query_target_list(p);
            if fd_get(p, FD_Q_LIMIT_CNT) == 0
                && fd_get(p, FD_Q_LIMIT_OFF) == 0
                && fd_get(p, FD_Q_ROWMARKS) == 0
                && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
                && fd_get(p, FD_Q_HAS_SRFS) == 0
                && fd_get(p, FD_Q_HAS_AGGS) == 0
                && fd_get(p, FD_Q_GCLAUSE) == 0
                && fd_get(p, FD_Q_GSETS) == 0
                && fd_get(p, FD_Q_HAVING) == 0
                && fd_get(p, FD_Q_DCLAUSE) == 0
                && fd_get(p, FD_Q_HAS_DIST_ON) == 0
                && !pg_contain_volatile(pg_ptr(tl))?
                && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(p)?)
                && checks::sorts_raise(pg_ptr(p))? == 0
            {
                let stripped = checks::strip_arithmetic(p, tl)?;
                ps = checks::query_expr_raises(pg_ptr(p), pg_ptr(stripped))? == 0;
            }
        }
        if want_prune
            && fd_get(p, FD_Q_CMD_TYPE) == PG_CMD_SELECT
            && fd_get(p, FD_Q_SETOPS) == 0
            && fd_get(p, FD_Q_LIMIT_CNT) == 0
            && fd_get(p, FD_Q_LIMIT_OFF) == 0
            && fd_get(p, FD_Q_ROWMARKS) == 0
            && fd_get(p, FD_Q_HAS_MOD_CTE) == 0
            && fd_get(p, FD_Q_HAS_SRFS) == 0
            && fd_get(p, FD_Q_DCLAUSE) == 0
            && fd_get(p, FD_Q_HAS_DIST_ON) == 0
            && checks::having_safe(p)? != 0
            && !pg_contain_volatile(pg_ptr(read::query_target_list(p)))?
            && !(fd_get(p, FD_Q_HAS_WIN) != 0 && window_clauses_volatile(p)?)
            && checks::sorts_raise(pg_ptr(p))? == 0
        {
            let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
            let chk = expressions::alloc_zero(q_sz)?;
            expressions::copy_bytes(chk, p, q_sz)?;
            fd_set(
                chk,
                FD_Q_TLIST,
                checks::strip_arithmetic(p, read::query_target_list(p))?,
            )?;
            fd_set(
                chk,
                FD_Q_HAVING,
                ptr_u(expressions::copy_node(pg_ptr(fd_get(p, FD_Q_HAVING)))?),
            )?;
            pe = !postagg_raises(chk, false, false, true)?;
            pg::free(chk as *mut _)?;
        }
        Ok((qs, ps, pe))
    }
    fn expr_step(&mut self, n: PgPtr) -> Result<GsetHostExpr, SiftError> {
        let p = ptr_u(n);
        match node_kind(n) {
            PG_NODE_VAR => {
                let v = var_fields(n);
                return Ok(if v.levelsup == 0 && v.varattno > 0 {
                    GsetHostExpr::Var {
                        rti: v.varno,
                        attno: v.varattno,
                    }
                } else {
                    GsetHostExpr::Opaque
                });
            }
            PG_NODE_LIST => {
                return Ok(GsetHostExpr::BoolOp {
                    op: GsetBoolOp::And,
                    args_list: n,
                });
            }
            _ => {}
        }
        let (_, k, _) = node_tags(p);
        Ok(match k {
            NK_RELABEL => GsetHostExpr::Relabel(pg_ptr(fd_get(p, FD_RELABEL_ARG))),
            NK_OP | NK_FUNC => {
                let is_op = k == NK_OP;
                let fid = if is_op {
                    let f = fd_get(p, FD_OPER_FUNCID);
                    if f != 0 {
                        f
                    } else {
                        expressions::operator_function(read::op_no(p))?
                    }
                } else {
                    read::func_id(p)
                };
                if fid != 0 && (cte::procedure_flags(fid)? & 1) != 0 {
                    GsetHostExpr::StrictCall(pg_ptr(fd_get(
                        p,
                        if is_op { FD_OPER_ARGS } else { FD_FE_ARGS },
                    )))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_NULLTEST if fd_get(p, FD_NTEST_ISROW) == 0 => GsetHostExpr::NullTest {
                is_not_null: fd_get(p, FD_NTEST_TYPE) == PG_NTEST_IS_NOT_NULL,
                arg: pg_ptr(fd_get(p, FD_NTEST_ARG)),
            },
            NK_BOOL => {
                let op = match fd_get(p, FD_BOOL_OP) {
                    PG_BOOL_AND => GsetBoolOp::And,
                    PG_BOOL_OR => GsetBoolOp::Or,
                    _ => GsetBoolOp::Not,
                };
                GsetHostExpr::BoolOp {
                    op,
                    args_list: pg_ptr(fd_get(p, FD_BOOL_ARGS)),
                }
            }
            NK_BOOLTEST => {
                let bt = fd_get(p, FD_BTEST_TYPE);
                if bt == PG_BTEST_IS_TRUE || bt == PG_BTEST_IS_FALSE {
                    GsetHostExpr::BoolTestTrueFalse(pg_ptr(fd_get(p, FD_BTEST_ARG)))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SAOP => {
                let args = fd_get(p, FD_SCALAR_ARR_ARGS);
                let mut fid = fd_get(p, FD_SCALAR_ARR_FUNCID);
                if fid == 0 {
                    fid = expressions::operator_function(fd_get(p, FD_SCALAR_ARR_OPNO))?;
                }
                if fd_get(p, FD_SCALAR_ARR_USEOR) != 0
                    && p_list_len(args) == 2
                    && fid != 0
                    && (cte::procedure_flags(fid)? & 1) != 0
                {
                    GsetHostExpr::SaopAnyStrict(pg_ptr(p_list_nth(args, 0)))
                } else {
                    GsetHostExpr::Opaque
                }
            }
            NK_SUBLINK if fd_get(p, FD_SL_TYPE) == PG_SL_ANY && fd_get(p, FD_SL_TESTEXPR) != 0 => {
                GsetHostExpr::SubLinkAny(pg_ptr(fd_get(p, FD_SL_TESTEXPR)))
            }
            _ => GsetHostExpr::Opaque,
        })
    }
    fn target_info(
        &mut self,
        q: PgPtr,
        te: PgPtr,
        want_plain: bool,
        want_group: bool,
    ) -> Result<GsetTargetIr, SiftError> {
        let p = ptr_u(q);
        let t = ptr_u(te);
        let resno = read::tle_resno(t) as i16;
        let resjunk = read::tle_resjunk(t) != 0;
        let mut out = GsetTargetIr {
            resno,
            resjunk,
            plain_var_rti: 0,
            plain_var_attno: 0,
            group_ref: 0,
        };
        if resjunk {
            return Ok(out);
        }
        let expr = read::tle_expr(t);
        if want_plain {
            let v = checks::plain_var(expr)?;
            if v != 0 {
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
            let tl = read::query_target_list(p);
            let mut mref = 0u32;
            for sgc in p_list_vec(fd_get(p, FD_Q_GCLAUSE)) {
                let r = fd_get(sgc, FD_SGC_REF) as u32;
                if (sgref != 0 && r == sgref)
                    || pg_equal(
                        pg_ptr(ku),
                        pg_ptr(checks::ungroup_expr(
                            p,
                            ptr_u(expressions::sort_expression(pg_ptr(sgc), pg_ptr(tl))?),
                        )?),
                    )?
                {
                    mref = r;
                    break;
                }
            }
            if mref != 0 && (fd_get(p, FD_Q_HAS_WIN) == 0 || window_isolates_key_rs(p, mref, ku)?) {
                out.group_ref = mref;
            }
        }
        Ok(out)
    }
    fn window_plain_var(&mut self, q: PgPtr, sgc: PgPtr) -> Result<(u32, i16), SiftError> {
        let ex = ptr_u(expressions::sort_expression(
            sgc,
            pg_ptr(read::query_target_list(ptr_u(q))),
        )?);
        let v = checks::plain_var(ex)?;
        if v != 0 {
            let att = read::var_attno(v) as i16;
            if att > 0 {
                return Ok((read::var_no(v) as u32, att));
            }
        }
        Ok((0, 0))
    }
    fn asks_grouping(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        let kids = walk_children(ptr_u(q), true, 0)?;
        for c in kids {
            if grouping_func_walk(c, 0)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn expand_sets(&mut self, q: PgPtr, max_sets: i32) -> Result<PgPtr, SiftError> {
        Ok(expressions::group_sets(q, max_sets as i64 as u64)?)
    }
    fn clear_plain_gsets(&mut self, q: PgPtr) -> Result<(), SiftError> {
        client::fd_set(q.raw.cast(), FD_Q_GSETS, 0);
        client::fd_set(q.raw.cast(), FD_Q_GDISTINCT, 0);
        if pg_is_18_plus() && client::fd_get(q.raw.cast(), FD_Q_HAS_GROUP_RTE) != 0 {
            for (idx, rte) in p_list_vec(read::query_rtable(ptr_u(q)))
                .into_iter()
                .enumerate()
            {
                if read::rte_kind(rte) == PG_RTE_GROUP {
                    let group_rti = (idx + 1) as i32;
                    for c in walk_children(ptr_u(q), true, 0)? {
                        strip_group_nulling_walk(c, group_rti, 0)?;
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    fn apply_kept_sets(
        &mut self,
        q: PgPtr,
        sets_list: PgPtr,
        kept_indices: &[u32],
    ) -> Result<(), SiftError> {
        let mut out = 0u64;
        for &idx in kept_indices {
            let s = p_list_nth(ptr_u(sets_list), idx as usize);
            let kind = if s == 0 {
                PG_GSET_EMPTY
            } else {
                PG_GSET_SIMPLE
            };
            let cp = ptr_u(expressions::copy_list(pg_ptr(s))?);
            let gs = ptr_u(expressions::grouping_set(kind, pg_ptr(cp))?);
            out = p_lappend(out, gs)?;
        }
        let final_gs = if p_list_len(out) == 1 {
            out
        } else {
            p_lappend(
                0,
                ptr_u(expressions::grouping_set(PG_GSET_SETS, pg_ptr(out))?),
            )?
        };
        client::fd_set(q.raw.cast(), FD_Q_GSETS, final_gs);
        client::fd_set(q.raw.cast(), FD_Q_GDISTINCT, 0);
        Ok(())
    }
}
pub fn _gset_walk_probe_noop(n: u64) -> Result<bool, SiftError> {
    walk_expr(n, false, &mut |_| Ok(WalkCtrl::Skip))
}
