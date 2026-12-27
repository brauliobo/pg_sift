//! Extension callbacks for `agg_plan_join_dim_guard.c` (280..288) and
//! `agg_plan_join_raise_order.c` (240..255).

use core::ffi::c_void;

use sift_cost::dim_guard::{
    GuardPathNode, classify_bound_strat, const_range_non_empty, dim_expr_func_non_null_kind,
    eq_builtin_oids_ok, eval_dim_guards, guard_effective_fraction, guard_keep_sorted,
    is_date_ts_cast_func, nest_bounds_non_empty, range_ctor_of, strict_clauses_cover,
    values_query_header_ok,
};
use sift_host::SiftError;

use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinDim;
use sift_pg_agg_plan::plan::join::pg::CSiftAggGuardDim;
use sift_pg_agg_plan::plan::join::pg::ExprCbHeader;
use sift_pg_agg_plan::plan::join::pg::OID_BOOL;
use sift_pg_agg_plan::plan::join::pg::OID_DATERANGE;
use sift_pg_agg_plan::plan::join::pg::OID_INT4;
use sift_pg_agg_plan::plan::join::pg::OID_INT4RANGE;
use sift_pg_agg_plan::plan::join::pg::OID_INT8RANGE;
use sift_pg_agg_plan::plan::join::pg::OID_TSRANGE;
use sift_pg_agg_plan::plan::join::pg::OID_TSTZRANGE;
use sift_pg_agg_plan::plan::join::pg::jpg;
use sift_pg_agg_plan::plan::join::pg::jpg_in;
use sift_pg_agg_plan::plan::join::pg::jpg4;
use sift_pg_agg_plan::plan::join::pg::list_append;
use sift_pg_agg_plan::plan::join::pg::list_len;
use sift_pg_agg_plan::plan::join::pg::list_make_ptrs;
use sift_pg_agg_plan::plan::join::pg::list_nth;
use sift_pg_agg_plan::plan::join::pg::pc_u64;
use sift_pg_agg_plan::plan::join::pg::pg_copy_object;
use sift_pg_agg_plan::plan::join::pg::pg_cost_gucs;
use sift_pg_agg_plan::plan::join::pg::pg_expr_type;
use sift_pg_agg_plan::plan::join::pg::pg_node_tag;
use sift_pg_agg_plan::plan::join::pg::pg_strip_relabel;
use sift_pg_agg_plan::plan::join::pg::pg_var_info;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::u64_pm;

use crate::shm::agg_join::call_join;

#[repr(C)]
struct SubstCx {
    hdr: ExprCbHeader,
    rti: u32,
    queries: *const u64,
    nqueries: usize,
    row: u64,
    ok: bool,
}

