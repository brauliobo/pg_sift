use crate::pg::borrow_node;
use crate::pg::planner_node;
use crate::plan::abi::join::CSiftAggJoinDim;
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    ExprMutate, OID_BOOL, OID_DATERANGE, OID_INT4, OID_INT4RANGE, OID_INT8RANGE, OID_TSRANGE, OID_TSTZRANGE,
    list_append, p_u64, pc_u64, pg_strip_relabel, pg_var_info, u64_p,
};
use crate::plan::join::search::errors;
use core::ffi::c_void;
use core::ptr;
use sift_cost::dim_guard::{
    GuardPathNode, classify_bound_strat, const_range_non_empty, dim_expr_func_non_null_kind, eq_builtin_oids_ok,
    eval_dim_guards, is_date_ts_cast_func, nest_bounds_non_empty, range_ctor_of, strict_clauses_cover,
    values_query_header_ok,
};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::planner::live;
#[repr(C)]
struct SubstCx {
    rti: u32,
    queries: *const u64,
    nqueries: usize,
    row: *mut u8,
    ok: bool,
}
impl ExprMutate for SubstCx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        unsafe {
            let cx = self;
            if n == 0 || !cx.ok {
                return Ok(0);
            }
            let tag = join_host::jpg_node_tag(p_u64(n))? as u32;
            if matches!(tag, 33 | 11 | 8 | 3) {
                cx.ok = false;
                return Ok(0);
            }
            if tag == 1 {
                let (varno, mut attno, _, varlevelsup, _, _, _) = pg_var_info(crate::pg::planner_node(&p_u64(n)))?;
                let mut val = ptr::null_mut::<c_void>();
                if varno == cx.rti && varlevelsup == 0 {
                    for &q in guard::opt_slice(cx.queries, cx.nqueries) {
                        let tlist = join_host::structs::query_flags(q)?[2];
                        let te =
                            crate::plan::host::pg::ast_tle_by_resno(crate::pg::node_ptr(tlist), attno as u64 as i64);
                        if te.is_null() {
                            attno = 0;
                            break;
                        }
                        let ti = join_host::structs::target(sift_pg_base::pg::borrow::PgRef::from_raw(te.cast()))?;
                        if ti[2] != 0 {
                            attno = 0;
                            break;
                        }
                        if (join_host::jpg_node_tag(p_u64(ti[0]))? as u32) != 1 {
                            val = p_u64(ti[0]);
                            break;
                        }
                        attno = pg_var_info(crate::pg::planner_node(&p_u64(ti[0])))?.1;
                    }
                    if val.is_null() && attno >= 1 {
                        val = sift_pg_base::sys::pg_list_nth_ptr::<c_void>(cx.row.cast(), (attno - 1) as usize)
                            .unwrap_or(ptr::null_mut());
                    }
                }
                if val.is_null() {
                    cx.ok = false;
                    return Ok(0);
                }
                return crate::plan::bridge::pg::copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(val.cast()));
            }
            join_host::mutate_expr(n, cx)
        }
    }
}
fn fold_row(tmpl: &SubstCx, expr: u64) -> Result<Option<PgRef<'_, sift_pg_sys::pg::Const>>, SiftError> {
    let mut cx = SubstCx { rti: tmpl.rti, queries: tmpl.queries, nqueries: tmpl.nqueries, row: tmpl.row, ok: true };
    let sub = cx.step(expr)?;
    if !cx.ok
        || sub == 0
        || crate::plan::host::pg::ast_has_vars(crate::pg::node_ptr(sub))? != 0
        || crate::plan::host::pg::ast_volatile(crate::pg::node_ptr(sub))? != 0
    {
        return Ok(None);
    }
    let f = join_host::complex::tail::cte_fold_consts(sub)?;
    if f.0.is_null() || (join_host::jpg_node_tag(f.1)? as u32) != 2 {
        return Ok(None);
    }
    let node = unsafe { PgRef::from_raw(f.1.cast()) };
    let ci = join_host::structs::constant(node)?;
    if (ci[0] >> 32) != 0 {
        return Ok(None);
    }
    Ok(node)
}
fn const_range_ok(cv: Option<PgRef<'_, sift_pg_sys::pg::Node>>) -> Result<bool, SiftError> {
    let Some(cv) = cv else {
        return Ok(false);
    };
    let ci = join_host::structs::constant(planner_node(&cv.as_ptr().cast()))?;
    let ct = ci[0] as u32;
    if (ci[0] >> 32) != 0 || join_host::type_cache(u64::from(ct))? == 0 {
        return Ok(false);
    }
    if !matches!(ct, OID_TSRANGE | OID_TSTZRANGE | OID_DATERANGE | OID_INT4RANGE | OID_INT8RANGE) {
        return Ok(crate::plan::host::pg::range_empty(ci[1])? == 0);
    }
    let d = join_host::complex::range_bounds(u64::from(ct), ci[1])?;
    let fl = d.0;
    Ok(const_range_non_empty(sift_cost::dim_guard::ConstRangeNonEmptyArgs {
        range_oid: ct,
        is_empty: (fl & 1) != 0,
        lo_inf: (fl & 2) != 0,
        lo_inc: (fl & 4) != 0,
        lo_val: d.1 as i64,
        hi_inf: (fl & 8) != 0,
        hi_inc: (fl & 16) != 0,
        hi_val: d.2 as i64,
    }))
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
            281 => {
                if b == 0 {
                    out[0] = u64::from(
                        (join_host::structs::constant(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?[0] >> 32)
                            == 0,
                    );
                } else {
                    let f = join_host::complex::tail::cte_fold_consts(a)?;
                    out[0] = u64::from(
                        !f.0.is_null()
                            && (join_host::jpg_node_tag(f.1)? as u32) == 2
                            && (join_host::structs::constant(sift_pg_base::pg::borrow::PgRef::from_raw(f.1.cast()))?
                                [0]
                                >> 32)
                                == 0,
                    );
                }
            }
            282 => {
                if c < 0 {
                    let rti = ((-c) - 1) as u32;
                    let rel = sift_pg_base::pg::borrow::PgRef::<sift_pg_sys::pg::PlannerInfo>::from_raw(p_u64(a))
                        .and_then(|r| r.rel(rti))
                        .as_ptr()
                        .cast::<sift_abi::PgNode>();
                    if rel.is_null()
                        || join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast()))?[2] != 0
                    {
                        return Ok(out);
                    }
                    let entry =
                        join_host::complex::tail::planner_entry(PgRef::from_raw(p_u64::<u8>(a).cast()), u64::from(rti));
                    let rk = entry.map_or(0, |r| r.rtekind().0);
                    if rk == 5 {
                        out[0] = 1;
                        out[1] = entry.map_or(0, |r| crate::plan::join::pg::u64_p(r.values_lists().as_ptr()));
                    } else if rk == 1 {
                        let subroot = p_u64::<u8>(
                            join_host::structs::relation_subquery(sift_pg_base::pg::borrow::PgRef::from_raw(
                                rel.cast(),
                            ))?[0],
                        );
                        out[0] = 2;
                        out[1] = if !subroot.is_null() {
                            join_host::structs::planner(sift_pg_base::pg::borrow::PgRef::from_raw(subroot.cast()))?[0]
                        } else {
                            entry.and_then(|r| r.subquery()).map_or(0, |q| u64_p(q.as_ptr()))
                        };
                    } else if rk == 6 && entry.is_some_and(|r| !r.self_reference()) {
                        let mut cr: *mut u8 = p_u64(a);
                        for _ in 0..entry.map_or(0, |r| r.ctelevelsup()) {
                            if cr.is_null() {
                                break;
                            }
                            cr = p_u64::<u8>(
                                join_host::structs::planner(sift_pg_base::pg::borrow::PgRef::from_raw(cr.cast()))?[1],
                            );
                        }
                        if !cr.is_null() {
                            let ctes = join_host::structs::query_tree(crate::pg::planner_node(&crate::pg::node_ptr(
                                join_host::structs::planner(sift_pg_base::pg::borrow::PgRef::from_raw(cr.cast()))?[0],
                            )))[0]
                                .as_ptr();
                            for cte in client::list_ptrs(ctes.cast()) {
                                let ci = join_host::structs::cte(
                                    sift_pg_base::pg::borrow::PgRef::from_raw(cte.cast()),
                                    entry
                                        .and_then(|r| r.ctename())
                                        .map_or(core::ptr::null_mut(), |name| name.as_ptr().cast_mut().cast()),
                                )?;
                                if ci[1] != 0 && (join_host::jpg_node_tag(p_u64(ci[0]))? as u32) == 33 {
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
                        let q3_ptr = crate::pg::node_ptr(a);
                        let q3 = join_host::structs::query_tree(crate::pg::planner_node(&q3_ptr));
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
                                || q3[2].is_some()
                                || (client::list_length(q3[1].as_ptr().cast()) as usize) != 1
                                || (join_host::jpg_node_tag(client::list_node(q3[1].as_ptr().cast(), 0))? as u32) != 34,
                        )
                    };
                    if values_query_header_ok(c, bad) {
                        let q0 = join_host::structs::query_flags(a)?;
                        let q3_ptr = crate::pg::node_ptr(a);
                        let q3 = join_host::structs::query_tree(crate::pg::planner_node(&q3_ptr));
                        let rti = join_host::rangetblref_rtindex(client::list_node(q3[1].as_ptr().cast(), 0))?;
                        let inner = join_host::complex::tail::table_entry(
                            sift_pg_base::pg::borrow::PgListRef::from_raw(p_u64(q0[1])),
                            rti,
                        );

                        let mut tlexprs = 0u64;
                        for te in client::list_ptrs(p_u64(q0[2])) {
                            tlexprs = list_append(
                                tlexprs,
                                join_host::structs::target(sift_pg_base::pg::borrow::PgRef::from_raw(te.cast()))?[0],
                            )?;
                        }
                        let rk = inner.map_or(0, |r| u64::from(r.rtekind().0));
                        let bad_rte = inner.is_some_and(|r| !r.security_quals().is_empty() || r.lateral());
                        out[0] = 1;
                        out[1] = tlexprs;
                        out[2] = rk | (u64::from(bad_rte) << 8);
                        out[3] = if rk == 1 {
                            inner.and_then(|r| r.subquery()).map_or(0, |q| u64_p(q.as_ptr()))
                        } else {
                            inner.map_or(0, |r| u64_p(r.values_lists().as_ptr()))
                        };
                    }
                } else if b == 1 {
                    let q0 = join_host::structs::query_flags(a)?;
                    let mut n = if (client::list_length(p_u64::<sift_abi::PgList>(q0[2])) as usize) == 1 {
                        let te = client::list_node(p_u64(q0[2]), 0);
                        let ti = join_host::structs::target(sift_pg_base::pg::borrow::PgRef::from_raw(te.cast()))?;
                        if ti[2] == 0 { pg_strip_relabel(ti[0])? } else { 0 }
                    } else {
                        0
                    };
                    if n != 0 && (join_host::jpg_node_tag(p_u64(n))? as u32) == 5 {
                        let fe = join_host::structs::function(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(n)))?;
                        if is_date_ts_cast_func(fe[0] as u32, fe[1] as i32) {
                            n = pg_strip_relabel(fe[3])?;
                        }
                    }
                    out[0] = u64::from(crate::plan::cte::exports::sift_cte_series_nonempty(
                        PgRef::from_raw(p_u64(a)),
                        None,
                    )?);
                    out[1] = n;
                } else {
                    let rti = c as u32;
                    let rel = sift_pg_base::pg::borrow::PgRef::<sift_pg_sys::pg::PlannerInfo>::from_raw(p_u64(a))
                        .and_then(|r| r.rel(rti))
                        .as_ptr()
                        .cast::<sift_abi::PgNode>();
                    if !rel.is_null()
                        && join_host::structs::relation(sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast()))?[2] == 0
                    {
                        let entry = join_host::complex::tail::planner_entry(
                            PgRef::from_raw(p_u64::<u8>(a).cast()),
                            u64::from(rti),
                        );
                        if let Some(r) = entry
                            && r.rtekind().0 == 3
                            && !r.lateral()
                            && r.security_quals().is_empty()
                            && r.functions().len() == 1
                        {
                            let f = r.functions().get(0).map_or(core::ptr::null_mut(), |f| f.as_ptr());
                            out[0] = u64::from(join_host::ext::func_series_nonempty(borrow_node(f))?);
                        }
                    }
                }
            }
            283 => {
                if b == 0 {
                    let fe = join_host::structs::function(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?;
                    let jbo = join_host::ext::catalog()?[2] as u32;
                    out[0] =
                        u64::from(dim_expr_func_non_null_kind(fe[0] as u32, (fe[0] >> 32) != 0, fe[1] as i32, jbo));
                    out[1] = fe[3];
                } else {
                    out[0] = u64::from((join_host::jpg_node_tag(p_u64(a))? as u32) == 28);
                }
            }
            284 => {
                if c == 0 {
                    let op_node: *mut u8 = p_u64(in_u64[0]);
                    let oe = join_host::structs::operator(sift_pg_base::pg::borrow::PgRef::from_raw(op_node.cast()))?;
                    let args = crate::plan::host::client::read::op_args(op_node).cast::<sift_abi::PgNode>();
                    let coll = (oe[1] >> 32) as u32;
                    let lt = crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&p_u64(oe[2])))?.0;
                    let rt = crate::plan::join::pg::pg_expr_type_mod_coll(crate::pg::planner_node(&p_u64(oe[3])))?.0;
                    let opno = oe[0] as u32;
                    let fn_oid = crate::plan::host::pg::operator_info(u64::from(opno))?.function as u32;
                    let hjop =
                        join_host::structs::restriction_relids(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(b)), 1)?
                            [3] as u32;
                    let hfn = if hjop != 0 {
                        crate::plan::host::pg::operator_info(u64::from(hjop))?.function as u32
                    } else {
                        0
                    };
                    let (hf, lhash, rhash) = if hjop != 0 {
                        let h = join_host::complex::join_support(u64::from(hjop), 0)?;
                        (((h.0 >> 2) & 1) != 0, h.1 as u32, h.2 as u32)
                    } else {
                        (false, 0, 0)
                    };
                    let call_safe = |func: u32, inputs: *mut u8, result: u32| -> Result<bool, SiftError> {
                        Ok(!crate::ile::safety::planned_support_call_may_raise_impl(
                            crate::pg::required_node(&p_u64(a))?,
                            func,
                            crate::pg::planner_list(&inputs.cast()),
                            result,
                            coll,
                        )?)
                    };
                    let ok = eq_builtin_oids_ok(opno, fn_oid, hjop, hfn, lhash, rhash, hf)
                        && call_safe(fn_oid, args.cast(), OID_BOOL)?
                        && join_host::ext::type_user_compared(u64::from(lt))? == 0
                        && join_host::ext::type_user_compared(u64::from(rt))? == 0
                        && (hjop == 0
                            || (call_safe(hfn, args.cast(), OID_BOOL)?
                                && call_safe(lhash, join_host::complex::make_list(&[oe[2]])?[0].cast(), OID_INT4)?
                                && call_safe(rhash, join_host::complex::make_list(&[oe[3]])?[0].cast(), OID_INT4)?));
                    out[0] = u64::from(ok);
                    out[1] =
                        join_host::structs::restriction_relids(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(b)), 2)?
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
                        crate::plan::host::pg::operator_strategy(a, u64::from(opf))? as i64 as i32
                    } else {
                        0
                    };
                    let res =
                        classify_bound_strat(strat, c != 0).map_or(-1i32, |(u, inc)| (u as i32) | ((inc as i32) << 1));
                    out[0] = res as i64 as u64;
                } else if c == 10 || c == 11 {
                    let cx = SubstCx {
                        rti: in_i32[0] as u32,
                        queries: in_u64.as_ptr(),
                        nqueries: in_u64.len(),
                        row: p_u64(a),
                        ok: true,
                    };
                    if let Some(cv) = fold_row(&cx, b)? {
                        if c == 10 {
                            out[0] = u64::from(const_range_ok(Some(cv.node()))?);
                        } else {
                            out[0] = 1;
                            out[1] = join_host::structs::constant(Some(cv))?[2];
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
                    let cl = p_u64::<u8>(
                        join_host::structs::restriction(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)), 0)?[0],
                    );
                    if (join_host::jpg_node_tag(cl.cast())? as u32) == 4 {
                        if c == 1 {
                            let hjop = join_host::structs::restriction_relids(
                                sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)),
                                1,
                            )?[3];
                            out[0] = u64::from(hjop != 0 && crate::plan::host::pg::operator_info(hjop)?.strict != 0);
                        } else {
                            let mopf = join_host::structs::restriction_relids(
                                sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)),
                                2,
                            )?[3];
                            let opno =
                                join_host::structs::operator(sift_pg_base::pg::borrow::PgRef::from_raw(cl.cast()))?[0];
                            out[0] = u64::from(mopf != 0 && crate::plan::host::pg::operator_info(opno)?.strict != 0);
                        }
                    }
                } else {
                    let masks: Vec<u32> = in_i32.iter().take(32).map(|&m| m as u32).collect();
                    out[0] = u64::from(strict_clauses_cover(a as u8, b as u32, in_u64[0] as u32, &masks));
                }
            }
            287 => match c {
                1 => {
                    return join_host::structs::tail::hash_path(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)));
                }
                2 => {
                    let mp = join_host::structs::tail::merge_path(sift_pg_base::pg::borrow::PgRef::from_raw(p_u64(a)))?;
                    out[0] = mp[0];
                    out[1] = mp[1];
                    out[2] = u64::from(mp[2] == 0);
                }
                3 => {
                    out[0] = u64::from(crate::plan::join::search::errors::path_raises(
                        sift_pg_base::pg::planner::live(p_u64::<u8>(a))?,
                        PgRef::from_raw(p_u64(b)),
                        sift_pg_base::pg::borrow::PgListRef::from_raw(p_u64(in_u64[0])),
                    )?)
                }
                4 => {
                    let root = live(p_u64::<u8>(a))?;
                    let path = live(p_u64::<u8>(b))?;
                    for i in 0..2 {
                        out[i] = u64::from(errors::whole_input_block(root, path, in_u64[i] != 0)?);
                    }
                }
                5 => out[0] = u64::from(errors::subquery_blocking(live(p_u64::<u8>(a))?, live(p_u64::<u8>(b))?)?),
                6 => out[0] = u64::from(errors::need_block(live(p_u64::<u8>(a))?)?),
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
                if let Some((g, ar)) = eval_dim_guards(&nodes, in_i32, &io_u8[..(b as usize).min(io_u8.len())], c != 0)
                {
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
