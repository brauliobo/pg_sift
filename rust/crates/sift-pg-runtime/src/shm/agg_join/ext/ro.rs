//! Extension callbacks for `agg_plan_join_raise_order.c` (240..255).

use core::ffi::c_void;

use sift_host::SiftError;

use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggExt, CSiftAggSpec};
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinShape;
use sift_pg_agg_plan::plan::join::pg::ExprCbHeader;
use sift_pg_agg_plan::plan::join::pg::OID_JSONB;
use sift_pg_agg_plan::plan::join::pg::SIFT_AGG_ARM_SINGLE;
use sift_pg_agg_plan::plan::join::pg::SIFT_AGG_PGX_RELID;
use sift_pg_agg_plan::plan::join::pg::SIFT_AGG_REFUSE_JOIN;
use sift_pg_agg_plan::plan::join::pg::SVD_ARITH;
use sift_pg_agg_plan::plan::join::pg::SVD_NUM_EXPR;
use sift_pg_agg_plan::plan::join::pg::SVD_PG_EXPR;
use sift_pg_agg_plan::plan::join::pg::bms_singleton;
use sift_pg_agg_plan::plan::join::pg::jpg;
use sift_pg_agg_plan::plan::join::pg::jpg_in;
use sift_pg_agg_plan::plan::join::pg::jpg4;
use sift_pg_agg_plan::plan::join::pg::list_len;
use sift_pg_agg_plan::plan::join::pg::list_nth;
use sift_pg_agg_plan::plan::join::pg::p_u64;
use sift_pg_agg_plan::plan::join::pg::pc_u64;
use sift_pg_agg_plan::plan::join::pg::pg_copy_object;
use sift_pg_agg_plan::plan::join::pg::pg_cost_gucs;
use sift_pg_agg_plan::plan::join::pg::pg_node_tag;
use sift_pg_agg_plan::plan::join::pg::pg_var_info;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::u64_pm;
use sift_pg_f2_agg::map::kmap::CSiftAggPgItem;

use crate::shm::agg_join::call_join;
use crate::shm::agg_join::exports;
use crate::shm::agg_join::run_join;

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
        if jpg(22, list_nth(pks, i)?, 0, 2)? == ec {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn cb_mutate_pgexpr_fact_var(ctx: *mut c_void, node: u64) -> Result<u64, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if node == 0 {
            return Ok(0);
        }
        let m = &*ctx.cast::<PgExprFactMap>();
        if pg_node_tag(node)? == 1 {
            let (varno, varattno, _, varlevelsup, _, _, _) = pg_var_info(node)?;
            let k = i32::from(varattno) - 1;
            let it = &*m.it;
            if varno == SIFT_AGG_PGX_RELID && varlevelsup == 0 && k >= 0 && k < it.nin {
                let col = &it.col[k as usize];
                let mut attno = i32::from(col.attno);
                if col.src == 0 && col.jleaf == 0 && col.jmember == 0 && attno > 0 {
                    let p1 = jpg4(90, m.p, 0, 0, &[])?;
                    let p2 = jpg4(91, m.p, 0, 0, &[])?;
                    let is_table = (&*pc_u64::<CSiftAggSpec>(p1[0])).is_table;
                    if !is_table {
                        let ix = p2[3];
                        attno = if ix != 0 {
                            let ncols = ((jpg4(63, ix, 0, 0, &[])?[2] >> 16) & 0xffff) as i32;
                            if attno <= ncols {
                                jpg4(64, ix, (attno - 1) as u64, 0, &[])?[2] as i64 as i32
                            } else {
                                0
                            }
                        } else {
                            0
                        };
                    }
                    if attno > 0 {
                        let fact = u64_pm((&*pc_u64::<CSiftAggJoinShape>(m.sh)).fact);
                        let frelid = jpg4(58, fact, 0, 0, &[])?[0] >> 32;
                        return jpg_in(501, node, frelid, 3, &[frelid, attno as u64, attno as u64]);
                    }
                }
            }
            return pg_copy_object(node);
        }
        jpg(17, node, ctx as usize as u64, 0)
    }
}