pub fn cb_mutate_subst_vars(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut SubstCx`.
    let cx = unsafe { &mut *ctx.cast::<SubstCx>() };
    if n == 0 || !cx.ok {
        return Ok(0);
    }
    let tag = pg_node_tag(n)?;
    if matches!(tag, 33 | 11 | 8 | 3) {
        cx.ok = false;
        return Ok(0);
    }
    if tag == 1 {
        let (varno, mut attno, _, varlevelsup, _, _, _) = pg_var_info(n)?;
        let mut val = 0u64;
        if varno == cx.rti && varlevelsup == 0 {
            for &q in unsafe { sift_pg_base::guard::opt_slice(cx.queries, cx.nqueries) } {
                let tlist = jpg4(42, q, 0, 0, &[])?[2];
                let te = jpg(19, tlist, attno as u64, 0)?;
                if te == 0 {
                    attno = 0;
                    break;
                }
                let ti = jpg4(40, te, 0, 0, &[])?;
                if ti[2] != 0 {
                    attno = 0;
                    break;
                }
                if pg_node_tag(ti[0])? != 1 {
                    val = ti[0];
                    break;
                }
                attno = pg_var_info(ti[0])?.1;
            }
            if val == 0 && attno >= 1 && (attno as usize) <= list_len(cx.row)? {
                val = list_nth(cx.row, (attno - 1) as usize)?;
            }
        }
        if val == 0 {
            cx.ok = false;
            return Ok(0);
        }
        return pg_copy_object(val);
    }
    jpg(17, n, u64_pm(cx), 0)
}

fn fold_row(tmpl: &SubstCx, expr: u64) -> Result<u64, SiftError> {
    let mut cx = SubstCx {
        hdr: ExprCbHeader { kind: 3 },
        rti: tmpl.rti,
        queries: tmpl.queries,
        nqueries: tmpl.nqueries,
        row: tmpl.row,
        ok: true,
    };
    let sub = cb_mutate_subst_vars((&raw mut cx).cast::<c_void>(), expr)?;
    if !cx.ok || sub == 0 || jpg(12, sub, 0, 3)? != 0 || jpg(12, sub, 0, 2)? != 0 {
        return Ok(0);
    }
    let f = jpg4(507, sub, 0, 4, &[])?;
    if f[0] == 0 || pg_node_tag(f[1])? != 2 {
        return Ok(0);
    }
    let ci = jpg4(32, f[1], 0, 0, &[])?;
    if (ci[0] >> 32) != 0 {
        return Ok(0);
    }
    Ok(f[1])
}

fn const_range_ok(cv: u64) -> Result<bool, SiftError> {
    if cv == 0 {
        return Ok(false);
    }
    let ci = jpg4(32, cv, 0, 0, &[])?;
    let ct = ci[0] as u32;
    if (ci[0] >> 32) != 0 || jpg(18, u64::from(ct), 0, 2)? == 0 {
        return Ok(false);
    }
    if !matches!(
        ct,
        OID_TSRANGE | OID_TSTZRANGE | OID_DATERANGE | OID_INT4RANGE | OID_INT8RANGE
    ) {
        return Ok(jpg(18, ci[1], 0, 3)? == 0);
    }
    let d = jpg4(503, u64::from(ct), ci[1], 5, &[])?;
    let fl = d[0];
    Ok(const_range_non_empty(
        ct,
        (fl & 1) != 0,
        (fl & 2) != 0,
        (fl & 4) != 0,
        d[1] as i64,
        (fl & 8) != 0,
        (fl & 16) != 0,
        d[2] as i64,
    ))
}

pub(crate) fn handle_dg_ext(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        match op {
            280 => {
                if c == 0 {
                    let parse = jpg4(52, a, 0, 0, &[])?[0];
                    let q2 = jpg4(44, parse, 0, 0, &[])?;
                    let tf = f64::from_bits(jpg4(54, a, 0, 0, &[])?[0]);
                    let gucs = pg_cost_gucs()?;
                    out[0] = jpg4(60, b, 0, 0, &[])?[0];
                    out[1] = u64::from(q2[1] != 0 || tf > 0.0);
                    out[2] = u64::from(gucs.enable_sort);
                } else if c == 1 {
                    out[0] = jpg(23, a, b, 1)?;
                } else if c == 2 {
                    out[0] = jpg(505, a, b, 3)?;
                } else if c == 3 {
                    let sc = f64::from_bits(in_u64[0]);
                    let ptot = f64::from_bits(jpg4(67, a, 0, 0, &[])?[2]);
                    let d = jpg4(76, a, b, 0, &[])?;
                    out[0] = u64::from(guard_keep_sorted(d[0] != 0, d[1] != 0, ptot, sc));
                } else if c == 4 {
                    let tf = f64::from_bits(jpg4(54, a, 0, 0, &[])?[0]);
                    let rows = f64::from_bits(jpg4(67, b, 0, 0, &[])?[0]);
                    out[0] = guard_effective_fraction(tf, rows).to_bits();
                } else {
                    out[0] = jpg_in(23, a, b, 2, &[in_u64[0]])?;
                }
            }
            281 => {
                if b == 0 {
                    out[0] = u64::from((jpg4(32, a, 0, 0, &[])?[0] >> 32) == 0);
                } else {
                    let f = jpg4(507, a, 0, 4, &[])?;
                    out[0] = u64::from(
                        f[0] != 0
                            && pg_node_tag(f[1])? == 2
                            && (jpg4(32, f[1], 0, 0, &[])?[0] >> 32) == 0,
                    );
                }
            }
            282 => {
                if c < 0 {
                    let rti = ((-c) - 1) as u32;
                    let rel = jpg4(57, a, u64::from(rti), 0, &[])?[0];
                    if rel == 0 || jpg4(58, rel, 0, 0, &[])?[2] != 0 {
                        return Ok(out);
                    }
                    let rte0 = jpg4(504, a, u64::from(rti), 0, &[0])?;
                    let rte1 = jpg4(504, a, u64::from(rti), 1, &[0])?;
                    let rk = (rte0[0] & 0xff) as u32;
                    if rk == 5 {
                        out[0] = 1;
                        out[1] = rte1[1];
                    } else if rk == 1 {
                        let subroot = jpg4(61, rel, 0, 0, &[])?[0];
                        out[0] = 2;
                        out[1] = if subroot != 0 {
                            jpg4(52, subroot, 0, 0, &[])?[0]
                        } else {
                            rte1[0]
                        };
                    } else if rk == 6 && ((rte0[0] >> 10) & 1) == 0 {
                        let mut cr = a;
                        for _ in 0..rte0[2] {
                            if cr == 0 {
                                break;
                            }
                            cr = jpg4(52, cr, 0, 0, &[])?[1];
                        }
                        if cr != 0 {
                            let ctes = jpg4(45, jpg4(52, cr, 0, 0, &[])?[0], 0, 0, &[])?[0];
                            let n = list_len(ctes)?;
                            for i in 0..n {
                                let cte = list_nth(ctes, i)?;
                                let ci = jpg4(47, cte, rte1[3], 0, &[])?;
                                if ci[1] != 0 && pg_node_tag(ci[0])? == 33 {
                                    out[0] = 2;
                                    out[1] = ci[0];
                                    break;
                                }
                            }
                        }
                    }
                } else if b == 0 {
                    let bad = if a == 0 {
                        1u32
                    } else {
                        let q0 = jpg4(42, a, 0, 0, &[])?;
                        let q1 = jpg4(43, a, 0, 0, &[])?;
                        let q2 = jpg4(44, a, 0, 0, &[])?;
                        let q3 = jpg4(45, a, 0, 0, &[])?;
                        u32::from(
                            (q0[0] & 0xff) != 1
                                || q2[3] != 0
                                || q2[1] != 0
                                || q2[2] != 0
                                || q2[0] != 0
                                || ((q0[0] >> 8) & 1) != 0
                                || ((q0[0] >> 10) & 1) != 0
                                || q1[1] != 0
                                || q1[2] != 0
                                || ((q0[0] >> 11) & 1) != 0
                                || ((q0[0] >> 14) & 1) != 0
                                || ((q0[0] >> 12) & 1) != 0
                                || q0[3] == 0
                                || q3[2] != 0
                                || list_len(q3[1])? != 1
                                || pg_node_tag(list_nth(q3[1], 0)?)? != 34,
                        )
                    };
                    if values_query_header_ok(c, bad) {
                        let q0 = jpg4(42, a, 0, 0, &[])?;
                        let q3 = jpg4(45, a, 0, 0, &[])?;
                        let rti = jpg(19, list_nth(q3[1], 0)?, 0, 1)?;
                        let vr0 = jpg4(504, q0[1], rti, 0, &[1])?;
                        let vr1 = jpg4(504, q0[1], rti, 1, &[1])?;
                        let ntl = list_len(q0[2])?;
                        let mut tlexprs = 0u64;
                        for i in 0..ntl {
                            let te = list_nth(q0[2], i)?;
                            tlexprs = list_append(tlexprs, jpg4(40, te, 0, 0, &[])?[0])?;
                        }
                        let rk = vr0[0] & 0xff;
                        let bad_rte = (((vr0[0] >> 11) & 1) | ((vr0[0] >> 9) & 1)) != 0;
                        out[0] = 1;
                        out[1] = tlexprs;
                        out[2] = rk | (u64::from(bad_rte) << 8);
                        out[3] = if rk == 1 { vr1[0] } else { vr1[1] };
                    }
                } else if b == 1 {
                    let q0 = jpg4(42, a, 0, 0, &[])?;
                    let mut n = if list_len(q0[2])? == 1 {
                        let te = list_nth(q0[2], 0)?;
                        let ti = jpg4(40, te, 0, 0, &[])?;
                        if ti[2] == 0 {
                            pg_strip_relabel(ti[0])?
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    if n != 0 && pg_node_tag(n)? == 5 {
                        let fe = jpg4(34, n, 0, 0, &[])?;
                        if is_date_ts_cast_func(fe[0] as u32, fe[1] as i32) {
                            n = pg_strip_relabel(fe[3])?;
                        }
                    }
                    out[0] = jpg(140, a, 0, 0)?;
                    out[1] = n;
                } else {
                    let rti = c as u32;
                    let rel = jpg4(57, a, u64::from(rti), 0, &[])?[0];
                    if rel != 0 && jpg4(58, rel, 0, 0, &[])?[2] == 0 {
                        let rte0 = jpg4(504, a, u64::from(rti), 0, &[0])?;
                        let rte1 = jpg4(504, a, u64::from(rti), 1, &[0])?;
                        if (rte0[0] & 0xff) == 3
                            && ((rte0[0] >> 9) & 1) == 0
                            && ((rte0[0] >> 11) & 1) == 0
                            && list_len(rte1[2])? == 1
                        {
                            out[0] = jpg(140, list_nth(rte1[2], 0)?, 0, 1)?;
                        }
                    }
                }
            }
            283 => {
                if b == 0 {
                    let fe = jpg4(34, a, 0, 0, &[])?;
                    let jbo = jpg4(127, 0, 0, 0, &[])?[2] as u32;
                    out[0] = u64::from(dim_expr_func_non_null_kind(
                        fe[0] as u32,
                        (fe[0] >> 32) != 0,
                        fe[1] as i32,
                        jbo,
                    ));
                    out[1] = fe[3];
                } else {
                    out[0] = u64::from(pg_node_tag(a)? == 28);
                }
            }
            284 => {
                if c == 0 {
                    let op_node = in_u64[0];
                    let oe = jpg4(33, op_node, 0, 0, &[])?;
                    let args = jpg(15, op_node, 0, 0)?;
                    let coll = (oe[1] >> 32) as u32;
                    let lt = pg_expr_type(oe[2])?;
                    let rt = pg_expr_type(oe[3])?;
                    let opno = oe[0] as u32;
                    let fn_oid = jpg4(39, u64::from(opno), 0, 0, &[])?[0] as u32;
                    let hjop = jpg4(49, b, 1, 0, &[])?[3] as u32;
                    let hfn = if hjop != 0 {
                        jpg4(39, u64::from(hjop), 0, 0, &[])?[0] as u32
                    } else {
                        0
                    };
                    let (hf, lhash, rhash) = if hjop != 0 {
                        let h = jpg4(503, u64::from(hjop), 0, 2, &[])?;
                        (((h[0] >> 2) & 1) != 0, h[1] as u32, h[2] as u32)
                    } else {
                        (false, 0, 0)
                    };
                    let ok = eq_builtin_oids_ok(opno, fn_oid, hjop, hfn, lhash, rhash, hf)
                        && jpg_in(
                            120,
                            a,
                            u64::from(fn_oid),
                            5,
                            &[args, u64::from(OID_BOOL), u64::from(coll)],
                        )? == 0
                        && jpg(122, u64::from(lt), 0, 5)? == 0
                        && jpg(122, u64::from(rt), 0, 5)? == 0
                        && (hjop == 0
                            || (jpg_in(
                                120,
                                a,
                                u64::from(hfn),
                                5,
                                &[args, u64::from(OID_BOOL), u64::from(coll)],
                            )? == 0
                                && jpg_in(
                                    120,
                                    a,
                                    u64::from(lhash),
                                    5,
                                    &[
                                        list_make_ptrs(&[oe[2]])?,
                                        u64::from(OID_INT4),
                                        u64::from(coll),
                                    ],
                                )? == 0
                                && jpg_in(
                                    120,
                                    a,
                                    u64::from(rhash),
                                    5,
                                    &[
                                        list_make_ptrs(&[oe[3]])?,
                                        u64::from(OID_INT4),
                                        u64::from(coll),
                                    ],
                                )? == 0));
                    out[0] = u64::from(ok);
                    out[1] = jpg4(49, b, 2, 0, &[])?[3];
                    out[2] = u64::from(lt);
                    out[3] = u64::from(rt);
                } else {
                    let lt = b;
                    let rt = in_u64[0];
                    out[0] = u64::from(
                        jpg_in(122, a, lt, 6, &[rt])? != 0
                            || jpg_in(122, a, lt, 6, &[lt])? != 0
                            || jpg_in(122, a, rt, 6, &[rt])? != 0,
                    );
                }
            }
            285 => {
                if c <= 1 {
                    let ftype = b as u32;
                    let opf = if ftype == in_u64[0] as u32 && range_ctor_of(ftype).0 != 0 {
                        jpg4(503, u64::from(ftype), 0, 1, &[])?[0] as u32
                    } else {
                        0
                    };
                    let strat = if opf != 0 {
                        jpg(18, a, u64::from(opf), 1)? as i64 as i32
                    } else {
                        0
                    };
                    let res = classify_bound_strat(strat, c != 0)
                        .map_or(-1i32, |(u, inc)| (u as i32) | ((inc as i32) << 1));
                    out[0] = res as i64 as u64;
                } else if c == 10 || c == 11 {
                    let cx = SubstCx {
                        hdr: ExprCbHeader { kind: 3 },
                        rti: in_i32[0] as u32,
                        queries: in_u64.as_ptr(),
                        nqueries: in_u64.len(),
                        row: a,
                        ok: true,
                    };
                    let cv = fold_row(&cx, b)?;
                    if cv != 0 {
                        if c == 10 {
                            out[0] = u64::from(const_range_ok(cv)?);
                        } else {
                            out[0] = 1;
                            out[1] = jpg4(32, cv, 0, 0, &[])?[2];
                        }
                    }
                } else {
                    let n = (a as usize).min(8);
                    let mut fg = [0u32; 8];
                    let mut eoids = [0u32; 8];
                    let mut vals = [0i64; 8];
                    for i in 0..n {
                        fg[i] = in_i32[i * 2] as u32;
                        eoids[i] = in_i32[i * 2 + 1] as u32;
                        vals[i] = in_u64[i] as i64;
                    }
                    out[0] = u64::from(nest_bounds_non_empty(
                        &fg[..n],
                        &eoids[..n],
                        &vals[..n],
                        &io_u8[..n.min(io_u8.len())],
                    ));
                }
            }
            286 => {
                if c < 2 {
                    let cl = jpg4(48, a, 0, 0, &[])?[0];
                    if pg_node_tag(cl)? == 4 {
                        if c == 1 {
                            let hjop = jpg4(49, a, 1, 0, &[])?[3];
                            out[0] = u64::from(hjop != 0 && jpg4(39, hjop, 0, 0, &[])?[2] != 0);
                        } else {
                            let mopf = jpg4(49, a, 2, 0, &[])?[3];
                            let opno = jpg4(33, cl, 0, 0, &[])?[0];
                            out[0] = u64::from(mopf != 0 && jpg4(39, opno, 0, 0, &[])?[2] != 0);
                        }
                    }
                } else {
                    let masks: Vec<u32> = in_i32.iter().take(32).map(|&m| m as u32).collect();
                    out[0] = u64::from(strict_clauses_cover(
                        a as u8,
                        b as u32,
                        in_u64[0] as u32,
                        &masks,
                    ));
                }
            }
            287 => match c {
                1 => return jpg4(70, a, 0, 0, &[]),
                2 => {
                    let mp = jpg4(71, a, 0, 0, &[])?;
                    out[0] = mp[0];
                    out[1] = mp[1];
                    out[2] = u64::from(mp[2] == 0);
                }
                3 => out[0] = call_join(65, &[a, b, in_u64[0]])?,
                4 => {
                    out[0] = call_join(68, &[a, b, u64::from(in_u64[0] != 0)])?;
                    out[1] = call_join(68, &[a, b, u64::from(in_u64[1] != 0)])?;
                }
                5 => out[0] = call_join(69, &[a, b])?,
                6 => out[0] = call_join(67, &[a])?,
                100..=199 => {
                    let gd = &*pc_u64::<CSiftAggGuardDim>(a).add((c - 100) as usize);
                    out[0] = u64_pm(gd.rels);
                    out[1] = u64::from(gd.mode as u8)
                        | (u64::from(gd.has_on) << 8)
                        | (u64::from(gd.nkeys as u8) << 16)
                        | (u64::from(gd.null_safe) << 32);
                }
                200..=299 => {
                    let gd = &*pc_u64::<CSiftAggGuardDim>(a).add((c - 200) as usize);
                    out[0] = u64_p(gd.keys[b as usize]);
                }
                300 => {
                    let jd = &*pc_u64::<CSiftAggJoinDim>(a);
                    let mut ns = 0u32;
                    for k in 0..jd.nkeys.max(0) as usize {
                        if jd.null_safe[k] {
                            ns |= 1u32 << k;
                        }
                    }
                    out[0] = u64_pm(jd.rels);
                    out[1] = u64::from(jd.mode as u8)
                        | (u64::from(!jd.on.is_null() || jd.lateral) << 8)
                        | (u64::from(jd.nkeys as u8) << 16)
                        | (u64::from(ns) << 32);
                }
                301 => {
                    let jd = &*pc_u64::<CSiftAggJoinDim>(a);
                    let k = b as usize;
                    out[0] = if !jd.kexpr[k].is_null() {
                        u64_p(jd.kexpr[k])
                    } else {
                        u64_p(jd.key[k])
                    };
                }
                _ => {}
            },
            288 => {
                let nn = (a as usize).min(256);
                let mut nodes = Vec::with_capacity(nn);
                for i in 0..nn {
                    nodes.push(GuardPathNode {
                        flags: in_u64[i * 2] as u32,
                        outer_idx: (in_u64[i * 2] >> 32) as i32,
                        inner_idx: in_u64[i * 2 + 1] as i32,
                        guard_dim: (in_u64[i * 2 + 1] >> 32) as i16,
                    });
                }
                if let Some((g, ar)) = eval_dim_guards(
                    &nodes,
                    in_i32,
                    &io_u8[..(b as usize).min(io_u8.len())],
                    c != 0,
                ) {
                    out[0] = 1;
                    out[1] = u64::from(g);
                    out[2] = u64::from(ar);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
