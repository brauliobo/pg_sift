#![cfg(feature = "host-pg")]
mod rewrite_ast;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::{
    F_DATE_TIMESTAMP, F_GENERATE_SERIES_INT4_INT4, F_GENERATE_SERIES_INT4_INT4_INT4,
    F_GENERATE_SERIES_INT8_INT8, F_GENERATE_SERIES_INT8_INT8_INT8,
    F_GENERATE_SERIES_NUMERIC_NUMERIC, F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC,
    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL,
    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL, FD_CTE_NAME, FD_CTE_QUERY, FD_CTE_REC,
    FD_CTE_REFCOUNT, FD_CTEST_COLL, FD_CTEST_TYPID, FD_CTEST_TYPMOD, FD_FE_COLLID, FD_FE_RETSET,
    FD_FE_RETTYPE, FD_FROM_LIST, FD_FROM_QUALS, FD_JOIN_ALIAS, FD_JOIN_LARG, FD_JOIN_QUALS,
    FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE, FD_JOIN_USING, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_NTEST_TYPE, FD_OPER_RETSET, FD_Q_JOINTREE, FD_RTE_CTE_LVL, FD_RTE_CTENAME, FD_RTE_FUNCS,
    FD_RTE_GROUPEXPRS, FD_RTE_LATERAL, FD_RTE_SEC_BARRIER, FD_RTE_SEC_QUALS, FD_RTE_SELF_REF,
    FD_RTE_SUBQUERY, FD_RTE_VALUES, FD_RTF_EXPR, FD_RTR_RTI, FD_SET_COMBINE_ALL,
    FD_SET_COMBINE_LARG, FD_SET_COMBINE_OP, FD_SET_COMBINE_RARG, FD_TE_SGREF, NK_CONST,
    NK_DISTINCT, NK_FROM, NK_FUNC, NK_JOIN, NK_LIST, NK_NULLTEST, NK_OP, NK_QUERY, NK_RELABEL,
    NK_RTE, NK_RTR, NK_SETOP, NK_SUBLINK, NK_VAR, PG_CMD_SELECT, PG_JOIN_FULL, PG_JOIN_INNER,
    PG_JOIN_LEFT, PG_JOIN_RIGHT, PG_LIMIT_COUNT, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL,
    PG_RTE_CTE, PG_RTE_FUNCTION, PG_RTE_GROUP, PG_RTE_RELATION, PG_RTE_SUBQUERY, PG_RTE_VALUES,
    PG_SET_COMBINE_UNION, PL_FIRST_NORMAL_OID, fd_get, fd_set, node_tags, p_bms_add, p_bms_free,
    p_bms_member, p_bms_members, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_nth_oid,
    p_ptrs_to_list, pg_is_18_plus,
};
use crate::plan::cte::tree::{
    WalkCtrl, fold_values_expr, make_int_const, mutate_expr, planner_replaces,
    series_subst_mutator, unwrap_relabel, walk_expr,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::fields;
use crate::plan::host::fields::{
    FD_QUERY_CTELIST, FD_QUERY_DISTINCTCLAUSE, FD_QUERY_GROUPCLAUSE, FD_QUERY_GROUPINGSETS,
    FD_QUERY_HASAGGS, FD_QUERY_HASMODIFYINGCTE, FD_QUERY_HASROWSECURITY, FD_QUERY_HASSUBLINKS,
    FD_QUERY_HASTARGETSRFS, FD_QUERY_HASWINDOWFUNCS, FD_QUERY_HAVINGQUAL, FD_QUERY_LIMITCOUNT,
    FD_QUERY_LIMITOFFSET, FD_QUERY_ROWMARKS, FD_QUERY_SETOPERATIONS, FD_QUERY_SORTCLAUSE,
};
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, pg};
use crate::plan::join::pg::u64_p;
pub(crate) use checks::resolve_values as resolve_values_rtes_rs;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::BOOLOID;
use sift_host::SiftError;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::props_driver::{
    SPINE_NONEMPTY, run_rel_unnullable_in_from, run_series_eval_fn, run_series_nonempty_ex,
};
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::pg_ast::PgPtr;
use sift_vec::cte_plan::pg::PgAstHost;
use sift_vec::cte_plan::series_engine::{
    run_resolve_rte_values_rows, run_series_column_ref, run_series_multi_ok,
    run_values_query_inspect,
};
#[inline]
fn pack_qflags_rs(q: *mut c_void) -> u64 {
    if q.is_null() {
        return 0;
    }
    let jt = read::query_jointree(q);
    let fl = if !jt.is_null() {
        read::from_list(jt).cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    };
    let f0 = if p_list_len(fl) == 1 {
        p_list_nth(fl, 0).cast::<c_void>()
    } else {
        ptr::null_mut::<c_void>()
    };
    let rt = read::query_rtable(q).cast::<c_void>();
    let rlen = p_list_len(rt);
    let rti0 = if !f0.is_null() && node_tags(f0).1 == NK_RTR {
        read::range_index(f0) as usize
    } else {
        0
    };
    let f0_fn =
        rti0 >= 1 && rti0 <= rlen && read::rte_kind(p_list_nth(rt, rti0 - 1)) == PG_RTE_FUNCTION;
    let jq = if !jt.is_null() {
        read::from_quals(jt)
    } else {
        ptr::null_mut::<c_void>()
    };
    let clauses = crate::plan::host::client::fd_flags(
        q,
        [
            FD_QUERY_SETOPERATIONS,
            FD_QUERY_LIMITCOUNT,
            FD_QUERY_LIMITOFFSET,
            FD_QUERY_HAVINGQUAL,
        ],
    );
    let features = crate::plan::host::client::fd_flags(
        q,
        [
            FD_QUERY_HASAGGS,
            FD_QUERY_GROUPCLAUSE,
            FD_QUERY_GROUPINGSETS,
            FD_QUERY_HASWINDOWFUNCS,
            FD_QUERY_DISTINCTCLAUSE,
            FD_QUERY_HASSUBLINKS,
            FD_QUERY_ROWMARKS,
            FD_QUERY_HASTARGETSRFS,
            FD_QUERY_CTELIST,
            FD_QUERY_SORTCLAUSE,
            FD_QUERY_HASMODIFYINGCTE,
            FD_QUERY_HASROWSECURITY,
        ],
    );
    let bit = |cond: bool, sh: u32| if cond { 1u64 << sh } else { 0 };
    bit(read::query_command_type(q) == PG_CMD_SELECT, 0)
        | (u64::from(clauses) << 1)
        | bit(!jt.is_null(), 5)
        | bit(!jq.is_null(), 6)
        | (u64::from(features) << 7)
        | bit(!jt.is_null() && fl.is_null(), 19)
        | bit(!f0.is_null(), 20)
        | bit(rti0 != 0, 21)
        | bit(!f0.is_null() && node_tags(f0).1 == NK_JOIN, 22)
        | bit(f0_fn, 23)
        | bit(rlen == 0, 24)
        | bit(rlen == 1, 25)
        | bit(rlen == 3, 26)
        | bit(!jq.is_null() && node_tags(jq).1 == NK_CONST, 27)
        | bit(read::query_limit_option(q) == PG_LIMIT_COUNT, 28)
        | bit(rlen == 1 && rti0 == 1 && f0_fn, 29)
}
pub(super) fn rewrite_tag(a: u64, b: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0; 4];
    let n = if b == 1 {
        unwrap_relabel(a as usize as *mut c_void)
    } else {
        a as usize as *mut PgNode
    };
    if !n.is_null() {
        if expressions::is_not(PgPtr::new(n))? != 0 {
            out[0] = 14;
            out[1] = (expressions::not_arg(PgPtr::new(n))?.raw) as usize as u64;
        } else {
            let (_, k, _) = node_tags(n.cast());
            out[0] = match k {
                NK_QUERY => 1,
                NK_RTE => 2,
                NK_VAR => 3,
                NK_CONST => 4,
                NK_RELABEL => 5,
                NK_FROM => 6,
                NK_JOIN => 7,
                NK_RTR => 8,
                NK_SETOP => 9,
                NK_OP => 10,
                NK_NULLTEST => 11,
                NK_FUNC => 12,
                NK_DISTINCT => 13,
                NK_SUBLINK => 15,
                NK_LIST => 16,
                _ => 17,
            };
            out[1] = (n) as usize as u64;
        }
    }
    Ok(out)
}
pub(super) fn rewrite_rte(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let rk = read::rte_kind(a);
    let k = match rk {
        PG_RTE_VALUES => 1,
        PG_RTE_SUBQUERY => 2,
        PG_RTE_CTE => 3,
        PG_RTE_FUNCTION => 4,
        PG_RTE_RELATION => 5,
        PG_RTE_GROUP if pg_is_18_plus() => 6,
        _ => 0,
    };
    let flags = k
        | (u64::from(fd_get(a, FD_RTE_LATERAL) != 0) << 4)
        | (u64::from(fd_get(a, FD_RTE_SEC_QUALS) != 0) << 5)
        | (u64::from(fd_get(a, FD_RTE_SELF_REF) != 0) << 6)
        | (u64::from(!fd_ptr(a, FD_RTE_VALUES).is_null()) << 7)
        | (u64::from(fd_get(a, FD_RTE_SEC_BARRIER) != 0) << 8);
    let aux = match k {
        2 => fd_ptr(a, FD_RTE_SUBQUERY),
        1 => fd_ptr(a, FD_RTE_VALUES),
        4 => fd_ptr(a, FD_RTE_FUNCS),
        6 => fd_ptr(a, FD_RTE_GROUPEXPRS),
        _ => fd_ptr(a, FD_RTE_CTENAME),
    };
    Ok([
        flags,
        (aux) as usize as u64,
        fd_get(a, FD_RTE_CTE_LVL),
        (a) as usize as u64,
    ])
}
pub(super) fn rewrite_join(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let jt = match fd_get(a, FD_JOIN_TYPE) {
        PG_JOIN_INNER => 0,
        PG_JOIN_LEFT => 1,
        PG_JOIN_FULL => 2,
        PG_JOIN_RIGHT => 3,
        _ => 4,
    };
    Ok([
        jt,
        fd_get(a, FD_JOIN_LARG),
        fd_get(a, FD_JOIN_RARG),
        fd_get(a, FD_JOIN_QUALS),
    ])
}
pub(super) fn rewrite_const(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let isnull = read::const_isnull(a);
    let ty = read::const_type(a);
    let val = read::const_value(a);
    let is_true = if isnull == 0 && ty as u32 == BOOLOID {
        read::const_value(a)
    } else {
        0
    };
    Ok([isnull, ty, val, is_true])
}
pub(super) fn rewrite_operator(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let args = read::op_args(a).cast::<c_void>();
    let opno = read::op_no(a) as u32;
    let hj = if p_list_len(args) == 2 {
        let t0 = expressions::expression_info(PgPtr::new(p_list_nth(args, 0)))?[0];
        u64::from((cte::operator_flags(u64::from(opno), t0)? & 2) != 0)
    } else {
        0
    };
    Ok([
        (args) as usize as u64,
        u64::from(opno),
        u64::from(opno < PL_FIRST_NORMAL_OID),
        hj,
    ])
}
pub(super) fn rewrite_function(a: *mut c_void) -> Result<[u64; 4], SiftError> {
    let fid = read::func_id(a) as u32;
    Ok([
        crate::plan::host::client::fd_get(a, fields::FD_FUNCEXPR_ARGS),
        u64::from(fid),
        fd_get(a, FD_FE_RETSET),
        u64::from(is_jsonb_srf_oid_rs(fid)?),
    ])
}
mod ast;
struct SeriesHost;
impl PgAstHost for SeriesHost {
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
        match op {
            300 => {
                let (mut count, mut series, mut bad) = (0u64, 0u64, false);
                walk_expr(a, true, &mut |n| {
                    if bad {
                        return Ok(WalkCtrl::Stop);
                    }
                    let (_, k, _) = node_tags(n as usize as *mut c_void);
                    if k == NK_QUERY
                        || (k == NK_OP && fd_get(n as usize as *mut c_void, FD_OPER_RETSET) != 0)
                    {
                        bad = true;
                        return Ok(WalkCtrl::Stop);
                    }
                    if k == NK_FUNC && fd_get(n as usize as *mut c_void, FD_FE_RETSET) != 0 {
                        let na = p_list_len(read::func_args(n as usize as *mut c_void).cast());
                        let id = read::func_id(n as usize as *mut c_void) as u32;
                        let ok = (na == 2
                            && matches!(
                                id,
                                F_GENERATE_SERIES_INT4_INT4
                                    | F_GENERATE_SERIES_INT8_INT8
                                    | F_GENERATE_SERIES_NUMERIC_NUMERIC
                            ))
                            || (na == 3
                                && matches!(
                                    id,
                                    F_GENERATE_SERIES_INT4_INT4_INT4
                                        | F_GENERATE_SERIES_INT8_INT8_INT8
                                        | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC
                                        | F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL
                                        | F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL
                                ));
                        count += 1;
                        if count > 1 || !ok {
                            bad = true;
                            return Ok(WalkCtrl::Stop);
                        }
                        series = n;
                    }
                    Ok(WalkCtrl::Recurse)
                })?;
                out = [count, series, u64::from(bad), 0];
            }
            301 => {
                let mut ok = true;
                let rlen = p_list_len(b as usize as *mut c_void) as i32;
                let res = mutate_expr(a as usize as *mut c_void, &mut |n| {
                    if !ok {
                        return Ok(Some(0));
                    }
                    if node_tags(n as usize as *mut c_void).1 == NK_VAR {
                        let att = read::var_attno(n as usize as *mut c_void) as i32;
                        if read::var_levelsup(n as usize as *mut c_void) != 0
                            || read::var_no(n as usize as *mut c_void) as i32 != c
                            || att < 1
                            || att > rlen
                        {
                            ok = false;
                            return Ok(Some(0));
                        }
                        return Ok(Some(
                            (expressions::copy_node(PgPtr::new(p_list_nth(
                                b as usize as *mut c_void,
                                (att - 1) as usize,
                            )))?
                            .raw) as usize as u64,
                        ));
                    }
                    Ok(None)
                })?;
                out[0] = u64::from(ok);
                out[1] = res;
            }
            302 => {
                let repl = in_u64.first().copied().unwrap_or(0) as usize as *mut PgNode;
                out[0] = mutate_expr(a as usize as *mut c_void, &mut |n| {
                    if n == b {
                        Ok(Some(
                            (expressions::copy_node(PgPtr::new(repl))?.raw) as usize as u64,
                        ))
                    } else {
                        Ok(None)
                    }
                })?;
            }
            303 => {
                if let Some(f) = fold_values_expr(a as usize as *mut PgNode)? {
                    out[0] = 1;
                    out[1] = (f) as usize as u64;
                }
            }
            304 => {
                let ct = expressions::new_case_test()?.raw.cast::<c_void>();
                fd_set(
                    ct,
                    FD_CTEST_TYPID,
                    fd_get(a as usize as *mut c_void, FD_FE_RETTYPE),
                )?;
                fd_set(ct, FD_CTEST_TYPMOD, (-1i32) as i64 as u64)?;
                fd_set(
                    ct,
                    FD_CTEST_COLL,
                    fd_get(a as usize as *mut c_void, FD_FE_COLLID),
                )?;
                out[0] = (ct) as usize as u64;
            }
            305 => {
                let id = a as u32;
                out[0] = match id {
                    F_GENERATE_SERIES_INT4_INT4 | F_GENERATE_SERIES_INT4_INT4_INT4 => 1,
                    F_GENERATE_SERIES_INT8_INT8 | F_GENERATE_SERIES_INT8_INT8_INT8 => 2,
                    F_GENERATE_SERIES_NUMERIC_NUMERIC
                    | F_GENERATE_SERIES_NUMERIC_NUMERIC_NUMERIC => 3,
                    F_GENERATE_SERIES_TIMESTAMP_TIMESTAMP_INTERVAL => 4,
                    F_GENERATE_SERIES_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL => 5,
                    _ => 0,
                };
            }
            306 => {
                let c2 = if c != 0 {
                    in_u64.first().copied().unwrap_or(0) as usize as *mut c_void
                } else {
                    ptr::null_mut::<c_void>()
                };
                let f0 = pg::constant_value(a as *mut _, 0)?.finite != 0;
                let f1 = pg::constant_value(b as *mut _, 0)?.finite != 0;
                let f2 = c2.is_null() || pg::constant_value(c2, 0)?.finite != 0;
                let bad = !(f0 && f1 && f2);
                out[0] = u64::from(bad);
                if !bad {
                    use read::const_value;
                    out[1] = if c2.is_null() {
                        1
                    } else {
                        pg::numeric_compare(const_value(c2), 0, 0)? as u64
                    };
                    out[2] = pg::numeric_compare(
                        const_value(a as usize as *mut c_void),
                        const_value(b as usize as *mut c_void),
                        0,
                    )? as u64;
                } else {
                    out[1] = 1;
                }
            }
            307 => {
                let c2 = in_u64.first().copied().unwrap_or(0) as usize as *mut c_void;
                let r = pg::evaluate_step(u64::from(c != 0), 0, a as *mut _, b as *mut _, c2)?;
                out[..3].copy_from_slice(&[r.ok, r.comparison, (r.node) as usize as u64]);
            }
            308 => {
                let c2 = in_u64.first().copied().unwrap_or(0) as usize as *mut c_void;
                let i0 = pg::constant_value(a as *mut _, 0)?;
                let i1 = pg::constant_value(b as *mut _, 0)?;
                let i2 = pg::constant_value(c2, 0)?;
                let bad = i0.finite == 0 || i1.finite == 0 || i2.finite == 0;
                let month = (i2.months_days >> 32) as u32;
                let day = i2.months_days as u32;
                let sc = if !bad { i2.date_or_sign as u32 } else { 0 };
                out[0] = u64::from(bad) | (u64::from(month) << 32);
                out[1] = u64::from(day) | (u64::from(sc) << 32);
                out[2] = i2.time;
            }
            309 => {
                let c2 = in_u64.first().copied().unwrap_or(0) as usize as *mut c_void;
                let r = pg::evaluate_step(c as u64, 1, a as *mut _, b as *mut _, c2)?;
                out[..3].copy_from_slice(&[r.ok, r.comparison, (r.node) as usize as u64]);
            }
            310 => {
                out[0] = (make_int_const(a as u32, c == 1, b as i64)?) as usize as u64;
            }
            311 => {
                if a != 0 && read::tle_resjunk(a as usize as *mut c_void) == 0 {
                    let row = if p_list_len(b as usize as *mut c_void) == 1 {
                        p_list_nth(b as usize as *mut c_void, 0).cast::<c_void>()
                    } else {
                        ptr::null_mut::<c_void>()
                    };
                    let keep_v = in_u64.first().copied().unwrap_or(0) as u32;
                    let expr = if row.is_null() {
                        Some(read::tle_expr(a as usize as *mut c_void).cast())
                    } else {
                        series_subst_mutator(
                            read::tle_expr(a as usize as *mut c_void).cast(),
                            c as u32,
                            keep_v,
                            0,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            row,
                        )?
                    };
                    if let Some(ex) = expr {
                        let mut host = PgCteHost;
                        let (ok, f) = run_fold_consts(&mut host, PgPtr::new(ex.cast()), 2, 0)?;
                        out[0] = u64::from(ok);
                        out[1] = (f.raw) as usize as u64;
                    }
                }
            }
            312 => {
                let mut host = PgCteHost;
                if in_i32.first().copied().unwrap_or(0) == 0 {
                    let want_c = in_u64.get(3).copied().unwrap_or(0) != 0;
                    let (res, _) = run_series_eval_fn(
                        &mut host,
                        pg_ptr(a),
                        c as u32,
                        pg_ptr(b),
                        0,
                        PgPtr::default(),
                        PgPtr::default(),
                        want_c,
                        want_c,
                        true,
                        false,
                    )?;
                    out[0] = u64::from(res.ok);
                    out[1] = u64::from(res.multi);
                    out[2] = (res.c0.raw) as usize as u64;
                    out[3] = if res.ok {
                        (res.c1.raw) as usize as u64
                    } else {
                        u64::from(res.clean_empty)
                    };
                } else {
                    let (res, expr) = run_series_eval_fn(
                        &mut host,
                        pg_ptr(a),
                        c as u32,
                        pg_ptr(b),
                        in_u64.first().copied().unwrap_or(0) as u32,
                        pg_ptr(in_u64.get(1).copied().unwrap_or(0)),
                        pg_ptr(in_u64.get(2).copied().unwrap_or(0)),
                        false,
                        false,
                        false,
                        true,
                    )?;
                    out[0] = u64::from(res.ok);
                    out[1] = (expr.raw) as usize as u64;
                }
            }
            313 => out[0] = u64::from(a as u32 == F_DATE_TIMESTAMP),
            _ => {}
        }
        Ok(out)
    }
}
pub fn run_resolve_rte_values_rows_rs(
    q: *mut c_void,
    rte: *mut c_void,
    outer: &[u64],
    depth: i32,
) -> Result<u64, SiftError> {
    if q.is_null() || rte.is_null() {
        return Ok(0);
    }
    let mut h = SeriesHost;
    run_resolve_rte_values_rows(&mut h, (q) as usize as u64, u64_p(rte), outer, depth)
}
pub fn run_target_series_nonempty_ex_rs(
    q: u64,
    outer: &[u64],
    proof: u8,
    tracked: &[i32],
) -> Result<bool, SiftError> {
    let need_multi = proof != SPINE_NONEMPTY;
    let mut h = SeriesHost;
    let (ne, _, m) = run_values_query_inspect(
        &mut h,
        q,
        outer,
        if need_multi { tracked } else { &[] },
        need_multi,
        proof == 2,
    )?;
    Ok(ne && (!need_multi || m))
}
pub fn run_target_series_nonempty_direct(q: u64, outer: &[u64]) -> Result<bool, SiftError> {
    run_target_series_nonempty_ex_rs(q, outer, SPINE_NONEMPTY, &[])
}
pub fn run_values_query_quiet_direct(q: u64, outer: &[u64]) -> Result<bool, SiftError> {
    let mut h = SeriesHost;
    let (_, quiet, _) = run_values_query_inspect(&mut h, q, outer, &[], false, false)?;
    Ok(quiet)
}
pub fn run_series_nonempty_direct(
    host: &mut PgCteHost,
    q: *mut PgNode,
    outer: &[u64],
) -> Result<bool, SiftError> {
    let oq = p_ptrs_to_list(outer)? as usize as *mut PgNode;
    let ok = run_series_nonempty_ex(
        host,
        PgPtr::new(q),
        PgPtr::new(oq),
        SPINE_NONEMPTY,
        PgPtr::default(),
    )?;
    p_list_free(oq.cast());
    Ok(ok)
}
pub fn run_series_column_ref_rs(
    q: u64,
    r1: u32,
    r2: u32,
    values_lists: u64,
    tracked_bms: *mut c_void,
) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let tr: Vec<i32> = p_bms_members(tracked_bms.cast())
        .into_iter()
        .map(|x| x as i32)
        .collect();
    let mut h = SeriesHost;
    run_series_column_ref(&mut h, q, r1 as i32, r2 as i32, values_lists, &tr)
}
pub fn run_series_multi_ok_rs(
    rq: u64,
    values_lists: u64,
    rti: u32,
    fn_varno: u32,
    fn_ptr: u64,
    rtf: u64,
    tracked_bms: *mut c_void,
) -> Result<bool, SiftError> {
    if rq == 0 || values_lists == 0 {
        return Ok(false);
    }
    let tracked: Vec<i32> = p_bms_members(tracked_bms.cast())
        .into_iter()
        .map(|member| member as i32)
        .collect();
    let (relation, function) = (rti as i32, fn_varno as i32);
    run_series_multi_ok(
        &mut SeriesHost,
        rq,
        values_lists,
        relation,
        function,
        fn_ptr,
        rtf,
        &tracked,
    )
}
pub use crate::plan::cte::left::*;
pub use crate::plan::cte::read::*;