fn virtual_expr_may_raise_after(root: u64, expr: u64, quals: u64) -> Result<bool, SiftError> {
    if expr == 0 {
        return Ok(false);
    }
    Ok(if root != 0 {
        jpg_in(120, root, expr, 4, &[quals])? != 0
    } else {
        jpg(121, expr, 0, 0)? != 0
    })
}

fn pre_derive_raises(p: u64, sh: u64, quals: u64) -> Result<bool, SiftError> {
    let p0 = jpg4(89, p, 0, 0, &[])?;
    let p1 = jpg4(90, p, 0, 0, &[])?;
    let p3 = jpg4(92, p, 0, 0, &[])?;
    if ((p3[0] >> 1) & 1) != 0 {
        return Ok(true);
    }
    // SAFETY: `p1[0]` is `&p->spec`.
    let sp = unsafe { &*pc_u64::<CSiftAggSpec>(p1[0]) };
    let nd = (sp.nderive as usize).min(sp.derive.len());
    for k in 0..nd {
        let dk = sp.derive[k].kind;
        if dk == SVD_ARITH || dk == SVD_NUM_EXPR {
            return Ok(true);
        }
        if dk == SVD_PG_EXPR {
            // SAFETY: zero-initialized `CSiftAggPgItem` is valid.
            let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
            jpg_in(146, p1[0], u64_p(&sp.derive[k]), 0, &[u64_pm(&mut it)])?;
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

pub(crate) fn handle_ro_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            240 => {
                let mp = jpg4(72, a, 0, 0, &[])?;
                out[0] = mp[0];
                out[1] = mp[2];
            }
            241 => {
                let (r0, r2) = (jpg4(58, a, 0, 0, &[])?, jpg4(60, a, 0, 0, &[])?);
                out = [r2[0], r2[1], (r0[0] >> 19) & 1, 0];
            }
            242 => {
                if c == 0 {
                    let rc = jpg4(37, 0, a, 0, &[])?;
                    out[0] = rc[2];
                    out[1] = rc[3];
                } else {
                    out[0] = call_join(70, &[a, b, in_u64[0]])?;
                }
            }
            243 => {
                let p0 = jpg4(89, a, 0, 0, &[])?;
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
                let pks3 = jpg4(55, a, 0, 0, &[])?;
                let qpk = jpg4(56, a, 0, 0, &[])?[0];
                if c == 0 {
                    let spk = jpg4(68, b, 0, 0, &[])?[3];
                    let ec = if spk != 0 {
                        jpg(22, list_nth(spk, 0)?, 0, 2)?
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
                    let s_pk = jpg4(68, s, 0, 0, &[])?[3];
                    let q_pk = jpg4(68, q, 0, 0, &[])?[3];
                    let same_or_better = jpg(22, s_pk, q_pk, 3)? != 0;
                    let s1 = jpg4(67, s, 0, 0, &[])?;
                    let q1 = jpg4(67, q, 0, 0, &[])?;
                    let sc = f64::from_bits(s1[2]);
                    let qc = f64::from_bits(q1[2]);
                    let gucs = pg_cost_gucs()?;
                    let d_cmp = jpg4(76, q, s, 0, &[])?;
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
                    let q0 = jpg4(504, q, 0, 3, &[])?;
                    let s0 = jpg4(504, s, 0, 3, &[])?;
                    let o0 = jpg4(58, b, 0, 0, &[])?;
                    let par_ok = ((q0[0] >> 11) & 1) != 0
                        || ((s0[0] >> 11) & 1) == 0
                        || ((o0[0] >> 19) & 1) == 0;
                    let mut order_ok = unused || same_or_better;
                    if !order_ok && matches!(o0[0] & 0xff, 4 | 5) {
                        // IS_UPPER_REL(o): check parent_root limit/fraction & sort path cost
                        let par_r = jpg4(52, a, 0, 0, &[])?[1];
                        let par_ok_lim = par_r == 0 || {
                            let pp = jpg4(52, par_r, 0, 0, &[])?[0];
                            jpg4(44, pp, 0, 0, &[])?[1] == 0
                                && f64::from_bits(jpg4(54, par_r, 0, 0, &[])?[0]) <= 0.0
                        };
                        if par_ok_lim {
                            let sp = jpg_in(25, a, b, 0, &[q, s_pk])?;
                            if (jpg(23, sp, s, 0)? as i64) < 0 {
                                order_ok = true;
                            }
                        }
                    }
                    if !order_ok {
                        order_ok = (pks3[0] == 0 || jpg(22, pks3[0], q_pk, 3)? != 0)
                            && (pks3[1] == 0 || jpg(22, pks3[1], q_pk, 3)? != 0)
                            && (pks3[2] == 0 || jpg(22, pks3[2], q_pk, 3)? != 0)
                            && (pks3[3] == 0 || jpg(22, pks3[3], q_pk, 3)? != 0)
                            && (qpk == 0 || jpg(22, qpk, q_pk, 3)? != 0);
                    }
                    out[0] = u64::from(cost_beats && not_more_dis && par_ok && order_ok);
                }
            }
            245 => {
                let r0 = jpg4(52, a, 0, 0, &[])?;
                let pks3 = jpg4(55, a, 0, 0, &[])?;
                let qpk = jpg4(56, a, 0, 0, &[])?[0];
                if c == 0 {
                    let q1 = jpg4(43, r0[0], 0, 0, &[])?;
                    out[0] = u64::from(
                        q1[0] != 0
                            && pks3[2] != 0
                            && pks3[0] == 0
                            && pks3[1] == 0
                            && pks3[3] == 0
                            && r0[1] == 0,
                    );
                } else if c == 1 {
                    let pk = jpg4(68, b, 0, 0, &[])?[3];
                    let res = jpg4(505, pks3[2], pk, 1, &[])?;
                    out[0] = u64::from(res[0] != 0 || (res[1] as i64) > 0);
                } else {
                    let q2 = jpg4(44, r0[0], 0, 0, &[])?;
                    let tf = f64::from_bits(jpg4(54, a, 0, 0, &[])?[0]);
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
                let erelid = jpg4(58, u64_pm(sh.elem), 0, 0, &[])?[0] >> 32;
                let frelid = jpg4(58, u64_pm(sh.fact), 0, 0, &[])?[0] >> 32;
                let fns = jpg4(504, a, erelid, 1, &[0])?[2];
                let nf = list_len(fns)?;
                for i in 0..nf {
                    let rtf = list_nth(fns, i)?;
                    let expr = jpg(19, rtf, 0, 2)?;
                    let is_fe = pg_node_tag(expr)? == 5;
                    let (kind, arg0) = if is_fe {
                        let fe = jpg4(34, expr, 0, 0, &[])?;
                        let kp =
                            sift_pg_agg_plan::plan::expr::jsonb_check::sift_agg_jsonb_srf_want_type(
                                fe[0] as u32,
                            );
                        (u64_p(kp), fe[3])
                    } else {
                        (0, 0)
                    };
                    if jpg(120, a, expr, 1)? != 0
                        && (kind == 0
                            || jpg_in(134, a, u64_pm(sh.fact), 8, &[frelid, arg0, kind])? == 0)
                    {
                        out[0] = 1;
                        break;
                    }
                }
            }
            249 => {
                if c == 0 {
                    let p0 = jpg4(89, a, 0, 0, &[])?;
                    let p1 = jpg4(90, a, 0, 0, &[])?;
                    let p3 = jpg4(92, a, 0, 0, &[])?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                    let fact = u64_pm(sh.fact);
                    let fbri = jpg4(58, fact, 0, 0, &[])?[2];
                    let pe = !sh.sub_qual.is_null()
                        && jpg(6, jpg4(49, u64_p(sh.sub_qual), 0, 0, &[])?[0], 0, 4)? > 0;
                    let (mut nontest, mut tests, mut guarded) = (false, false, false);
                    let nri = list_len(fbri)?;
                    for i in 0..nri {
                        let ri = list_nth(fbri, i)?;
                        let r0 = jpg4(48, ri, 0, 0, &[])?;
                        guarded |= jpg_in(134, p0[0], fact, 2, &[ri])? != r0[0];
                        if ((r0[1] >> 3) & 1) != 0 || (pe && ri == u64_p(sh.sub_qual)) {
                            continue;
                        }
                        if jpg(137, a, ri, 1)? != 0 {
                            tests |= jpg(12, r0[0], 0, 4)? != 0 || jpg(120, p0[0], r0[0], 0)? != 0;
                        } else if jpg(120, p0[0], jpg(134, a, r0[0], 3)?, 0)? != 0 {
                            nontest = true;
                        }
                    }
                    if tests && jpg(137, a, 0, 2)? != 0 {
                        tests = false;
                    }
                    let iq_safe = sp.indexqual.is_null()
                        || jpg(120, p0[0], jpg(134, a, u64_pm(sp.indexqual), 3)?, 0)? == 0;
                    let dns_ok = if p0[3] != 0 {
                        let m = (&*pc_u64::<CSiftAggExt>(p0[3])).dim_null_skips_fact;
                        call_join(137, &[b, u64::from(m)])? != 0
                    } else {
                        false
                    };
                    out[0] = u64::from(nontest)
                        | (u64::from(tests) << 1)
                        | (u64::from(guarded) << 2)
                        | (u64::from(p0[3] == 0 || jpg(137, a, fbri, 3)? != 0) << 3)
                        | (((p3[0] >> 4) & 1) << 4)
                        | (u64::from(iq_safe) << 5)
                        | (u64::from(dns_ok) << 6);
                    out[1] = if !sh.elem.is_null() {
                        jpg4(58, u64_pm(sh.elem), 0, 0, &[])?[1]
                    } else {
                        0
                    };
                } else if c == 1 {
                    out[0] = call_join(91, &[a, b, u64::from(in_u64[0] != 0)])?;
                } else if c == 2 {
                    let x = jpg4(89, a, 0, 0, &[])?[3];
                    out[0] = (&*pc_u64::<CSiftAggExt>(x)).nmain as u64;
                } else if (3..100).contains(&c) {
                    let x = jpg4(89, a, 0, 0, &[])?[3];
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
                    let fbri = jpg4(58, b, 0, 0, &[])?[2];
                    let nri = list_len(fbri)?;
                    let mut g = false;
                    for i in 0..nri {
                        let ri = list_nth(fbri, i)?;
                        let cl = jpg4(48, ri, 0, 0, &[])?[0];
                        g |= jpg_in(134, a, b, 2, &[ri])? != cl;
                    }
                    out[0] = u64::from(g);
                } else if c == 103 {
                    out[0] = exports::join_first_quals(a, b)?;
                }
            }
            250 => {
                let p0 = jpg4(89, a, 0, 0, &[])?;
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
                    let p0 = jpg4(89, a, 0, 0, &[])?;
                    let mut ov = [0u64; 3];
                    run_join(128, &[p0[0], p0[2], b, c as u64], &mut ov)?;
                    let xd = &mut (&mut *p_u64::<CSiftAggExt>(p0[3])).dim[c as usize];
                    xd.guard_dims = ov[1] as u32;
                    xd.guard_any_row = ov[2] as u32;
                    out[0] = ov[0];
                } else if c == -1 {
                    out[0] = jpg(156, a, b, 1)?;
                } else if jpg_in(156, a, in_u64[0], 5, &[in_u64[1]])? != 0 {
                    let one = bms_singleton(in_u64[3] as u32)?;
                    let ok = jpg_in(156, a, b, 7, &[one])? != 0
                        && jpg_in(156, a, in_u64[2], 6, &[one, 0])? != 0;
                    out[0] = u64::from(!ok);
                }
            }
            252 => {
                let p0 = jpg4(89, a, 0, 0, &[])?;
                let p1 = jpg4(90, a, 0, 0, &[])?;
                let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                let parse = jpg4(52, b, 0, 0, &[])?[0];
                let tlist = jpg4(42, parse, 0, 0, &[])?[2];
                let having = jpg4(44, parse, 0, 0, &[])?[0];
                let jexpr_r = if p0[3] != 0 {
                    let je = u64_pm((&*pc_u64::<CSiftAggExt>(p0[3])).jexpr);
                    je != 0 && virtual_expr_may_raise_after(b, je, 0)?
                } else {
                    false
                };
                out[0] = u64::from(
                    jpg4(126, u64_pm(sp.gen_written), 0, 0, &[])?[0] != 0
                        || jpg4(126, u64_pm(sp.genref), 0, 0, &[])?[0] != 0
                        || pre_derive_raises(a, 0, 0)?
                        || jexpr_r
                        || jpg(120, b, u64_pm(sp.filter), 1)? != 0
                        || jpg(120, b, tlist, 1)? != 0
                        || jpg(120, b, having, 1)? != 0,
                );
            }
            253 => {
                let p0 = jpg4(89, a, 0, 0, &[])?;
                let p1 = jpg4(90, a, 0, 0, &[])?;
                if c == 0 {
                    let sp = &*pc_u64::<CSiftAggSpec>(p1[0]);
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let gen_r = jpg4(126, u64_pm(sp.gen_written), 0, 0, &[])?[0] != 0
                        || jpg4(126, u64_pm(sp.genref), 0, 0, &[])?[0] != 0;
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
                    let resid_r = jpg(120, p0[0], u64_pm(sh.resid), 2)? != 0 || xresid_r;
                    let pdr = pre_derive_raises(a, b, in_u64[0])?;
                    let piped = jpg4(126, 0, 0, p0[3], &[])?[2] != 0;
                    let keeps = jpg(123, a, 0, 4)? != 0;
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
                    let mut r = jpg_in(156, p0[0], u64_p(&sh.dim[j]), 3, &[pq])? != 0
                        || (!x.on[j].is_null()
                            && virtual_expr_may_raise_after(p0[0], u64_pm(x.on[j]), 0)?);
                    for k in 0..sh.dim[j].nkeys.max(0) as usize {
                        if r {
                            break;
                        }
                        if x.dim[j].kx[k] > 0
                            && jpg_in(120, p0[0], u64_p(sh.dim[j].probe[k]), 3, &[pq])? != 0
                        {
                            r = true;
                        }
                    }
                    out[0] = u64::from(r);
                }
            }
            254 => match c {
                0 => out[0] = u64_pm((&*pc_u64::<CSiftAggJoinShape>(a)).elem_nest),
                1 => out[0] = jpg_in(120, a, b, 3, &[in_u64[0]])?,
                2 => out[0] = jpg(122, jpg4(52, a, 0, 0, &[])?[0], b, 3)?,
                3 => {
                    let p0 = jpg4(89, a, 0, 0, &[])?;
                    let pe_unk = (&*pc_u64::<CSiftAggExt>(p0[3])).probe_empty == 4;
                    let mem_r = jpg(156, p0[0], b, 4)? != 0;
                    let td_reord = exports::join_test_dims_reordered(a, b)?;
                    out[0] =
                        u64::from(pe_unk) | (u64::from(mem_r) << 1) | (u64::from(td_reord) << 2);
                }
                4 => {
                    let rel = jpg4(89, a, 0, 0, &[])?[1];
                    let tuples_bits = jpg4(59, rel, 0, 0, &[])?[1];
                    jpg_in(
                        146,
                        u64_p(SIFT_AGG_ARM_SINGLE.as_ptr()),
                        u64::from(SIFT_AGG_REFUSE_JOIN),
                        4,
                        &[0, tuples_bits],
                    )?;
                    out[0] = jpg_in(122, a, u64::from(SIFT_AGG_REFUSE_JOIN), 8, &[0])?;
                }
                _ => out[0] = jpg_in(122, a, u64::from(SIFT_AGG_REFUSE_JOIN), 8, &[0])?,
            },
            255 => {
                if c == 0 {
                    let p0 = jpg4(89, a, 0, 0, &[])?;
                    let sh = &*pc_u64::<CSiftAggJoinShape>(b);
                    let has_pc = ((jpg4(52, p0[0], 0, 0, &[])?[3] >> 1) & 1) != 0;
                    let fbri = jpg4(58, u64_pm(sh.fact), 0, 0, &[])?[2];
                    let fr = jpg(120, p0[0], fbri, 2)? != 0;
                    let lat_safe = call_join(134, &[a, p0[0], b])? != 0;
                    out[0] = u64::from(has_pc) | (u64::from(fr) << 1) | (u64::from(lat_safe) << 2);
                    out[1] = if !sh.elem.is_null() {
                        jpg4(58, u64_pm(sh.elem), 0, 0, &[])?[1]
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
