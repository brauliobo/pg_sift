use crate::shm::agg_join::HOST;
use core::ffi::c_void;
use core::ptr;
use sift_col_api::agg_join::pairs;
use sift_cost::dim_guard::{
    GuardPathNode, classify_bound_strat, const_range_non_empty, dim_expr_func_non_null_kind,
    eq_builtin_oids_ok, eval_dim_guards, guard_effective_fraction, guard_keep_sorted,
    is_date_ts_cast_func, nest_bounds_non_empty, range_ctor_of, strict_clauses_cover,
    values_query_header_ok,
};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::abi::join::CSiftAggJoinDim;
use sift_pg_agg_plan::plan::host::join as join_host;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::join::pg::{
    CSiftAggGuardDim, ExprCbHeader, OID_BOOL, OID_DATERANGE, OID_INT4, OID_INT4RANGE,
    OID_INT8RANGE, OID_TSRANGE, OID_TSTZRANGE, list_append, list_len, list_make_ptrs, list_nth,
    pc_u64, pg_copy_object, pg_cost_gucs, pg_expr_type, pg_node_tag, pg_strip_relabel, pg_var_info,
};
use sift_pg_base::guard;
#[repr(C)]
struct SubstCx {
    hdr: ExprCbHeader,
    rti: u32,
    queries: *const u64,
    nqueries: usize,
    row: *mut u8,
    ok: bool,
}
pub fn cb_mutate_subst_vars(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    unsafe {
        let cx = &mut *ctx.cast::<SubstCx>();
        if n == 0 || !cx.ok {
            return Ok(0);
        }
        let tag = pg_node_tag((n as usize as *mut u8).cast())?;
        if matches!(tag, 33 | 11 | 8 | 3) {
            cx.ok = false;
            return Ok(0);
        }
        if tag == 1 {
            let (varno, mut attno, _, varlevelsup, _, _, _) =
                pg_var_info((n as usize as *mut u8).cast())?;
            let mut val = ptr::null_mut::<c_void>();
            if varno == cx.rti && varlevelsup == 0 {
                for &q in guard::opt_slice(cx.queries, cx.nqueries) {
                    let tlist = join_host::structs::query_flags(q)?[2];
                    let te = join_host::tle_by_resno(tlist, attno as u64)?;
                    if te.is_null() {
                        attno = 0;
                        break;
                    }
                    let ti = join_host::structs::target(te)?;
                    if ti[2] != 0 {
                        attno = 0;
                        break;
                    }
                    if pg_node_tag((ti[0] as usize as *mut u8).cast())? != 1 {
                        val = (ti[0] as usize as *mut u8).cast();
                        break;
                    }
                    attno = pg_var_info((ti[0] as usize as *mut u8).cast())?.1;
                }
                if val.is_null() && attno >= 1 && (attno as usize) <= list_len(cx.row.cast())? {
                    val = list_nth(cx.row.cast(), (attno - 1) as usize)?.cast();
                }
            }
            if val.is_null() {
                cx.ok = false;
                return Ok(0);
            }
            return pg_copy_object(val.cast());
        }
        join_host::mutate(n, ptr::from_mut(cx).cast(), 0, &[]).map(|out| out[0])
    }
}
fn fold_row(tmpl: &SubstCx, expr: u64) -> Result<*mut u8, SiftError> {
    let mut cx = SubstCx {
        hdr: ExprCbHeader {
            step: cb_mutate_subst_vars,
        },
        rti: tmpl.rti,
        queries: tmpl.queries,
        nqueries: tmpl.nqueries,
        row: tmpl.row,
        ok: true,
    };
    let sub = cb_mutate_subst_vars((&raw mut cx).cast::<c_void>().cast(), expr)?;
    if !cx.ok || sub == 0 || join_host::has_vars(sub)? != 0 || join_host::volatile(sub)? != 0 {
        return Ok(ptr::null_mut());
    }
    let f = join_host::complex::tail::cte_fold_consts(sub)?;
    if f.0.is_null() || pg_node_tag(f.1)? != 2 {
        return Ok(ptr::null_mut());
    }
    let ci = join_host::structs::constant(f.1)?;
    if (ci[0] >> 32) != 0 {
        return Ok(ptr::null_mut());
    }
    Ok(f.1.cast())
}
fn const_range_ok(cv: *mut u8) -> Result<bool, SiftError> {
    if cv.is_null() {
        return Ok(false);
    }
    let ci = join_host::structs::constant(cv.cast())?;
    let ct = ci[0] as u32;
    if (ci[0] >> 32) != 0 || join_host::type_cache(u64::from(ct))? == 0 {
        return Ok(false);
    }
    if !matches!(
        ct,
        OID_TSRANGE | OID_TSTZRANGE | OID_DATERANGE | OID_INT4RANGE | OID_INT8RANGE
    ) {
        return Ok(join_host::range_empty(ci[1])? == 0);
    }
    let d = join_host::complex::range_bounds(u64::from(ct), ci[1])?;
    let fl = d.0;
    Ok(const_range_non_empty(
        sift_cost::dim_guard::ConstRangeNonEmptyArgs {
            range_oid: ct,
            is_empty: (fl & 1) != 0,
            lo_inf: (fl & 2) != 0,
            lo_inc: (fl & 4) != 0,
            lo_val: d.1 as i64,
            hi_inf: (fl & 8) != 0,
            hi_inc: (fl & 16) != 0,
            hi_val: d.2 as i64,
        },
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
    unsafe {
        let mut out = [0u64; 4];
        match op {
            280 => {
                if c == 0 {
                    let parse = join_host::structs::planner((a as usize as *mut u8).cast())?[0];
                    let q2 = join_host::structs::query_limits(parse)?;
                    let tf = f64::from_bits(
                        join_host::structs::planner_costs((a as usize as *mut u8).cast())?[0],
                    );
                    let gucs = pg_cost_gucs()?;
                    out[0] = join_host::structs::relation_paths((b as usize as *mut u8).cast())?[0];
                    out[1] = u64::from(q2[1] != 0 || tf > 0.0);
                    out[2] = u64::from(gucs.enable_sort);
                } else if c == 1 {
                    out[0] = join_host::compare_paths(
                        (a as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                        1,
                        &[],
                    )?[0];
                } else if c == 2 {
                    out[0] = join_host::complex::tail::target_sort_cost(
                        (a as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                    )?;
                } else if c == 3 {
                    let sc = f64::from_bits(in_u64[0]);
                    let ptot = f64::from_bits(
                        join_host::structs::tail::path_costs((a as usize as *mut u8).cast())?[2],
                    );
                    let d = join_host::structs::tail::disabled(
                        (a as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                    )?;
                    out[0] = u64::from(guard_keep_sorted(d[0] != 0, d[1] != 0, ptot, sc));
                } else if c == 4 {
                    let tf = f64::from_bits(
                        join_host::structs::planner_costs((a as usize as *mut u8).cast())?[0],
                    );
                    let rows = f64::from_bits(
                        join_host::structs::tail::path_costs((b as usize as *mut u8).cast())?[0],
                    );
                    out[0] = guard_effective_fraction(tf, rows).to_bits();
                } else {
                    out[0] = join_host::compare_paths(
                        (a as usize as *mut u8).cast(),
                        (b as usize as *mut u8).cast(),
                        2,
                        &[in_u64[0]],
                    )?[0];
                }
            }
            281 => {
                if b == 0 {
                    out[0] = u64::from(
                        (join_host::structs::constant((a as usize as *mut u8).cast())?[0] >> 32)
                            == 0,
                    );
                } else {
                    let f = join_host::complex::tail::cte_fold_consts(a)?;
                    out[0] = u64::from(
                        !f.0.is_null()
                            && pg_node_tag(f.1)? == 2
                            && (join_host::structs::constant(f.1)?[0] >> 32) == 0,
                    );
                }
            }
            282 => {
                if c < 0 {
                    let rti = ((-c) - 1) as u32;
                    let rel = join_host::structs::planner_relation(
                        (a as usize as *mut u8).cast(),
                        u64::from(rti),
                    )?[0];
                    if rel.is_null() || join_host::structs::relation(rel)?[2] != 0 {
                        return Ok(out);
                    }
                    let rte0 = join_host::complex::tail::planner_rte_info(
                        (a as usize as *mut u8).cast(),
                        u64::from(rti),
                    )?;
                    let rte1 = join_host::complex::tail::rte_children(
                        (a as usize as *mut u8).cast(),
                        u64::from(rti),
                    )?;
                    let rk = (rte0.0 & 0xff) as u32;
                    if rk == 5 {
                        out[0] = 1;
                        out[1] = rte1.1;
                    } else if rk == 1 {
                        let subroot =
                            join_host::structs::relation_subquery(rel)?[0] as usize as *mut u8;
                        out[0] = 2;
                        out[1] = if !subroot.is_null() {
                            join_host::structs::planner(subroot.cast())?[0]
                        } else {
                            rte1.0
                        };
                    } else if rk == 6 && ((rte0.0 >> 10) & 1) == 0 {
                        let mut cr = a as usize as *mut u8;
                        for _ in 0..rte0.2 {
                            if cr.is_null() {
                                break;
                            }
                            cr = join_host::structs::planner(cr.cast())?[1] as usize as *mut u8;
                        }
                        if !cr.is_null() {
                            let ctes = join_host::structs::query_tree(
                                join_host::structs::planner(cr.cast())?[0],
                            )?[0];
                            let n = list_len(ctes.cast())?;
                            for i in 0..n {
                                let cte = list_nth(ctes.cast(), i)?.cast::<c_void>();
                                let ci = join_host::structs::cte(
                                    cte.cast(),
                                    (rte1.3 as usize as *mut u8).cast(),
                                )?;
                                if ci[1] != 0
                                    && pg_node_tag((ci[0] as usize as *mut u8).cast())? == 33
                                {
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
                        let q0 = join_host::structs::query_flags(a)?;
                        let q1 = join_host::structs::query_clauses(a)?;
                        let q2 = join_host::structs::query_limits(a)?;
                        let q3 = join_host::structs::query_tree(a)?;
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
                                || !q3[2].is_null()
                                || list_len(q3[1].cast())? != 1
                                || pg_node_tag(list_nth(q3[1].cast(), 0)?.cast())? != 34,
                        )
                    };
                    if values_query_header_ok(c, bad) {
                        let q0 = join_host::structs::query_flags(a)?;
                        let q3 = join_host::structs::query_tree(a)?;
                        let rti =
                            join_host::rangetblref_rtindex(list_nth(q3[1].cast(), 0)?.cast())?;
                        let vr0 = join_host::complex::tail::rte_by_index(
                            (q0[1] as usize as *mut u8).cast(),
                            rti,
                        )?;
                        let vr1 = join_host::complex::tail::rte_subquery(
                            (q0[1] as usize as *mut u8).cast(),
                            rti,
                        )?;
                        let ntl = list_len(q0[2] as usize as *mut sift_abi::PgList)?;
                        let mut tlexprs = 0u64;
                        for i in 0..ntl {
                            let te = list_nth(q0[2] as usize as *mut sift_abi::PgList, i)?
                                .cast::<c_void>();
                            tlexprs =
                                list_append(tlexprs, join_host::structs::target(te.cast())?[0])?;
                        }
                        let rk = vr0.0 & 0xff;
                        let bad_rte = (((vr0.0 >> 11) & 1) | ((vr0.0 >> 9) & 1)) != 0;
                        out[0] = 1;
                        out[1] = tlexprs;
                        out[2] = rk | (u64::from(bad_rte) << 8);
                        out[3] = if rk == 1 { u64_p(vr1.0) } else { u64_p(vr1.1) };
                    }
                } else if b == 1 {
                    let q0 = join_host::structs::query_flags(a)?;
                    let mut n = if list_len(q0[2] as usize as *mut sift_abi::PgList)? == 1 {
                        let te =
                            list_nth(q0[2] as usize as *mut sift_abi::PgList, 0)?.cast::<c_void>();
                        let ti = join_host::structs::target(te.cast())?;
                        if ti[2] == 0 {
                            pg_strip_relabel(ti[0])?
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    if n != 0 && pg_node_tag((n as usize as *mut u8).cast())? == 5 {
                        let fe = join_host::structs::function((n as usize as *mut u8).cast())?;
                        if is_date_ts_cast_func(fe[0] as u32, fe[1] as i32) {
                            n = pg_strip_relabel(fe[3])?;
                        }
                    }
                    out[0] = join_host::ext::cte_series_nonempty((a as usize as *mut u8).cast())?;
                    out[1] = n;
                } else {
                    let rti = c as u32;
                    let rel = join_host::structs::planner_relation(
                        (a as usize as *mut u8).cast(),
                        u64::from(rti),
                    )?[0];
                    if !rel.is_null() && join_host::structs::relation(rel)?[2] == 0 {
                        let rte0 = join_host::complex::tail::planner_rte_info(
                            (a as usize as *mut u8).cast(),
                            u64::from(rti),
                        )?;
                        let rte1 = join_host::complex::tail::rte_children(
                            (a as usize as *mut u8).cast(),
                            u64::from(rti),
                        )?;
                        if (rte0.0 & 0xff) == 3
                            && ((rte0.0 >> 9) & 1) == 0
                            && ((rte0.0 >> 11) & 1) == 0
                            && list_len(rte1.2 as usize as *mut sift_abi::PgList)? == 1
                        {
                            out[0] = join_host::ext::cte_func_series_nonempty(
                                list_nth(rte1.2 as usize as *mut sift_abi::PgList, 0)?.cast(),
                            )?;
                        }
                    }
                }
            }
            283 => {
                if b == 0 {
                    let fe = join_host::structs::function((a as usize as *mut u8).cast())?;
                    let jbo = join_host::ext::catalog()?[2] as u32;
                    out[0] = u64::from(dim_expr_func_non_null_kind(
                        fe[0] as u32,
                        (fe[0] >> 32) != 0,
                        fe[1] as i32,
                        jbo,
                    ));
                    out[1] = fe[3];
                } else {
                    out[0] = u64::from(pg_node_tag((a as usize as *mut u8).cast())? == 28);
                }
            }
            284 => {
                if c == 0 {
                    let op_node = in_u64[0] as usize as *mut u8;
                    let oe = join_host::structs::operator(op_node.cast())?;
                    let args = join_host::op_args(op_node.cast())?;
                    let coll = (oe[1] >> 32) as u32;
                    let lt = pg_expr_type((oe[2] as usize as *mut u8).cast())?;
                    let rt = pg_expr_type((oe[3] as usize as *mut u8).cast())?;
                    let opno = oe[0] as u32;
                    let fn_oid =
                        join_host::structs::operator_info(u64::from(opno), ptr::null_mut())?[0]
                            as u32;
                    let hjop =
                        join_host::structs::restriction_relids((b as usize as *mut u8).cast(), 1)?
                            [3] as u32;
                    let hfn = if hjop != 0 {
                        join_host::structs::operator_info(u64::from(hjop), ptr::null_mut())?[0]
                            as u32
                    } else {
                        0
                    };
                    let (hf, lhash, rhash) = if hjop != 0 {
                        let h = join_host::complex::join_support(u64::from(hjop), 0)?;
                        (((h.0 >> 2) & 1) != 0, h.1 as u32, h.2 as u32)
                    } else {
                        (false, 0, 0)
                    };
                    let call_safe =
                        |func: u32, inputs: *mut u8, result: u32| -> Result<bool, SiftError> {
                            Ok(join_host::ext::planned_support_call_may_raise(
                                (a as usize as *mut u8).cast(),
                                u64::from(func),
                                inputs.cast(),
                                u64::from(result),
                                u64::from(coll),
                            )? == 0)
                        };
                    let ok = eq_builtin_oids_ok(opno, fn_oid, hjop, hfn, lhash, rhash, hf)
                        && call_safe(fn_oid, args.cast(), OID_BOOL)?
                        && join_host::ext::type_user_compared(u64::from(lt))? == 0
                        && join_host::ext::type_user_compared(u64::from(rt))? == 0
                        && (hjop == 0
                            || (call_safe(hfn, args.cast(), OID_BOOL)?
                                && call_safe(lhash, list_make_ptrs(&[oe[2]])?.cast(), OID_INT4)?
                                && call_safe(rhash, list_make_ptrs(&[oe[3]])?.cast(), OID_INT4)?));
                    out[0] = u64::from(ok);
                    out[1] =
                        join_host::structs::restriction_relids((b as usize as *mut u8).cast(), 2)?
                            [3];
                    out[2] = u64::from(lt);
                    out[3] = u64::from(rt);
                } else {
                    let lt = b;
                    let rt = in_u64[0];
                    out[0] = u64::from(
                        join_host::ext::btree_pair_user_proc(a, lt, rt)? != 0
                            || join_host::ext::btree_pair_user_proc(a, lt, lt)? != 0
                            || join_host::ext::btree_pair_user_proc(a, rt, rt)? != 0,
                    );
                }
            }
            285 => {
                if c <= 1 {
                    let ftype = b as u32;
                    let opf = if ftype == in_u64[0] as u32 && range_ctor_of(ftype).0 != 0 {
                        join_host::complex::type_cache(u64::from(ftype))?.0 as u32
                    } else {
                        0
                    };
                    let strat = if opf != 0 {
                        join_host::operator_strategy(a, u64::from(opf))? as i64 as i32
                    } else {
                        0
                    };
                    let res = classify_bound_strat(strat, c != 0)
                        .map_or(-1i32, |(u, inc)| (u as i32) | ((inc as i32) << 1));
                    out[0] = res as i64 as u64;
                } else if c == 10 || c == 11 {
                    let cx = SubstCx {
                        hdr: ExprCbHeader {
                            step: cb_mutate_subst_vars,
                        },
                        rti: in_i32[0] as u32,
                        queries: in_u64.as_ptr(),
                        nqueries: in_u64.len(),
                        row: (a as usize as *mut u8).cast(),
                        ok: true,
                    };
                    let cv = fold_row(&cx, b)?;
                    if !cv.is_null() {
                        if c == 10 {
                            out[0] = u64::from(const_range_ok(cv)?);
                        } else {
                            out[0] = 1;
                            out[1] = join_host::structs::constant(cv.cast())?[2];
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
                    let cl = join_host::structs::restriction((a as usize as *mut u8).cast(), 0)?[0]
                        as usize as *mut u8;
                    if pg_node_tag(cl.cast())? == 4 {
                        if c == 1 {
                            let hjop = join_host::structs::restriction_relids(
                                (a as usize as *mut u8).cast(),
                                1,
                            )?[3];
                            out[0] = u64::from(
                                hjop != 0
                                    && join_host::structs::operator_info(hjop, ptr::null_mut())?[2]
                                        != 0,
                            );
                        } else {
                            let mopf = join_host::structs::restriction_relids(
                                (a as usize as *mut u8).cast(),
                                2,
                            )?[3];
                            let opno = join_host::structs::operator(cl.cast())?[0];
                            out[0] = u64::from(
                                mopf != 0
                                    && join_host::structs::operator_info(opno, ptr::null_mut())?[2]
                                        != 0,
                            );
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
                1 => {
                    return join_host::structs::tail::hash_path((a as usize as *mut u8).cast());
                }
                2 => {
                    let mp = join_host::structs::tail::merge_path((a as usize as *mut u8).cast())?;
                    out[0] = mp[0];
                    out[1] = mp[1];
                    out[2] = u64::from(mp[2] == 0);
                }
                3 => out[0] = u64::from(pairs::path_raises(&HOST, a, b, in_u64[0])?),
                4 => {
                    out[0] = u64::from(pairs::whole_input_block(&HOST, a, b, in_u64[0] != 0)?);
                    out[1] = u64::from(pairs::whole_input_block(&HOST, a, b, in_u64[1] != 0)?);
                }
                5 => out[0] = u64::from(pairs::subquery_blocking(&HOST, a, b)?),
                6 => out[0] = u64::from(pairs::need_block(&HOST, a)?),
                100..=199 => {
                    let gd = &*pc_u64::<CSiftAggGuardDim>(a).add((c - 100) as usize);
                    out[0] = u64_p(gd.rels);
                    out[1] = u64::from(gd.mode as u8)
                        | (u64::from(gd.has_on) << 8)
                        | (u64::from(gd.nkeys as u8) << 16)
                        | (u64::from(gd.null_safe) << 32);
                }
                200..=299 => {
                    let gd = &*pc_u64::<CSiftAggGuardDim>(a).add((c - 200) as usize);
                    out[0] = u64_p(gd.keys[b as usize].cast_mut());
                }
                300 => {
                    let jd = &*pc_u64::<CSiftAggJoinDim>(a);
                    let mut ns = 0u32;
                    for k in 0..jd.nkeys.max(0) as usize {
                        if jd.null_safe[k] {
                            ns |= 1u32 << k;
                        }
                    }
                    out[0] = u64_p(jd.rels);
                    out[1] = u64::from(jd.mode as u8)
                        | (u64::from(!jd.on.is_null() || jd.lateral) << 8)
                        | (u64::from(jd.nkeys as u8) << 16)
                        | (u64::from(ns) << 32);
                }
                301 => {
                    let jd = &*pc_u64::<CSiftAggJoinDim>(a);
                    let k = b as usize;
                    out[0] = if !jd.kexpr[k].is_null() {
                        u64_p(jd.kexpr[k].cast_mut())
                    } else {
                        u64_p(jd.key[k].cast_mut())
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
