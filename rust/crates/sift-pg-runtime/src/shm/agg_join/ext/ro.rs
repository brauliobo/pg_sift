use crate::shm::agg_join::{call_join, exports, run_join};
use core::ffi::c_void;
use sift_host::SiftError;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::{
    ExprCbHeader, OID_JSONB, SIFT_AGG_ARM_SINGLE, SIFT_AGG_PGX_RELID, SIFT_AGG_REFUSE_JOIN,
    SVD_ARITH, SVD_NUM_EXPR, SVD_PG_EXPR, bms_singleton, list_len, list_nth, p_u64, pc_u64,
    pg_copy_object, pg_cost_gucs, pg_node_tag, pg_var_info, u64_p, u64_pm,
};
#[repr(C)]
struct PgExprFactMap {
    hdr: ExprCbHeader,
    p: u64,
    sh: u64,
    it: *const CSiftAggPgItem,
}
fn pk_ec_in(pks: u64, ec: u64) -> Result<bool, SiftError> {
    let n = list_len(pks)?;
    for i in 0..n {
        if join_host::index_match(list_nth(pks, i)?, 0, 2, &[])?[0] == ec {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn cb_mutate_pgexpr_fact_var(ctx: *mut c_void, node: u64) -> Result<u64, SiftError> {
    unsafe {
        if node == 0 {
            return Ok(0);
        }
        let m = &*ctx.cast::<PgExprFactMap>();
        if pg_node_tag(node)? == 1 {
            let (varno, varattno, _, varlevelsup, _, _, _) = pg_var_info(node)?;
            let (k, it) = (i32::from(varattno) - 1, &*m.it);
            if varno == SIFT_AGG_PGX_RELID && varlevelsup == 0 && k >= 0 && k < it.nin {
                let col = &it.col[k as usize];
                let mut attno = i32::from(col.attno);
                if col.src == 0 && col.jleaf == 0 && col.jmember == 0 && attno > 0 {
                    let p1 = join_host::structs::tail::element_plan(m.p)?;
                    let p2 = join_host::structs::tail::aggregate_ops(m.p)?;
                    let is_table = (&*pc_u64::<CSiftAggSpec>(p1[0])).is_table;
                    if !is_table {
                        let ix = p2[3];
                        attno = if ix != 0 {
                            let ncols =
                                ((join_host::structs::tail::index(ix)?[2] >> 16) & 0xffff) as i32;
                            if attno <= ncols {
                                join_host::structs::tail::index_size(ix, (attno - 1) as u64)?[2]
                                    as i64 as i32
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                    }
                    if attno > 0 {
                        let fact = u64_pm((&*pc_u64::<CSiftAggJoinShape>(m.sh)).fact);
                        let frelid = join_host::structs::relation(fact)?[0] >> 32;
                        return join_host::complex::ast(
                            node,
                            frelid,
                            3,
                            &[frelid, attno as u64, attno as u64],
                        )
                        .map(|out| out[0]);
                    }
                }
            }
            return pg_copy_object(node);
        }
        join_host::mutate(node, ctx as usize as u64, 0, &[]).map(|out| out[0])
    }
}
fn virtual_expr_may_raise_after(root: u64, expr: u64, quals: u64) -> Result<bool, SiftError> {
    if expr == 0 {
        return Ok(false);
    }
    Ok(if root != 0 {
        join_host::ext::planned_errors(root, expr, 4, &[quals])?[0] != 0
    } else {
        join_host::ext::node_errors(expr, 0, 0)?[0] != 0
    })
}
fn pre_derive_raises(p: u64, sh: u64, quals: u64) -> Result<bool, SiftError> {
    unsafe {
        let p0 = join_host::structs::tail::aggregate_plan(p)?;
        let p1 = join_host::structs::tail::element_plan(p)?;
        let p3 = join_host::structs::tail::aggregate_flags(p)?;
        if ((p3[0] >> 1) & 1) != 0 {
            return Ok(true);
        }
        let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
        let nd = (sp.nderive as usize).min(sp.derive.len());
        for k in 0..nd {
            let dk = sp.derive[k].kind;
            if dk == SVD_ARITH || dk == SVD_NUM_EXPR {
                return Ok(true);
            }
            if dk == SVD_PG_EXPR {
                let mut it: CSiftAggPgItem = core::mem::zeroed();
                join_host::ext::tail::pg_expression(
                    p1[0],
                    u64_p(&sp.derive[k]),
                    0,
                    &[u64_pm(&mut it)],
                )?[0];
                let mut expr = u64_pm(it.expr);
                if quals != 0 && sh != 0 {
                    let mut map = PgExprFactMap {
                        hdr: ExprCbHeader { kind: 6 },
                        p,
                        sh,
                        it: &raw const it,
                    };
                    expr = cb_mutate_pgexpr_fact_var((&raw mut map).cast::<c_void>(), expr)?;
                }
                if virtual_expr_may_raise_after(p0[0], expr, quals)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub(crate) fn handle_ro_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            240 => {
                let mp = join_host::structs::tail::memo_path(a)?;
                out[0] = mp[0];
                out[1] = mp[2];
            }
            241 => {
                let (r0, r2) = (
                    join_host::structs::relation(a)?,
                    join_host::structs::relation_paths(a)?,
                );
                out = [r2[0], r2[1], (r0[0] >> 19) & 1, 0];
            }
            242 => {
                if c == 0 {
                    let rc = join_host::structs::case_when(0, a)?;
                    out[0] = rc[2];
                    out[1] = rc[3];
                } else {
                    out[0] = call_join(70, &[a, b, in_u64[0]])?;
                }
            }
            243 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                if c == 0 {
                    if p0[3] == 0 {
                        return Ok(out);
                    }
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    out[0] =
                        1 | (u64::from(x.elem.semi) << 1) | (u64::from(!x.resid.is_null()) << 2);
                    out[1] = if x.elem.semi { x.nmain } else { x.td_after } as u64;
                } else {
                    let d = (c - 1) as usize;
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let xd = &x.dim[d];
                    let mut ok = x.on[d].is_null()
                        && !xd.first_row
                        && !xd.probed
                        && xd.nkeys > 0
                        && call_join(9, &[p0[0], u64_pm(sh.dim[d].rel), sh.nd as u64])? != 0;
                    for k in 0..xd.nkeys.max(0) as usize {
                        if !ok {
                            break;
                        }
                        let key_is_col = xd.kres[k] == 0 && xd.kcol[k] > 0;
                        if !key_is_col
                            || xd.fsrc[k] != 0
                            || xd.kx[k] != 0
                            || xd.fatt[k] <= 0
                            || xd.fatt[k] >= 16384
                            || xd.ftype[k] == OID_JSONB
                        {
                            ok = false;
                        }
                    }
                    out[0] = u64::from(xd.mode);
                    out[1] = u64::from(ok);
                }
            }
            244 => {
                let pks3 = join_host::structs::planner_keys(a)?;
                let qpk = join_host::structs::planner_params(a)?[0];
                if c == 0 {
                    let spk = join_host::structs::tail::path_keys(b)?[3];
                    let ec = if spk != 0 {
                        join_host::index_match(list_nth(spk, 0)?, 0, 2, &[])?[0]
                    } else {
                        0
                    };
                    out[0] = u64::from(
                        ec != 0
                            && !pk_ec_in(pks3[0], ec)?
                            && !pk_ec_in(pks3[1], ec)?
                            && !pk_ec_in(pks3[2], ec)?
                            && !pk_ec_in(pks3[3], ec)?
                            && !pk_ec_in(qpk, ec)?,
                    );
                } else {
                    let s = in_u64[0];
                    let q = in_u64[1];
                    let unused = c == 2;
                    let s_pk = join_host::structs::tail::path_keys(s)?[3];
                    let q_pk = join_host::structs::tail::path_keys(q)?[3];
                    let same_or_better = join_host::index_match(s_pk, q_pk, 3, &[])?[0] != 0;
                    let s1 = join_host::structs::tail::path_costs(s)?;
                    let q1 = join_host::structs::tail::path_costs(q)?;
                    let sc = f64::from_bits(s1[2]);
                    let qc = f64::from_bits(q1[2]);
                    let gucs = pg_cost_gucs()?;
                    let d_cmp = join_host::structs::tail::disabled(q, s)?;
                    let not_more_dis = d_cmp[0] == 0;
                    let less_dis = d_cmp[1] != 0;
                    let cost_beats = if less_dis {
                        true
                    } else {
                        let _ = gucs.disable_cost;
                        if same_or_better {
                            qc < sc
                        } else {
                            qc * 1.02 <= sc
                        }
                    };
                    let q0 = join_host::complex::tail::range_table(q, 0, 3, &[])?;
                    let s0 = join_host::complex::tail::range_table(s, 0, 3, &[])?;
                    let o0 = join_host::structs::relation(b)?;
                    let par_ok = ((q0[0] >> 11) & 1) != 0
                        || ((s0[0] >> 11) & 1) == 0
                        || ((o0[0] >> 19) & 1) == 0;
                    let mut order_ok = unused || same_or_better;
                    if !order_ok && matches!(o0[0] & 0xff, 4 | 5) {
                        let par_r = join_host::structs::planner(a)?[1];
                        let par_ok_lim = par_r == 0 || {
                            let pp = join_host::structs::planner(par_r)?[0];
                            join_host::structs::query_limits(pp)?[1] == 0
                                && f64::from_bits(join_host::structs::planner_costs(par_r)?[0])
                                    <= 0.0
                        };
                        if par_ok_lim {
                            let sp = join_host::sort(a, b, 0, &[q, s_pk])?[0];
                            if (join_host::compare_paths(sp, s, 0, &[])?[0] as i64) < 0 {
                                order_ok = true;
                            }
                        }
                    }
                    if !order_ok {
                        order_ok = (pks3[0] == 0
                            || join_host::index_match(pks3[0], q_pk, 3, &[])?[0] != 0)
                            && (pks3[1] == 0
                                || join_host::index_match(pks3[1], q_pk, 3, &[])?[0] != 0)
                            && (pks3[2] == 0
                                || join_host::index_match(pks3[2], q_pk, 3, &[])?[0] != 0)
                            && (pks3[3] == 0
                                || join_host::index_match(pks3[3], q_pk, 3, &[])?[0] != 0)
                            && (qpk == 0 || join_host::index_match(qpk, q_pk, 3, &[])?[0] != 0);
                    }
                    out[0] = u64::from(cost_beats && not_more_dis && par_ok && order_ok);
                }
            }
            245 => {
                let r0 = join_host::structs::planner(a)?;
                let pks3 = join_host::structs::planner_keys(a)?;
                let qpk = join_host::structs::planner_params(a)?[0];
                if c == 0 {
                    let q1 = join_host::structs::query_clauses(r0[0])?;
                    out[0] = u64::from(
                        q1[0] != 0
                            && pks3[2] != 0
                            && pks3[0] == 0
                            && pks3[1] == 0
                            && pks3[3] == 0
                            && r0[1] == 0,
                    );
                } else if c == 1 {
                    let pk = join_host::structs::tail::path_keys(b)?[3];
                    let res = join_host::complex::tail::cost(pks3[2], pk, 1, &[])?;
                    out[0] = u64::from(res[0] != 0 || (res[1] as i64) > 0);
                } else {
                    let q2 = join_host::structs::query_limits(r0[0])?;
                    let tf = f64::from_bits(join_host::structs::planner_costs(a)?[0]);
                    out[0] = u64::from(q2[1] != 0 || tf > 0.0);
                    out[1] = u64::from(
                        pks3[0] != 0 || pks3[1] != 0 || pks3[2] != 0 || pks3[3] != 0 || qpk != 0,
                    );
                }
            }
            246 => {
                let (reads, nr) =
                    exports::join_empty_reads_paths_dims(a, b, in_u64[0], c as u32, in_u64[1])?;
                out[0] = u64::from(reads);
                out[1] = nr;
            }
            247 => {
                out[0] = if c == 0 {
                    call_join(123, &[a, b, in_u64[0]])?
                } else {
                    call_join(122, &[a, b, in_u64[0]])?
                };
            }
            248 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                let erelid = join_host::structs::relation(u64_pm(sh.elem))?[0] >> 32;
                let frelid = join_host::structs::relation(u64_pm(sh.fact))?[0] >> 32;
                let fns = join_host::complex::tail::range_table(a, erelid, 1, &[0])?[2];
                let nf = list_len(fns)?;
                for i in 0..nf {
                    let rtf = list_nth(fns, i)?;
                    let expr = join_host::target_entry(rtf, 0, 2)?[0];
                    let is_fe = pg_node_tag(expr)? == 5;
                    let (kind, arg0) = if is_fe {
                        let fe = join_host::structs::function(expr)?;
                        let kp =
                            sift_pg_agg_plan::plan::expr::jsonb_check::sift_agg_jsonb_srf_want_type(
                                fe[0] as u32,
                            );
                        (u64_p(kp), fe[3])
                    } else {
                        (0, 0)
                    };
                    if join_host::ext::planned_errors(a, expr, 1, &[])?[0] != 0
                        && (kind == 0
                            || join_host::ext::ordered_quals(
                                a,
                                u64_pm(sh.fact),
                                8,
                                &[frelid, arg0, kind],
                            )?[0]
                                == 0)
                    {
                        out[0] = 1;
                        break;
                    }
                }
            }
            249 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let p1 = join_host::structs::tail::element_plan(a)?;
                    let p3 = join_host::structs::tail::aggregate_flags(a)?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                    let fact = u64_pm(sh.fact);
                    let fbri = join_host::structs::relation(fact)?[2];
                    let pe = !sh.sub_qual.is_null()
                        && sift_pg_agg_plan::plan::join::pg::bms_num_members(
                            join_host::structs::restriction_relids(u64_p(sh.sub_qual), 0)?[0],
                        )? > 0;
                    let (mut nontest, mut tests, mut guarded) = (false, false, false);
                    let nri = list_len(fbri)?;
                    for i in 0..nri {
                        let ri = list_nth(fbri, i)?;
                        let r0 = join_host::structs::restriction(ri, 0)?;
                        guarded |=
                            join_host::ext::ordered_quals(p0[0], fact, 2, &[ri])?[0] != r0[0];
                        if ((r0[1] >> 3) & 1) != 0 || (pe && ri == u64_p(sh.sub_qual)) {
                            continue;
                        }
                        if join_host::ext::unnest_tests(a, ri, 1, &[])?[0] != 0 {
                            tests |= join_host::expression_flags(r0[0], 4)?[0] != 0
                                || join_host::ext::planned_errors(p0[0], r0[0], 0, &[])?[0] != 0;
                        } else if join_host::ext::planned_errors(
                            p0[0],
                            join_host::ext::ordered_quals(a, r0[0], 3, &[])?[0],
                            0,
                            &[],
                        )?[0]
                            != 0
                        {
                            nontest = true;
                        }
                    }
                    if tests && join_host::ext::unnest_tests(a, 0, 2, &[])?[0] != 0 {
                        tests = false;
                    }
                    let iq_safe = sp.indexqual.is_null()
                        || join_host::ext::planned_errors(
                            p0[0],
                            join_host::ext::ordered_quals(a, u64_pm(sp.indexqual), 3, &[])?[0],
                            0,
                            &[],
                        )?[0]
                            == 0;
                    let dns_ok = if p0[3] != 0 {
                        let m = (&*pc_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact;
                        call_join(137, &[b, u64::from(m)])? != 0
                    } else {
                        false
                    };
                    out[0] = u64::from(nontest)
                        | (u64::from(tests) << 1)
                        | (u64::from(guarded) << 2)
                        | (u64::from(
                            p0[3] == 0 || join_host::ext::unnest_tests(a, fbri, 3, &[])?[0] != 0,
                        ) << 3)
                        | (((p3[0] >> 4) & 1) << 4)
                        | (u64::from(iq_safe) << 5)
                        | (u64::from(dns_ok) << 6);
                    out[1] = if !sh.elem.is_null() {
                        join_host::structs::relation(u64_pm(sh.elem))?[1]
                    } else {
                        0
                    };
                } else if c == 1 {
                    out[0] = call_join(91, &[a, b, u64::from(in_u64[0] != 0)])?;
                } else if c == 2 {
                    let x = join_host::structs::tail::aggregate_plan(a)?[3];
                    out[0] = (&*pc_u64::<CSiftAggExt>(x)).nmain as u64;
                } else if (3..100).contains(&c) {
                    let x = join_host::structs::tail::aggregate_plan(a)?[3];
                    out[0] = u64::from((&*pc_u64::<CSiftAggExt>(x)).dim[(c - 3) as usize].mode);
                } else if c < 0 {
                    let d = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[((-c) - 1) as usize];
                    out[0] = call_join(125, &[a, u64_p(d)])?;
                } else if c == 100 {
                    let (reads, nr) =
                        exports::join_empty_reads_dims(a, b, in_u64[0] as u32, in_u64[1])?;
                    out[0] = u64::from(reads);
                    out[1] = nr;
                } else if c == 101 {
                    let mut ov = [0u64; 2];
                    run_join(135, &[b, in_u64[0]], &mut ov)?;
                    out[0] = ov[0];
                    out[1] = ov[1];
                    if in_u64[2] == 1 {
                        out[2] = exports::join_first_quals(a, in_u64[1])?;
                    }
                } else if c == 102 {
                    let fbri = join_host::structs::relation(b)?[2];
                    let nri = list_len(fbri)?;
                    let mut g = false;
                    for i in 0..nri {
                        let ri = list_nth(fbri, i)?;
                        let cl = join_host::structs::restriction(ri, 0)?[0];
                        g |= join_host::ext::ordered_quals(a, b, 2, &[ri])?[0] != cl;
                    }
                    out[0] = u64::from(g);
                } else if c == 103 {
                    out[0] = exports::join_first_quals(a, b)?;
                }
            }
            250 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let x = &mut *p_u64::<CSiftAggExt>(p0[3]);
                if c == 0 {
                    x.cut_equi_only = false;
                    x.dim_empty_none = 0;
                } else if c == 1 {
                    x.quals_first = false;
                    x.empty_reads = 0;
                } else if c == 2 {
                    x.quals_first = false;
                    x.cut_equi_only = true;
                    x.empty_reads = in_u64[0] as u32;
                } else {
                    if in_u64[0] != 0 {
                        x.quals_first = true;
                    }
                    x.empty_reads = in_u64[1] as u32;
                    x.dim_empty_none = in_u64[2] as u32;
                    if x.empty_reads == 1 && x.first_quals.is_null() {
                        x.first_quals = p_u64(if b != 0 {
                            b
                        } else {
                            exports::join_first_quals(p0[0], in_u64[3])?
                        });
                    }
                }
            }
            251 => {
                if c >= 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let mut ov = [0u64; 3];
                    run_join(128, &[p0[0], p0[2], b, c as u64], &mut ov)?;
                    let xd = &mut (&mut *p_u64::<CSiftAggExt>(p0[3])).dim[c as usize];
                    xd.guard_dims = ov[1] as u32;
                    xd.guard_any_row = ov[2] as u32;
                    out[0] = ov[0];
                } else if c == -1 {
                    out[0] = join_host::ext::tail::dimension_quals(a, b, 1, &[])?[0];
                } else if join_host::ext::tail::dimension_quals(a, in_u64[0], 5, &[in_u64[1]])?[0]
                    != 0
                {
                    let one = bms_singleton(in_u64[3] as u32)?;
                    let ok = join_host::ext::tail::dimension_quals(a, b, 7, &[one])?[0] != 0
                        && join_host::ext::tail::dimension_quals(a, in_u64[2], 6, &[one, 0])?[0]
                            != 0;
                    out[0] = u64::from(!ok);
                }
            }
            252 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let p1 = join_host::structs::tail::element_plan(a)?;
                let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                let parse = join_host::structs::planner(b)?[0];
                let tlist = join_host::structs::query_flags(parse)?[2];
                let having = join_host::structs::query_limits(parse)?[0];
                let jexpr_r = if p0[3] != 0 {
                    let je = u64_pm((&*pc_u64::<CSiftAggExt>(p0[3])).jexpr);
                    je != 0 && virtual_expr_may_raise_after(b, je, 0)?
                } else {
                    false
                };
                out[0] = u64::from(
                    join_host::ext::aggregate_errors(u64_pm(sp.gen_written), 0, 0)?[0] != 0
                        || join_host::ext::aggregate_errors(u64_pm(sp.genref), 0, 0)?[0] != 0
                        || pre_derive_raises(a, 0, 0)?
                        || jexpr_r
                        || join_host::ext::planned_errors(b, u64_pm(sp.filter), 1, &[])?[0] != 0
                        || join_host::ext::planned_errors(b, tlist, 1, &[])?[0] != 0
                        || join_host::ext::planned_errors(b, having, 1, &[])?[0] != 0,
                );
            }
            253 => {
                let p0 = join_host::structs::tail::aggregate_plan(a)?;
                let p1 = join_host::structs::tail::element_plan(a)?;
                if c == 0 {
                    let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let gen_r = join_host::ext::aggregate_errors(u64_pm(sp.gen_written), 0, 0)?[0]
                        != 0
                        || join_host::ext::aggregate_errors(u64_pm(sp.genref), 0, 0)?[0] != 0;
                    let (jexpr_r, xresid_r) = if p0[3] != 0 {
                        let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                        (
                            !x.jexpr.is_null()
                                && virtual_expr_may_raise_after(p0[0], u64_pm(x.jexpr), 0)?,
                            !x.resid.is_null()
                                && virtual_expr_may_raise_after(p0[0], u64_pm(x.resid), 0)?,
                        )
                    } else {
                        (false, false)
                    };
                    let resid_r =
                        join_host::ext::planned_errors(p0[0], u64_pm(sh.resid), 2, &[])?[0] != 0
                            || xresid_r;
                    let pdr = pre_derive_raises(a, b, in_u64[0])?;
                    let piped = join_host::ext::aggregate_errors(0, 0, p0[3])?[2] != 0;
                    let keeps = join_host::ext::plain_var(a, 0, 4)?[0] != 0;
                    out[0] = u64::from(piped)
                        | (u64::from(gen_r) << 1)
                        | (u64::from(jexpr_r) << 2)
                        | (u64::from(resid_r) << 3)
                        | (u64::from(pdr) << 4)
                        | (u64::from(keeps) << 5);
                } else if c < 100 {
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let idx = (c - 1) as usize;
                    out[0] = u64::from(x.dim[idx].mode);
                    out[1] = u64::from(!x.on[idx].is_null());
                } else {
                    let j = (c - 100) as usize;
                    let pq = in_u64[0];
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let mut r =
                        join_host::ext::tail::dimension_quals(p0[0], u64_p(&sh.dim[j]), 3, &[pq])?
                            [0]
                            != 0
                            || (!x.on[j].is_null()
                                && virtual_expr_may_raise_after(p0[0], u64_pm(x.on[j]), 0)?);
                    for k in 0..sh.dim[j].nkeys.max(0) as usize {
                        if r {
                            break;
                        }
                        if x.dim[j].kx[k] > 0
                            && join_host::ext::planned_errors(
                                p0[0],
                                u64_p(sh.dim[j].probe[k]),
                                3,
                                &[pq],
                            )?[0]
                                != 0
                        {
                            r = true;
                        }
                    }
                    out[0] = u64::from(r);
                }
            }
            254 => match c {
                0 => out[0] = u64_pm((&*pc_u64::<CSiftAggJoinShape>(a)).elem_nest),
                1 => out[0] = join_host::ext::planned_errors(a, b, 3, &[in_u64[0]])?[0],
                2 => {
                    out[0] =
                        join_host::ext::query_errors(join_host::structs::planner(a)?[0], b, 3, &[])?
                            [0]
                }
                3 => {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let pe_unk = (&*pc_u64::<CSiftAggExt>(p0[3])).probe_empty == 4;
                    let mem_r = join_host::ext::tail::dimension_quals(p0[0], b, 4, &[])?[0] != 0;
                    let td_reord = exports::join_test_dims_reordered(a, b)?;
                    out[0] =
                        u64::from(pe_unk) | (u64::from(mem_r) << 1) | (u64::from(td_reord) << 2);
                }
                4 => {
                    let rel = join_host::structs::tail::aggregate_plan(a)?[1];
                    let tuples_bits = join_host::structs::relation_size(rel)?[1];
                    join_host::ext::tail::pg_expression(
                        u64_p(SIFT_AGG_ARM_SINGLE.as_ptr()),
                        u64::from(SIFT_AGG_REFUSE_JOIN),
                        4,
                        &[0, tuples_bits],
                    )?[0];
                    out[0] =
                        join_host::ext::query_errors(a, u64::from(SIFT_AGG_REFUSE_JOIN), 8, &[0])?
                            [0];
                }
                _ => {
                    out[0] =
                        join_host::ext::query_errors(a, u64::from(SIFT_AGG_REFUSE_JOIN), 8, &[0])?
                            [0]
                }
            },
            255 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a)?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let has_pc = ((join_host::structs::planner(p0[0])?[3] >> 1) & 1) != 0;
                    let fbri = join_host::structs::relation(u64_pm(sh.fact))?[2];
                    let fr = join_host::ext::planned_errors(p0[0], fbri, 2, &[])?[0] != 0;
                    let lat_safe = call_join(134, &[a, p0[0], b])? != 0;
                    out[0] = u64::from(has_pc) | (u64::from(fr) << 1) | (u64::from(lat_safe) << 2);
                    out[1] = if !sh.elem.is_null() {
                        join_host::structs::relation(u64_pm(sh.elem))?[1]
                    } else {
                        0
                    };
                } else if c == 1 {
                    out[0] = exports::join_probe_empty_reads(
                        a,
                        b,
                        in_u64[0] as u32,
                        in_u64[1],
                        in_u64[2] != 0,
                    )? as u64;
                } else {
                    out[0] = call_join(132, &[a, b, in_u64[0], in_u64[1]])?;
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
