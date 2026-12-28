use crate::shm::agg_join::{HOST, exports};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_col_api::agg_join::common;
use sift_col_api::agg_join::dim_guard;
use sift_col_api::agg_join::dim_guard_tree;
use sift_col_api::agg_join::empty_reads;
use sift_col_api::agg_join::host::JoinHost;
use sift_col_api::agg_join::pairs;
use sift_col_api::agg_join::td_order;
use sift_host::SiftError;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::expr::jsonb_check;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::{
    ExprCbHeader, OID_JSONB, SIFT_AGG_ARM_SINGLE, SIFT_AGG_PGX_RELID, SVD_ARITH, SVD_NUM_EXPR,
    SVD_PG_EXPR, bms_singleton, list_len, list_nth, p_u64, pc_u64, pg_copy_object, pg_cost_gucs,
    pg_node_tag, pg_var_info,
};
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct PgExprFactMap {
    hdr: ExprCbHeader,
    p: *mut u8,
    sh: *mut u8,
    it: *const CSiftAggPgItem,
}
fn pk_ec_in(pks: u64, ec: *mut u8) -> Result<bool, SiftError> {
    let n = list_len(pks as usize as *mut sift_abi::PgList)?;
    for i in 0..n {
        if join_host::pathkey_pk_eclass(list_nth(pks as usize as *mut sift_abi::PgList, i)?.cast())?
            == ec.cast()
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn cb_mutate_pgexpr_fact_var(ctx: *mut PgNode, node: u64) -> Result<u64, SiftError> {
    unsafe {
        if node == 0 {
            return Ok(0);
        }
        let m = &*ctx.cast::<PgExprFactMap>();
        if pg_node_tag((node as usize as *mut u8).cast())? == 1 {
            let (varno, varattno, _, varlevelsup, _, _, _) =
                pg_var_info((node as usize as *mut u8).cast())?;
            let (k, it) = (i32::from(varattno) - 1, &*m.it);
            if varno == SIFT_AGG_PGX_RELID && varlevelsup == 0 && k >= 0 && k < it.nin {
                let col = &it.col[k as usize];
                let mut attno = i32::from(col.attno);
                if col.src == 0 && col.jleaf == 0 && col.jmember == 0 && attno > 0 {
                    let p1 = join_host::structs::tail::element_plan(m.p.cast());
                    let p2 = join_host::structs::tail::aggregate_ops(m.p.cast())?;
                    let is_table = (&*p1.spec.cast::<CSiftAggSpec>()).is_table;
                    if !is_table {
                        let ix = p2[3] as usize as *mut u8;
                        attno = if !ix.is_null() {
                            let ncols = ((join_host::structs::tail::index(ix.cast())?[2] >> 16)
                                & 0xffff) as i32;
                            if attno <= ncols {
                                join_host::structs::tail::index_size(ix.cast(), (attno - 1) as u64)?
                                    [2] as i64 as i32
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                    }
                    if attno > 0 {
                        let fact = (&*m.sh.cast::<CSiftAggJoinShape>()).fact;
                        let frelid = join_host::structs::relation(fact.cast())?[0] >> 32;
                        return join_host::complex::ast_copy_3(
                            (node as usize as *mut u8).cast(),
                            frelid,
                            frelid,
                            attno as u64,
                            attno as u64,
                        )
                        .map(|out| (out[0]) as usize as u64);
                    }
                }
            }
            return pg_copy_object((node as usize as *mut u8).cast());
        }
        join_host::mutate(node, ctx.cast(), 0, &[]).map(|out| out[0])
    }
}
fn virtual_expr_may_raise_after(
    root: u64,
    expr: *mut u8,
    quals: *mut u8,
) -> Result<bool, SiftError> {
    if expr.is_null() {
        return Ok(false);
    }
    Ok(if root != 0 {
        join_host::ext::planned_virtual_expr_may_raise_after(
            (root as usize as *mut u8).cast(),
            expr.cast(),
            quals.cast(),
        )? != 0
    } else {
        join_host::ext::node_may_raise(expr.cast())? != 0
    })
}
fn pre_derive_raises(p: *mut u8, sh: *mut u8, quals: *mut u8) -> Result<bool, SiftError> {
    unsafe {
        let p0 = join_host::structs::tail::aggregate_plan(p.cast())?;
        let p1 = join_host::structs::tail::element_plan(p.cast());
        let p3 = join_host::structs::tail::aggregate_flags(p.cast())?;
        if ((p3[0] >> 1) & 1) != 0 {
            return Ok(true);
        }
        let sp = &*p1.spec.cast::<CSiftAggSpec>();
        let nd = (sp.nderive as usize).min(sp.derive.len());
        for k in 0..nd {
            let dk = sp.derive[k].kind;
            if dk == SVD_ARITH || dk == SVD_NUM_EXPR {
                return Ok(true);
            }
            if dk == SVD_PG_EXPR {
                let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
                join_host::ext::tail::pgexpr_item(
                    p1.spec,
                    (&raw const sp.derive[k]).cast_mut().cast(),
                    (&raw mut it).cast(),
                )?;
                let mut expr = it.expr;
                if !quals.is_null() && !sh.is_null() {
                    let mut map = PgExprFactMap {
                        hdr: ExprCbHeader {
                            step: cb_mutate_pgexpr_fact_var,
                        },
                        p: p.cast(),
                        sh: sh.cast(),
                        it: &raw const it,
                    };
                    expr = (cb_mutate_pgexpr_fact_var(
                        (&raw mut map).cast::<c_void>().cast(),
                        u64_p(expr),
                    )? as usize as *mut u8)
                        .cast();
                }
                if virtual_expr_may_raise_after(p0[0], expr.cast(), quals)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub(crate) fn handle_ro_ext(
    op: u32,
    a: *mut u8,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    unsafe {
        let mut out = [0u64; 4];
        match op {
            240 => {
                let mp = join_host::structs::tail::memo_path(a.cast())?;
                out[0] = mp[0];
                out[1] = mp[2];
            }
            241 => {
                let (r0, r2) = (
                    join_host::structs::relation(a.cast())?,
                    join_host::structs::relation_paths(a.cast())?,
                );
                out = [r2[0], r2[1], (r0[0] >> 19) & 1, 0];
            }
            242 => {
                if c == 0 {
                    let rc = join_host::structs::case_when(ptr::null_mut(), a.cast())?;
                    out[0] = rc[2];
                    out[1] = rc[3];
                } else {
                    out[0] = u64::from(pairs::rel_index_key(&HOST, u64_p(a), b, in_u64[0])?);
                }
            }
            243 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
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
                        && common::dim_rel_ok(
                            &HOST,
                            p0[0],
                            u64_p(sh.dim[d].rel),
                            (sh.nd as u64) as i32,
                        )?;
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
                let pks3 = join_host::structs::planner_keys(a.cast())?;
                let qpk = join_host::structs::planner_params(a.cast())?[0];
                if c == 0 {
                    let spk = join_host::structs::tail::path_keys((b as usize as *mut u8).cast())?
                        [3] as usize as *mut u8;
                    let ec = if !spk.is_null() {
                        join_host::pathkey_pk_eclass(list_nth(spk.cast(), 0)?.cast())?
                    } else {
                        ptr::null_mut::<c_void>().cast()
                    };
                    out[0] = u64::from(
                        !ec.is_null()
                            && !pk_ec_in(pks3[0], ec.cast())?
                            && !pk_ec_in(pks3[1], ec.cast())?
                            && !pk_ec_in(pks3[2], ec.cast())?
                            && !pk_ec_in(pks3[3], ec.cast())?
                            && !pk_ec_in(qpk, ec.cast())?,
                    );
                } else {
                    let s = in_u64[0] as usize as *mut u8;
                    let q = in_u64[1] as usize as *mut u8;
                    let unused = c == 2;
                    let s_pk = join_host::structs::tail::path_keys(s.cast())?[3];
                    let q_pk =
                        join_host::structs::tail::path_keys(q.cast())?[3] as usize as *mut u8;
                    let same_or_better = join_host::pathkeys_contained(s_pk, q_pk.cast())? != 0;
                    let s1 = join_host::structs::tail::path_costs(s.cast())?;
                    let q1 = join_host::structs::tail::path_costs(q.cast())?;
                    let sc = f64::from_bits(s1[2]);
                    let qc = f64::from_bits(q1[2]);
                    let gucs = pg_cost_gucs()?;
                    let d_cmp = join_host::structs::tail::disabled(q.cast(), s.cast())?;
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
                    let q0 = join_host::complex::tail::path_info(q.cast())?;
                    let s0 = join_host::complex::tail::path_info(s.cast())?;
                    let o0 = join_host::structs::relation((b as usize as *mut u8).cast())?;
                    let par_ok = ((q0[0] >> 11) & 1) != 0
                        || ((s0[0] >> 11) & 1) == 0
                        || ((o0[0] >> 19) & 1) == 0;
                    let mut order_ok = unused || same_or_better;
                    if !order_ok && matches!(o0[0] & 0xff, 4 | 5) {
                        let par_r = join_host::structs::planner(a.cast())?[1] as usize as *mut u8;
                        let par_ok_lim = par_r.is_null() || {
                            let pp = join_host::structs::planner(par_r.cast())?[0];
                            join_host::structs::query_limits(pp)?[1] == 0
                                && f64::from_bits(
                                    join_host::structs::planner_costs(par_r.cast())?[0],
                                ) <= 0.0
                        };
                        if par_ok_lim {
                            let sp = join_host::sort_path(
                                a.cast(),
                                (b as usize as *mut u8).cast(),
                                q.cast(),
                                (s_pk as usize as *mut u8).cast(),
                            )?;
                            if (join_host::compare_paths(sp, s.cast(), 0, &[])?[0] as i64) < 0 {
                                order_ok = true;
                            }
                        }
                    }
                    if !order_ok {
                        order_ok = (pks3[0] == 0
                            || join_host::pathkeys_contained(pks3[0], q_pk.cast())? != 0)
                            && (pks3[1] == 0
                                || join_host::pathkeys_contained(pks3[1], q_pk.cast())? != 0)
                            && (pks3[2] == 0
                                || join_host::pathkeys_contained(pks3[2], q_pk.cast())? != 0)
                            && (pks3[3] == 0
                                || join_host::pathkeys_contained(pks3[3], q_pk.cast())? != 0)
                            && (qpk == 0 || join_host::pathkeys_contained(qpk, q_pk.cast())? != 0);
                    }
                    out[0] = u64::from(cost_beats && not_more_dis && par_ok && order_ok);
                }
            }
            245 => {
                let r0 = join_host::structs::planner(a.cast())?;
                let pks3 = join_host::structs::planner_keys(a.cast())?;
                let qpk = join_host::structs::planner_params(a.cast())?[0];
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
                    let pk = join_host::structs::tail::path_keys((b as usize as *mut u8).cast())?[3]
                        as usize as *mut u8;
                    let res = join_host::complex::tail::pathkeys_prefix(
                        (pks3[2] as usize as *mut u8).cast(),
                        pk.cast(),
                    )?;
                    out[0] = u64::from(res.0 != 0 || (res.1 as i64) > 0);
                } else {
                    let q2 = join_host::structs::query_limits(r0[0])?;
                    let tf = f64::from_bits(join_host::structs::planner_costs(a.cast())?[0]);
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
                    u64::from(dim_guard::eq_builtin_nonraising(
                        &HOST,
                        u64_p(a),
                        b,
                        in_u64[0],
                    )?)
                } else {
                    u64::from({
                        let dr = (&HOST).bms_read(in_u64[0])?;
                        dim_guard::dim_expr_non_null(&HOST, u64_p(a), b, &dr)?
                    })
                };
            }
            248 => {
                let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                let erelid = join_host::structs::relation(sh.elem.cast())?[0] >> 32;
                let frelid = join_host::structs::relation(sh.fact.cast())?[0] >> 32;
                let fns =
                    join_host::complex::tail::rte_children(a.cast(), erelid)?.2 as usize as *mut u8;
                let nf = list_len(fns.cast())?;
                for i in 0..nf {
                    let rtf = list_nth(fns.cast(), i)?.cast::<c_void>();
                    let expr = join_host::rangetblfunction_funcexpr(rtf.cast())?;
                    let is_fe = pg_node_tag(expr)? == 5;
                    let (kind, arg0) = if is_fe {
                        let fe = join_host::structs::function(expr)?;
                        let kp = jsonb_check::sift_agg_jsonb_srf_want_type(fe[0] as u32);
                        (kp.cast_mut().cast::<c_void>(), fe[3])
                    } else {
                        (ptr::null_mut::<c_void>(), 0)
                    };
                    if join_host::ext::planned_expr_may_raise(a.cast(), expr)? != 0
                        && (kind.is_null()
                            || join_host::ext::jsonb_expr_typeof_checked(
                                a.cast(),
                                sh.fact.cast(),
                                frelid,
                                arg0,
                                kind.cast(),
                            )? == 0)
                    {
                        out[0] = 1;
                        break;
                    }
                }
            }
            249 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let p1 = join_host::structs::tail::element_plan(a.cast());
                    let p3 = join_host::structs::tail::aggregate_flags(a.cast())?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let sp = &*p1.spec.cast::<CSiftAggSpec>();
                    let fact = sh.fact;
                    let fbri = join_host::structs::relation(fact.cast())?[2] as usize as *mut u8;
                    let pe = !sh.sub_qual.is_null()
                        && sift_pg_agg_plan::plan::join::pg::bms_num_members(
                            join_host::structs::restriction_relids(
                                sh.sub_qual.cast_mut().cast(),
                                0,
                            )?[0] as usize
                                as *mut sift_abi::PgBitmapset,
                        )? > 0;
                    let (mut nontest, mut tests, mut guarded) = (false, false, false);
                    let nri = list_len(fbri.cast())?;
                    for i in 0..nri {
                        let ri = list_nth(fbri.cast(), i)?.cast::<c_void>();
                        let r0 = join_host::structs::restriction(ri.cast(), 0)?;
                        guarded |= join_host::ext::guarded_qual(
                            (p0[0] as usize as *mut u8).cast(),
                            fact.cast(),
                            ri.cast(),
                        )? != r0[0];
                        if ((r0[1] >> 3) & 1) != 0 || (pe && ri == sh.sub_qual.cast_mut().cast()) {
                            continue;
                        }
                        if join_host::ext::unnest_test_ri(a.cast(), ri.cast())? != 0 {
                            tests |= join_host::subplans(r0[0])? != 0
                                || join_host::ext::planned_qual_may_raise(
                                    (p0[0] as usize as *mut u8).cast(),
                                    r0[0],
                                )? != 0;
                        } else if join_host::ext::planned_qual_may_raise(
                            (p0[0] as usize as *mut u8).cast(),
                            join_host::ext::strip_safe_json_casts(
                                a.cast(),
                                (r0[0] as usize as *mut u8).cast(),
                            )?,
                        )? != 0
                        {
                            nontest = true;
                        }
                    }
                    if tests && join_host::ext::unnest_tests_exact_safe(a.cast())? != 0 {
                        tests = false;
                    }
                    let iq_safe = sp.indexqual.is_null()
                        || join_host::ext::planned_qual_may_raise(
                            (p0[0] as usize as *mut u8).cast(),
                            join_host::ext::strip_safe_json_casts(a.cast(), sp.indexqual.cast())?,
                        )? == 0;
                    let dns_ok = if p0[3] != 0 {
                        let m = (&*pc_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact;
                        empty_reads::dim_null_skip_supported(&HOST, b, u64::from(m) as u32)?
                    } else {
                        false
                    };
                    out[0] = u64::from(nontest)
                        | (u64::from(tests) << 1)
                        | (u64::from(guarded) << 2)
                        | (u64::from(
                            p0[3] == 0
                                || join_host::ext::unnest_where_order_unsafe(
                                    a.cast(),
                                    fbri.cast(),
                                )? != 0,
                        ) << 3)
                        | (((p3[0] >> 4) & 1) << 4)
                        | (u64::from(iq_safe) << 5)
                        | (u64::from(dns_ok) << 6);
                    out[1] = if !sh.elem.is_null() {
                        join_host::structs::relation(sh.elem.cast())?[1]
                    } else {
                        0
                    };
                } else if c == 1 {
                    out[0] = u64::from(td_order::preserved_exists_reads(
                        &HOST,
                        u64_p(a),
                        b,
                        in_u64[0] != 0,
                    )?);
                } else if c == 2 {
                    let x =
                        join_host::structs::tail::aggregate_plan(a.cast())?[3] as usize as *mut u8;
                    out[0] = (&*x.cast::<CSiftAggExt>()).nmain as u64;
                } else if (3..100).contains(&c) {
                    let x =
                        join_host::structs::tail::aggregate_plan(a.cast())?[3] as usize as *mut u8;
                    out[0] = u64::from((&*x.cast::<CSiftAggExt>()).dim[(c - 3) as usize].mode);
                } else if c < 0 {
                    let d = &(&*pc_u64::<CSiftAggJoinShape>(b)).dim[((-c) - 1) as usize];
                    out[0] = u64::from(dim_guard::shape_dim_provably_non_empty(
                        &HOST,
                        u64_p(a),
                        u64_p(ptr::from_ref(d).cast_mut().cast::<c_void>()),
                    )?);
                } else if c == 100 {
                    let (reads, nr) =
                        exports::join_empty_reads_dims(a, b, in_u64[0] as u32, in_u64[1])?;
                    out[0] = u64::from(reads);
                    out[1] = nr;
                } else if c == 101 {
                    let ov = {
                        let (ok, m) = empty_reads::dim_mask_eval(&HOST, b, in_u64[0], true)?;
                        [u64::from(ok), m as u64]
                    };
                    out[0] = ov[0];
                    out[1] = ov[1];
                    if in_u64[2] == 1 {
                        out[2] = exports::join_first_quals(a, in_u64[1] as usize as *mut u8)?;
                    }
                } else if c == 102 {
                    let fbri = join_host::structs::relation((b as usize as *mut u8).cast())?[2]
                        as usize as *mut u8;
                    let nri = list_len(fbri.cast())?;
                    let mut g = false;
                    for i in 0..nri {
                        let ri = list_nth(fbri.cast(), i)?.cast::<c_void>();
                        let cl = join_host::structs::restriction(ri.cast(), 0)?[0];
                        g |= join_host::ext::guarded_qual(
                            a.cast(),
                            (b as usize as *mut u8).cast(),
                            ri.cast(),
                        )? != cl;
                    }
                    out[0] = u64::from(g);
                } else if c == 103 {
                    out[0] = exports::join_first_quals(a, b as usize as *mut u8)?;
                }
            }
            250 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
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
                            exports::join_first_quals(
                                p0[0] as usize as *mut u8,
                                in_u64[3] as usize as *mut u8,
                            )?
                        });
                    }
                }
            }
            251 => {
                if c >= 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let ov = {
                        let (ok, g, ar) = dim_guard_tree::shape_dim_guards(
                            &HOST,
                            p0[0],
                            p0[2],
                            b,
                            (c as u64) as usize,
                        )?;
                        [u64::from(ok), g as u64, ar as u64]
                    };
                    let xd = &mut (&mut *p_u64::<CSiftAggExt>(p0[3])).dim[c as usize];
                    xd.guard_dims = ov[1] as u32;
                    xd.guard_any_row = ov[2] as u32;
                    out[0] = ov[0];
                } else if c == -1 {
                    out[0] = join_host::ext::tail::join_eclasses_raise(
                        a.cast(),
                        (b as usize as *mut u8).cast(),
                    )?;
                } else if join_host::ext::tail::join_rel_raises(
                    a.cast(),
                    (in_u64[0] as usize as *mut u8).cast(),
                    in_u64[1],
                )? != 0
                {
                    let one = bms_singleton(in_u64[3] as u32)? as usize as *mut u8;
                    let ok = join_host::ext::tail::join_dim_always_read(
                        a.cast(),
                        (b as usize as *mut u8).cast(),
                        one.cast(),
                    )? != 0
                        && join_host::ext::tail::join_path_always_read_first(
                            a.cast(),
                            (in_u64[2] as usize as *mut u8).cast(),
                            one.cast(),
                        )? != 0;
                    out[0] = u64::from(!ok);
                }
            }
            252 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                let sp = &*p1.spec.cast::<CSiftAggSpec>();
                let parse = join_host::structs::planner((b as usize as *mut u8).cast())?[0];
                let tlist = join_host::structs::query_flags(parse)?[2] as usize as *mut u8;
                let having = join_host::structs::query_limits(parse)?[0] as usize as *mut u8;
                let jexpr_r = if p0[3] != 0 {
                    let je = (&*pc_u64::<CSiftAggExt>(p0[3])).jexpr;
                    !je.is_null() && virtual_expr_may_raise_after(b, je.cast(), ptr::null_mut())?
                } else {
                    false
                };
                out[0] = u64::from(
                    spec_gen_raises(sp)?
                        || pre_derive_raises(a, ptr::null_mut(), ptr::null_mut())?
                        || jexpr_r
                        || join_host::ext::planned_expr_may_raise(
                            (b as usize as *mut u8).cast(),
                            sp.filter.cast(),
                        )? != 0
                        || join_host::ext::planned_expr_may_raise(
                            (b as usize as *mut u8).cast(),
                            tlist.cast(),
                        )? != 0
                        || join_host::ext::planned_expr_may_raise(
                            (b as usize as *mut u8).cast(),
                            having.cast(),
                        )? != 0,
                );
            }
            253 => {
                let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                let p1 = join_host::structs::tail::element_plan(a.cast());
                if c == 0 {
                    let sp = &*p1.spec.cast::<CSiftAggSpec>();
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let gen_r = spec_gen_raises(sp)?;
                    let (jexpr_r, xresid_r) = if p0[3] != 0 {
                        let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                        (
                            !x.jexpr.is_null()
                                && virtual_expr_may_raise_after(
                                    p0[0],
                                    x.jexpr.cast(),
                                    ptr::null_mut(),
                                )?,
                            !x.resid.is_null()
                                && virtual_expr_may_raise_after(
                                    p0[0],
                                    x.resid.cast(),
                                    ptr::null_mut(),
                                )?,
                        )
                    } else {
                        (false, false)
                    };
                    let resid_r = join_host::ext::planned_rinfos_may_raise(p0[0], sh.resid.cast())?
                        != 0
                        || xresid_r;
                    let pdr =
                        pre_derive_raises(a, b as usize as *mut u8, in_u64[0] as usize as *mut u8)?;
                    let piped = join_host::ext::aggregate_errors(
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (p0[3] as usize as *mut u8).cast(),
                    )?[2]
                        != 0;
                    let keeps = join_host::ext::piped_keeps_fact(a.cast())? != 0;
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
                    let pq = in_u64[0] as usize as *mut u8;
                    let x = &*pc_u64::<CSiftAggExt>(p0[3]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let mut r = join_host::ext::tail::join_dim_raises(
                        p0[0],
                        (&raw const sh.dim[j]).cast_mut().cast(),
                        pq.cast(),
                    )? != 0
                        || (!x.on[j].is_null()
                            && virtual_expr_may_raise_after(
                                p0[0],
                                x.on[j].cast(),
                                ptr::null_mut(),
                            )?);
                    for k in 0..sh.dim[j].nkeys.max(0) as usize {
                        if r {
                            break;
                        }
                        if x.dim[j].kx[k] > 0
                            && join_host::ext::planned_expr_may_raise_after(
                                (p0[0] as usize as *mut u8).cast(),
                                sh.dim[j].probe[k].cast_mut().cast(),
                                pq.cast(),
                            )? != 0
                        {
                            r = true;
                        }
                    }
                    out[0] = u64::from(r);
                }
            }
            254 => match c {
                0 => out[0] = u64_p((&*a.cast::<CSiftAggJoinShape>()).elem_nest),
                1 => {
                    out[0] = join_host::ext::planned_expr_may_raise_after(
                        a.cast(),
                        (b as usize as *mut u8).cast(),
                        (in_u64[0] as usize as *mut u8).cast(),
                    )?
                }
                2 => {
                    out[0] = join_host::ext::query_expr_may_raise(
                        (join_host::structs::planner(a.cast())?[0] as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                    )?
                }
                3 => {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let pe_unk = (&*pc_u64::<CSiftAggExt>(p0[3])).probe_empty == 4;
                    let mem_r = join_host::ext::tail::join_memoize_params_may_raise(
                        (p0[0] as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                    )? != 0;
                    let td_reord = exports::join_test_dims_reordered(a, b as usize as *mut u8)?;
                    out[0] =
                        u64::from(pe_unk) | (u64::from(mem_r) << 1) | (u64::from(td_reord) << 2);
                }
                4 => {
                    let rel =
                        join_host::structs::tail::aggregate_plan(a.cast())?[1] as usize as *mut u8;
                    let tuples_bits = join_host::structs::relation_size(rel.cast())?[1];
                    join_host::ext::tail::arm_refused_rows(
                        SIFT_AGG_ARM_SINGLE.as_ptr().cast_mut().cast(),
                        tuples_bits,
                    )?;
                    out[0] = join_host::ext::refused_at(a.cast())?;
                }
                _ => out[0] = join_host::ext::refused_at(a.cast())?,
            },
            255 => {
                if c == 0 {
                    let p0 = join_host::structs::tail::aggregate_plan(a.cast())?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let has_pc =
                        ((join_host::structs::planner((p0[0] as usize as *mut u8).cast())?[3]
                            >> 1)
                            & 1)
                            != 0;
                    let fbri = join_host::structs::relation(sh.fact.cast())?[2] as usize as *mut u8;
                    let fr = join_host::ext::planned_rinfos_may_raise(p0[0], fbri.cast())? != 0;
                    let lat_safe =
                        empty_reads::lateral_arm_post_join_safe(&HOST, u64_p(a), p0[0], b)?;
                    out[0] = u64::from(has_pc) | (u64::from(fr) << 1) | (u64::from(lat_safe) << 2);
                    out[1] = if !sh.elem.is_null() {
                        join_host::structs::relation(sh.elem.cast())?[1]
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
                    out[0] = u64::from(empty_reads::probe_key_first(
                        &HOST,
                        u64_p(a),
                        b,
                        (in_u64[0]) as u32,
                        in_u64[1],
                    )?);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
fn spec_gen_raises(sp: &CSiftAggSpec) -> Result<bool, SiftError> {
    Ok(
        join_host::ext::aggregate_errors(sp.gen_written.cast(), ptr::null_mut(), ptr::null_mut())?
            [0]
            != 0
            || join_host::ext::aggregate_errors(
                sp.genref.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
            )?[0]
                != 0,
    )
}
