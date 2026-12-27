use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- Window & time-grain (`agg_plan_scope_window.c`) ---- */
pub fn parse_grain_node(unit: u64) -> Result<Option<u8>, SiftError> {
    if tag(unit)? != 2 {
        return Ok(None);
    }
    let kc = scope_pg::constant(unit, 0)?;
    if kc[0] != 0 {
        return Ok(None);
    }
    let s = text_datum_to_string(kc[2])?;
    Ok(parse_time_grain(&s))
}
pub fn const_interval_val(n: u64, neg: bool) -> Result<Option<PgInterval>, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    if t != 2 {
        return Ok(None);
    }
    let kc = scope_pg::constant(bare, 0)?;
    if kc[0] != 0 || kc[1] as u32 != OID_INTERVAL {
        return Ok(None);
    }
    let ir = cat(4, kc[2], 0, 1, &[])?;
    let month = ir[1] as u32 as i32;
    let day = (ir[1] >> 32) as u32 as i32;
    let time = ir[2] as i64;
    Ok(
        normalize_interval(month, day, time, ir[0] == 0, neg).map(|(m, d, tm)| PgInterval {
            time: tm,
            day: d,
            month: m,
        }),
    )
}
pub fn strip_period_interval(
    e: u64,
    p: *const CScopePlan,
    iv_out: &mut PgInterval,
    mut iv_var_out: Option<&mut u64>,
    mut neg_out: Option<&mut bool>,
    shifted: &mut bool,
) -> Result<u64, SiftError> {
    *iv_out = ZERO_INTERVAL;
    if let Some(ref mut v) = iv_var_out {
        **v = 0;
    }
    if let Some(ref mut ng) = neg_out {
        **ng = false;
    }
    *shifted = false;
    let orig = e;
    let (mut t, mut cur) = strip_relabel(e)?;
    if cur == 0 {
        return Ok(0);
    }
    let mut outer_fn = 0u32;
    if t == 4 {
        let fe = scope_pg::node_fields(cur, 0, 2)?;
        if list_len(fe[0])? == 1
            && (fe[1] as u32 == F_DATE_TIMESTAMP || fe[1] as u32 == F_DATE_TIMESTAMPTZ)
        {
            outer_fn = fe[1] as u32;
            let (nt, nc) = strip_relabel(list_nth(fe[0], 0)?)?;
            t = nt;
            cur = nc;
        }
    }
    if cur == 0 || t != 3 {
        return Ok(orig);
    }
    let op = scope_pg::node_fields(cur, 0, 1)?;
    if list_len(op[0])? != 2 {
        return Ok(orig);
    }
    let func_id = if op[2] != 0 {
        op[2] as u32
    } else {
        scope_pg::expression(op[1], 0, 19)?[0] as u32
    };
    let Some((arg_second, neg)) = classify_period_interval_op(outer_fn, func_id) else {
        return Ok(orig);
    };
    let a0 = list_nth(op[0], 0)?;
    let a1 = list_nth(op[0], 1)?;
    let (arg, iv_node) = if arg_second { (a1, a0) } else { (a0, a1) };
    if let Some(iv) = const_interval_val(iv_node, neg)? {
        *iv_out = iv;
        *shifted = true;
        return Ok(strip_relabel(arg)?.1);
    }
    if let Some(iv_var_slot) = iv_var_out {
        let (it, ivn) = strip_relabel(iv_node)?;
        if it == 1 {
            let v0 = scope_pg::variable(ivn, 0)?;
            let v1 = scope_pg::variable(ivn, 1)?;
            let rel_ok = if p.is_null() {
                true
            } else {
                let pr = unsafe { (*p).period_rel };
                !pr.is_null() && v0[0] == scope_pg::relation(p2u(pr), 0)?[0]
            };
            if v0[2] == 0 && (v0[1] as i16) > 0 && v1[0] as u32 == OID_INTERVAL && rel_ok {
                *iv_var_slot = ivn;
                if let Some(ng) = neg_out {
                    *ng = neg;
                }
                *shifted = true;
                return Ok(strip_relabel(arg)?.1);
            }
        }
    }
    Ok(0)
}
pub fn expr_grain(e: *const c_void) -> Result<u32, SiftError> {
    let mut inner = strip_relabel(p2u(e))?.1;
    let mut iv = ZERO_INTERVAL;
    let (mut iv_var, mut neg, mut shifted) = (0u64, false, false);
    if inner != 0 {
        inner = strip_period_interval(
            inner,
            ptr::null(),
            &mut iv,
            Some(&mut iv_var),
            Some(&mut neg),
            &mut shifted,
        )?;
    }
    if inner == 0 {
        return Ok(0);
    }
    if !shifted {
        inner = scope_pg::expression(inner, 0, 50)?[0];
    }
    if tag(inner)? == 4 {
        let fe = scope_pg::node_fields(inner, 0, 2)?;
        if list_len(fe[0])? == 1
            && (fe[1] as u32 == F_DATE_TIMESTAMP || fe[1] as u32 == F_DATE_TIMESTAMPTZ)
        {
            inner = strip_relabel(list_nth(fe[0], 0)?)?.1;
        }
    }
    if tag(inner)? == 4 {
        let fe = scope_pg::node_fields(inner, 0, 2)?;
        if list_len(fe[0])? >= 2
            && let Some(g) = parse_grain_node(list_nth(fe[0], 0)?)?
        {
            return Ok(u32::from(g));
        }
    }
    Ok(0)
}
pub fn expr_has_time_var(p: *const CScopePlan, n: u64) -> Result<bool, SiftError> {
    let t = tag(n)?;
    if t == 1 {
        return Ok(index_col(p, u2p(n))? == unsafe { (*p).layout.time_col });
    }
    if t == 4 {
        let args = scope_pg::node_fields(n, 0, 2)?[0];
        let nargs = list_len(args)?;
        if nargs == 1 {
            return expr_has_time_var(p, strip_relabel(list_nth(args, 0)?)?.1);
        }
        if nargs == 2 || nargs == 3 {
            return expr_has_time_var(p, strip_relabel(list_nth(args, 1)?)?.1);
        }
    }
    Ok(false)
}
pub fn unwrap_time_expr(
    p: *const CScopePlan,
    l_io: &mut u64,
    r_io: &mut u64,
    strat_io: &mut i32,
) -> Result<Option<(u64, i32)>, SiftError> {
    unsafe {
        if tag(*l_io)? != 4 {
            return Ok(None);
        }
        let fe = scope_pg::node_fields(*l_io, 0, 2)?;
        let nargs = list_len(fe[0])?;
        let time_col = (*p).layout.time_col;
        if nargs == 1 {
            let (at, arg) = strip_relabel(list_nth(fe[0], 0)?)?;
            if at != 1 || index_col(p, u2p(arg))? != time_col {
                return Ok(None);
            }
            let fn_id = fe[1] as u32;
            if fn_id == F_TIMESTAMP_DATE && scope_pg::variable(arg, 1)?[0] as u32 == OID_DATE {
                if *strat_io == 3 {
                    return Ok(None);
                }
                *l_io = arg;
                return Ok(Some((0, 0)));
            }
            if (fn_id == F_DATE_TIMESTAMP || fn_id == F_DATE_TIMESTAMPTZ)
                && expr_type_mod_coll(*r_io)?.0 == OID_DATE
            {
                let is_c = tag(*r_io)? == 2;
                let (is_n, d) = if is_c {
                    let kc = scope_pg::constant(*r_io, 0)?;
                    (kc[0] != 0, if kc[0] == 0 { kc[2] as i32 } else { 0 })
                } else {
                    (false, 0)
                };
                let u = unwrap_date_cast_bound(*strat_io, is_c, is_n, d);
                if !u.ok {
                    return Ok(None);
                }
                *strat_io = u.new_strat;
                if u.replace_rhs_with_date {
                    *r_io = make_time_const(OID_DATE, i64::from(u.new_rhs_date))?;
                }
                let hi = if u.has_hi {
                    (make_time_const(OID_DATE, i64::from(u.hi_date))?, u.hi_strat)
                } else {
                    (0, 0)
                };
                *l_io = arg;
                return Ok(Some(hi));
            }
            return Ok(None);
        }
        if (nargs == 2 || nargs == 3)
            && cat(3, fe[1], 8, 1, &[])?[0] as u32 == PG_CATALOG_NS
            && crate::guard::cstr_or_empty(u2p::<c_char>(cat(3, fe[1], 7, 1, &[])?[0]))
                == "date_trunc"
            && tag(*r_io)? == 2
        {
            let rc = scope_pg::constant(*r_io, 0)?;
            let Some(grain) = (if rc[0] == 0 {
                parse_grain_node(list_nth(fe[0], 0)?)?
            } else {
                None
            }) else {
                return Ok(None);
            };
            let (at, arg) = strip_relabel(list_nth(fe[0], 1)?)?;
            if at != 1 || index_col(p, u2p(arg))? != time_col {
                return Ok(None);
            }
            let zone_utc = if nargs == 3 {
                let z = list_nth(fe[0], 2)?;
                tag(z)? == 2 && {
                    let zc = scope_pg::constant(z, 0)?;
                    zc[0] == 0 && text_datum_to_string(zc[2])?.eq_ignore_ascii_case("UTC")
                }
            } else {
                false
            };
            let u = unwrap_date_trunc_bound(
                nargs,
                scope_pg::variable(arg, 1)?[0] as u32,
                rc[1] as u32,
                rc[2] as i64,
                grain,
                *strat_io,
                zone_utc,
            );
            if !u.ok {
                return Ok(None);
            }
            *l_io = arg;
            *r_io = make_time_const(rc[1] as u32, u.lo_val)?;
            *strat_io = u.lo_strat;
            let hi = if u.has_hi {
                (make_time_const(rc[1] as u32, u.hi_val)?, u.hi_strat)
            } else {
                (0, 0)
            };
            return Ok(Some(hi));
        }
        Ok(None)
    }
}
pub fn append_range_bound(
    p: *mut CScopePlan,
    l: u64,
    mut lo_node: u64,
    mut lo_strat: i32,
    mut hi_node: u64,
    mut hi_strat: i32,
) -> Result<bool, SiftError> {
    let (mut l_lo, mut l_hi) = (l, l);
    if tag(l_lo)? != 1 {
        let Some((eh0, _)) = unwrap_time_expr(p, &mut l_lo, &mut lo_node, &mut lo_strat)? else {
            return Ok(false);
        };
        let Some((eh1, _)) = unwrap_time_expr(p, &mut l_hi, &mut hi_node, &mut hi_strat)? else {
            return Ok(false);
        };
        if eh0 != 0 || eh1 != 0 || !expr_eq(l_lo, l_hi)? {
            return Ok(false);
        }
    }
    let pl = unsafe { &mut *p };
    let l_ty = if tag(l_lo)? == 1 {
        scope_pg::variable(l_lo, 1)?[0] as u32
    } else {
        return Ok(false);
    };
    if !time_type_ok(l_ty)
        || index_col(p, u2p(l_lo))? != pl.layout.time_col
        || !time_type_ok(expr_type_mod_coll(lo_node)?.0)
        || !time_type_ok(expr_type_mod_coll(hi_node)?.0)
    {
        return Ok(false);
    }
    pl.spec.time_type = l_ty;
    pl.lo_exprs = u2p(lappend(p2u(pl.lo_exprs), lo_node)?);
    pl.lo_strats = u2p(lappend_int(p2u(pl.lo_strats), lo_strat)?);
    pl.hi_exprs = u2p(lappend(p2u(pl.hi_exprs), hi_node)?);
    pl.hi_strats = u2p(lappend_int(p2u(pl.hi_strats), hi_strat)?);
    Ok(true)
}
pub fn compile_range_qual(
    p: *mut CScopePlan,
    op_node: u64,
    mut l: u64,
    mut r: u64,
) -> Result<bool, SiftError> {
    let op = scope_pg::node_fields(op_node, 0, 1)?;
    let fn_id = if op[2] != 0 {
        op[2] as u32
    } else {
        scope_pg::expression(op[1], 0, 19)?[0] as u32
    };
    if fn_id != F_ELEM_CONTAINED_BY_RANGE && fn_id != F_RANGE_CONTAINS_ELEM {
        return Ok(false);
    }
    if fn_id == F_RANGE_CONTAINS_ELEM {
        core::mem::swap(&mut l, &mut r);
    }
    if !expr_has_time_var(p, l)? || tag(r)? != 2 {
        return Ok(false);
    }
    let rc = scope_pg::constant(r, 0)?;
    let rtype = rc[1] as u32;
    if rtype != OID_DATERANGE && rtype != OID_TSRANGE && rtype != OID_TSTZRANGE {
        return Ok(false);
    }
    let elem_type = cat(4, u64::from(rtype), 5, 3, &[0, 0])?[0] as u32;
    if !time_type_ok(elem_type) || expr_type_mod_coll(l)?.0 != elem_type {
        return Ok(false);
    }
    if rc[0] != 0 {
        let nl0 = cat(1, u64::from(elem_type), 2, 0, &[u64::MAX, 0])?[0];
        let nl1 = cat(1, u64::from(elem_type), 2, 0, &[u64::MAX, 0])?[0];
        return append_range_bound(p, l, nl0, 4, nl1, 1);
    }
    let rr = cat(4, u64::from(rtype), 5, 3, &[rc[2], 1])?;
    let is_date = elem_type == OID_DATE;
    let fl = rr[1];
    let empty = (fl & 1) != 0;
    let lo_inf = (fl & 2) != 0;
    let lo_inc = (fl & 4) != 0;
    let hi_inf = (fl & 8) != 0;
    let hi_inc = (fl & 16) != 0;
    let lv = if is_date {
        i64::from(rr[2] as i32)
    } else {
        rr[2] as i64
    };
    let hv = if is_date {
        i64::from(rr[3] as i32)
    } else {
        rr[3] as i64
    };
    let ev = eval_range_bounds(is_date, empty, lo_inf, lo_inc, lv, hi_inf, hi_inc, hv);
    if !ev.ok {
        return Ok(false);
    }
    if ev.is_empty {
        let nl0 = cat(1, u64::from(elem_type), 2, 0, &[u64::MAX, 0])?[0];
        let nl1 = cat(1, u64::from(elem_type), 2, 0, &[u64::MAX, 0])?[0];
        return append_range_bound(p, l, nl0, ev.lo_strat, nl1, ev.hi_strat);
    }
    let lc = make_time_const(elem_type, ev.lo)?;
    let hc = make_time_const(elem_type, ev.hi)?;
    append_range_bound(p, l, lc, ev.lo_strat, hc, ev.hi_strat)
}
pub fn compile_window_qual(p: *mut CScopePlan, op_node: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let op = scope_pg::node_fields(p2u(op_node), 0, 1)?;
        let time_col = (*p).layout.time_col;
        if list_len(op[0])? != 2 || time_col == 0 {
            return Ok(false);
        }
        let mut l = strip_relabel(list_nth(op[0], 0)?)?.1;
        let mut r = strip_relabel(list_nth(op[0], 1)?)?.1;
        if l == 0 || r == 0 {
            return Ok(false);
        }
        if compile_range_qual(p, p2u(op_node), l, r)? {
            return Ok(true);
        }
        let mut opno = op[1] as u32;
        if !expr_has_time_var(p, l)? && expr_has_time_var(p, r)? {
            core::mem::swap(&mut l, &mut r);
            opno = scope_pg::expression(u64::from(opno), 0, 20)?[0] as u32;
        }
        if opno == 0 || !time_type_ok(expr_type_mod_coll(r)?.0) || !runtime_stable_expr(u2p(r))? {
            return Ok(false);
        }
        let l_ty = expr_type_mod_coll(l)?.0;
        let mut strat = scope_pg::expression(
            u64::from(opno),
            scope_pg::expression(u64::from(l_ty), 0, 24)?[0],
            23,
        )?[0] as i32;
        if strat == 0 && tag(l)? == 1 {
            strat = scope_pg::expression(u64::from(opno), u64::from(opfamily(p, time_col)?), 23)?[0]
                as i32;
        }
        if !matches!(strat, 1 | 2 | 4 | 5) && !(strat == 3 && tag(l)? != 1) {
            return Ok(false);
        }
        let (mut hi_r, mut hi_strat) = (0u64, 0i32);
        if tag(l)? != 1 {
            let Some((hr, hs)) = unwrap_time_expr(p, &mut l, &mut r, &mut strat)? else {
                return Ok(false);
            };
            hi_r = hr;
            hi_strat = hs;
        }
        if tag(l)? != 1 {
            return Ok(false);
        }
        let vty = scope_pg::variable(l, 1)?[0] as u32;
        if !time_type_ok(vty)
            || index_col(p, u2p(l))? != time_col
            || !time_type_ok(expr_type_mod_coll(r)?.0)
        {
            return Ok(false);
        }
        let pl = &mut *p;
        pl.spec.time_type = vty;
        let base_strat = strat & !SCOPE_BOUND_UTC_ONLY;
        if base_strat == 4 || base_strat == 5 {
            pl.lo_exprs = u2p(lappend(p2u(pl.lo_exprs), r)?);
            pl.lo_strats = u2p(lappend_int(p2u(pl.lo_strats), strat)?);
        } else {
            pl.hi_exprs = u2p(lappend(p2u(pl.hi_exprs), r)?);
            pl.hi_strats = u2p(lappend_int(p2u(pl.hi_strats), strat)?);
        }
        if hi_r != 0 {
            pl.hi_exprs = u2p(lappend(p2u(pl.hi_exprs), hi_r)?);
            pl.hi_strats = u2p(lappend_int(p2u(pl.hi_strats), hi_strat)?);
        }
        Ok(true)
    }
}
pub fn month_group(p: *mut CScopePlan, g: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.layout.time_col == 0 || !pl.month_expr.is_null() {
            return Ok(false);
        }
        let mut iv = ZERO_INTERVAL;
        let (mut iv_var, mut neg_iv, mut shifted) = (0u64, false, false);
        let mut inner = strip_period_interval(
            p2u(g),
            p,
            &mut iv,
            Some(&mut iv_var),
            Some(&mut neg_iv),
            &mut shifted,
        )?;
        if inner == 0 {
            return Ok(false);
        }
        if !shifted {
            inner = scope_pg::expression(inner, 0, 50)?[0];
        }
        let mut outer_is_date = false;
        if tag(inner)? == 4 {
            let fe = scope_pg::node_fields(inner, 0, 2)?;
            if list_len(fe[0])? == 1
                && (fe[1] as u32 == F_DATE_TIMESTAMP || fe[1] as u32 == F_DATE_TIMESTAMPTZ)
            {
                outer_is_date = true;
                inner = list_nth(fe[0], 0)?;
            }
        }
        if tag(inner)? != 4 {
            return Ok(false);
        }
        let fe = scope_pg::node_fields(inner, 0, 2)?;
        let nargs = list_len(fe[0])?;
        if cat(3, fe[1], 8, 1, &[])?[0] as u32 != PG_CATALOG_NS
            || { crate::guard::cstr_or_empty(u2p::<c_char>(cat(3, fe[1], 7, 1, &[])?[0])) }
                != "date_trunc"
            || (nargs != 2 && nargs != 3)
        {
            return Ok(false);
        }
        let Some(grain) = parse_grain_node(list_nth(fe[0], 0)?)? else {
            return Ok(false);
        };
        let mut arg = list_nth(fe[0], 1)?;
        if nargs == 3 {
            let z = list_nth(fe[0], 2)?;
            if tag(z)? != 2 {
                return Ok(false);
            }
            let zc = scope_pg::constant(z, 0)?;
            if zc[0] != 0 || !text_datum_to_string(zc[2])?.eq_ignore_ascii_case("UTC") {
                return Ok(false);
            }
        }
        let mut cast_tz = false;
        if tag(arg)? == 4 {
            let afe = scope_pg::node_fields(arg, 0, 2)?;
            if list_len(afe[0])? == 1
                && (afe[1] as u32 == F_TIMESTAMP_DATE || afe[1] as u32 == F_TIMESTAMPTZ_DATE)
            {
                cast_tz = afe[1] as u32 == F_TIMESTAMPTZ_DATE;
                arg = list_nth(afe[0], 0)?;
            }
        }
        if tag(arg)? != 1 || index_col(p, u2p(arg))? != pl.layout.time_col {
            return Ok(false);
        }
        let vty = scope_pg::variable(arg, 1)?[0] as u32;
        let Some((month_utc, month_zoned)) = classify_month_group(
            nargs,
            outer_is_date,
            shifted,
            fe[2] as u32,
            vty,
            cast_tz,
            iv_var != 0,
            !pl.period_rel.is_null(),
            grain,
        ) else {
            return Ok(false);
        };
        pl.month_expr = g;
        pl.spec.by_month = true;
        pl.spec.time_type = vty;
        pl.spec.month_type = expr_type_mod_coll(p2u(g))?.0;
        pl.spec.month_utc = month_utc;
        pl.spec.month_zoned = month_zoned;
        pl.spec.month_shifted = shifted;
        pl.spec.shift_months = iv.month;
        pl.spec.shift_days = iv.day;
        pl.spec.shift_time = iv.time;
        pl.period_shift_var = u2p(iv_var);
        pl.period_shift_neg = neg_iv;
        Ok(true)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scope_expr_grain(e: *const c_void) -> u32 {
    unsafe { scope_pg_call(0, || expr_grain(e)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_shift_ts_safe(ts: i64, iv: PgInterval, out: *mut i64) -> c_int {
    match shift_ts_safe(ts, iv.month, iv.day, iv.time) {
        Some(v) => {
            unsafe { sift_pg_base::guard::write_opt(out, v) };
            1
        }
        None => 0,
    }
}
pub fn window_extract_bound(
    e: *const c_void,
    strat: i32,
) -> Result<crate::plan::scope::window::SiftRsWindowBound, SiftError> {
    let mut out = crate::plan::scope::window::SiftRsWindowBound {
        val: 0,
        btype: 0,
        strat,
        is_const: false,
        is_null: false,
    };
    if !e.is_null() && tag(p2u(e))? == 2 {
        let kc = scope_pg::constant(p2u(e), 0)?;
        out.is_const = true;
        out.is_null = kc[0] != 0;
        out.btype = kc[1] as u32;
        if kc[0] == 0 {
            out.val = if out.btype == OID_DATE {
                i64::from(kc[2] as i32)
            } else {
                kc[2] as i64
            };
        }
    }
    Ok(out)
}
#[allow(unused)]
pub fn period_label_type_ok_pg(typid: u32, coll: u32) -> Result<bool, SiftError> {
    let coll_ok = coll == 0 || scope_pg::expression(u64::from(coll), 0, 29)?[0] != 0;
    Ok(period_label_type_ok(typid, coll_ok))
}
#[allow(unused)]
pub fn norm_span_pure(
    time_type: u32,
    lo: TimeBound,
    hi: TimeBound,
    empty: bool,
) -> (SpanNorm, TimeSpan) {
    norm_span(TimeSpan { lo, hi, empty }, time_type)
}
#[allow(unused)]
pub fn key_var_check_unused(p: *const CScopePlan, n: *const c_void) -> Result<bool, SiftError> {
    key_var(p, n)
}
