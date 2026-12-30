use super::*;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::window;
use core::mem;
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
    let ir = tail::copy_interval(kc[2])?;
    let month = ir.1 as u32 as i32;
    let day = (ir.1 >> 32) as u32 as i32;
    let time = ir.2 as i64;
    Ok(
        normalize_interval(month, day, time, ir.0 == 0, neg).map(|(m, d, tm)| PgInterval {
            time: tm,
            day: d,
            month: m,
        }),
    )
}
pub fn const_day_int_val(n: u64, neg: bool) -> Result<Option<PgInterval>, SiftError> {
    let (t, bare) = strip_relabel(n)?;
    if t != 2 {
        return Ok(None);
    }
    let kc = scope_pg::constant(bare, 0)?;
    if kc[0] != 0 || kc[1] as u32 != OID_INT4 {
        return Ok(None);
    }
    Ok(
        normalize_interval(0, kc[2] as i32, 0, false, neg).map(|(m, d, tm)| PgInterval {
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
    mut iv_var_out: Option<&mut *mut sift_abi::PgNode>,
    mut neg_out: Option<&mut bool>,
    shifted: &mut bool,
) -> Result<u64, SiftError> {
    *iv_out = ZERO_INTERVAL;
    if let Some(ref mut v) = iv_var_out {
        **v = core::ptr::null_mut();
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
        let fe = nodes::func_expr_fields(cur)?;
        if list_len(fe.0)? == 1
            && (fe.1 as u32 == F_DATE_TIMESTAMP || fe.1 as u32 == F_DATE_TIMESTAMPTZ)
        {
            outer_fn = fe.1 as u32;
            let (nt, nc) = strip_relabel(list_nth(fe.0, 0)?)?;
            t = nt;
            cur = nc;
        }
    }
    if cur == 0 || t != 3 {
        return Ok(orig);
    }
    let op = nodes::op_expr_fields(cur)?;
    if list_len(op.0)? != 2 {
        return Ok(orig);
    }
    let func_id = if op.2 != 0 {
        op.2 as u32
    } else {
        nodes::operator_info(op.1)? as u32
    };
    let Some((arg_second, neg)) = classify_period_interval_op(outer_fn, func_id) else {
        return Ok(orig);
    };
    let a0 = list_nth(op.0, 0)?;
    let a1 = list_nth(op.0, 1)?;
    let (arg, iv_node) = if arg_second { (a1, a0) } else { (a0, a1) };
    let is_day_int = is_period_day_int_op(func_id);
    let const_iv = if is_day_int {
        const_day_int_val(iv_node, neg)?
    } else {
        const_interval_val(iv_node, neg)?
    };
    if let Some(iv) = const_iv {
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
                !pr.is_null() && v0[0] == scope_pg::relation_base(pr.cast())?.0
            };
            let want_ty = if is_day_int { OID_INT4 } else { OID_INTERVAL };
            if v0[2] == 0 && (v0[1] as i16) > 0 && v1[0] as u32 == want_ty && rel_ok {
                *iv_var_slot = ivn as usize as *mut sift_abi::PgNode;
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
pub fn expr_grain(e: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    let mut inner = strip_relabel((e.cast_mut()) as usize as u64)?.1;
    let mut iv = ZERO_INTERVAL;
    let (mut iv_var, mut neg, mut shifted) =
        (core::ptr::null_mut::<sift_abi::PgNode>(), false, false);
    if inner != 0 {
        inner = strip_period_interval(
            inner,
            ptr::null(),
            &mut iv,
            Some(unsafe { &mut *(&raw mut iv_var).cast() }),
            Some(&mut neg),
            &mut shifted,
        )?;
    }
    if inner == 0 {
        return Ok(0);
    }
    if !shifted {
        inner = nodes::strip_zero_interval(inner)?;
    }
    if tag(inner)? == 4 {
        let fe = nodes::func_expr_fields(inner)?;
        if list_len(fe.0)? == 1
            && (fe.1 as u32 == F_DATE_TIMESTAMP || fe.1 as u32 == F_DATE_TIMESTAMPTZ)
        {
            inner = strip_relabel(list_nth(fe.0, 0)?)?.1;
        }
    }
    if tag(inner)? == 4 {
        let fe = nodes::func_expr_fields(inner)?;
        if list_len(fe.0)? >= 2
            && let Some(g) = parse_grain_node(list_nth(fe.0, 0)?)?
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
        let args = nodes::func_expr_fields(n)?.0;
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
        let fe = nodes::func_expr_fields(*l_io)?;
        let nargs = list_len(fe.0)?;
        let time_col = (*p).layout.time_col;
        if nargs == 1 {
            let (at, arg) = strip_relabel(list_nth(fe.0, 0)?)?;
            if at != 1 || index_col(p, u2p(arg))? != time_col {
                return Ok(None);
            }
            let fn_id = fe.1 as u32;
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
            && tail::function_info(fe.1)? as u32 == PG_CATALOG_NS
            && crate::guard::cstr_or_empty(tail::function_name(fe.1)?.cast::<c_char>())
                == "date_trunc"
            && tag(*r_io)? == 2
        {
            let rc = scope_pg::constant(*r_io, 0)?;
            let Some(grain) = (if rc[0] == 0 {
                parse_grain_node(list_nth(fe.0, 0)?)?
            } else {
                None
            }) else {
                return Ok(None);
            };
            let (at, arg) = strip_relabel(list_nth(fe.0, 1)?)?;
            if at != 1 || index_col(p, u2p(arg))? != time_col {
                return Ok(None);
            }
            let zone_utc = if nargs == 3 {
                let z = list_nth(fe.0, 2)?;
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
        if eh0 != 0
            || eh1 != 0
            || !expr_eq(
                l_lo as usize as *mut sift_abi::PgNode,
                l_hi as usize as *mut sift_abi::PgNode,
            )?
        {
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
    pl.lo_exprs = u2p(lappend((pl.lo_exprs) as usize as u64, lo_node)?);
    pl.lo_strats = lappend_int(pl.lo_strats.cast(), lo_strat)?.cast();
    pl.hi_exprs = u2p(lappend((pl.hi_exprs) as usize as u64, hi_node)?);
    pl.hi_strats = lappend_int(pl.hi_strats.cast(), hi_strat)?.cast();
    Ok(true)
}
pub fn compile_range_qual(
    p: *mut CScopePlan,
    op_node: *mut sift_abi::PgNode,
    mut l: u64,
    mut r: u64,
) -> Result<bool, SiftError> {
    let op = nodes::op_expr_fields((op_node) as usize as u64)?;
    let fn_id = if op.2 != 0 {
        op.2 as u32
    } else {
        nodes::operator_info(op.1)? as u32
    };
    if fn_id != F_ELEM_CONTAINED_BY_RANGE && fn_id != F_RANGE_CONTAINS_ELEM {
        return Ok(false);
    }
    if fn_id == F_RANGE_CONTAINS_ELEM {
        mem::swap(&mut l, &mut r);
    }
    if !expr_has_time_var(p, l)? || tag(r)? != 2 {
        return Ok(false);
    }
    let rc = scope_pg::constant(r, 0)?;
    let rtype = rc[1] as u32;
    if rtype != OID_DATERANGE && rtype != OID_TSRANGE && rtype != OID_TSTZRANGE {
        return Ok(false);
    }
    let elem_type = tail::type_cache(u64::from(rtype))? as u32;
    if !time_type_ok(elem_type) || expr_type_mod_coll(l)?.0 != elem_type {
        return Ok(false);
    }
    if rc[0] != 0 {
        let nl0 = cat::null_const(u64::from(elem_type), u64::MAX, 0)?;
        let nl1 = cat::null_const(u64::from(elem_type), u64::MAX, 0)?;
        return append_range_bound(p, l, nl0, 4, nl1, 1);
    }
    let rr = tail::range_bounds(u64::from(rtype), rc[2])?;
    let is_date = elem_type == OID_DATE;
    let fl = rr.0;
    let empty = (fl & 1) != 0;
    let lo_inf = (fl & 2) != 0;
    let lo_inc = (fl & 4) != 0;
    let hi_inf = (fl & 8) != 0;
    let hi_inc = (fl & 16) != 0;
    let lv = if is_date {
        i64::from(rr.1 as i32)
    } else {
        rr.1 as i64
    };
    let hv = if is_date {
        i64::from(rr.2 as i32)
    } else {
        rr.2 as i64
    };
    let ev = eval_range_bounds(is_date, empty, lo_inf, lo_inc, lv, hi_inf, hi_inc, hv);
    if !ev.ok {
        return Ok(false);
    }
    if ev.is_empty {
        let nl0 = cat::null_const(u64::from(elem_type), u64::MAX, 0)?;
        let nl1 = cat::null_const(u64::from(elem_type), u64::MAX, 0)?;
        return append_range_bound(p, l, nl0, ev.lo_strat, nl1, ev.hi_strat);
    }
    let lc = make_time_const(elem_type, ev.lo)?;
    let hc = make_time_const(elem_type, ev.hi)?;
    append_range_bound(p, l, lc, ev.lo_strat, hc, ev.hi_strat)
}
pub fn compile_window_qual(
    p: *mut CScopePlan,
    op_node: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        let op = nodes::op_expr_fields((op_node) as usize as u64)?;
        let time_col = (*p).layout.time_col;
        if list_len(op.0)? != 2 || time_col == 0 {
            return Ok(false);
        }
        let mut l = strip_relabel(list_nth(op.0, 0)?)?.1;
        let mut r = strip_relabel(list_nth(op.0, 1)?)?.1;
        if l == 0 || r == 0 {
            return Ok(false);
        }
        if compile_range_qual(p, op_node, l, r)? {
            return Ok(true);
        }
        let mut opno = op.1 as u32;
        if !expr_has_time_var(p, l)? && expr_has_time_var(p, r)? {
            mem::swap(&mut l, &mut r);
            opno = nodes::operator_commutator(u64::from(opno))? as u32;
        }
        if opno == 0 || !time_type_ok(expr_type_mod_coll(r)?.0) || !runtime_stable_expr(u2p(r))? {
            return Ok(false);
        }
        let l_ty = expr_type_mod_coll(l)?.0;
        let mut strat =
            nodes::operator_strategy(u64::from(opno), nodes::btree_family(u64::from(l_ty))?)?
                as i32;
        if strat == 0 && tag(l)? == 1 {
            strat = nodes::operator_strategy(u64::from(opno), u64::from(opfamily(p, time_col)?))?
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
            pl.lo_exprs = u2p(lappend((pl.lo_exprs) as usize as u64, r)?);
            pl.lo_strats = lappend_int(pl.lo_strats.cast(), strat)?.cast();
        } else {
            pl.hi_exprs = u2p(lappend((pl.hi_exprs) as usize as u64, r)?);
            pl.hi_strats = lappend_int(pl.hi_strats.cast(), strat)?.cast();
        }
        if hi_r != 0 {
            pl.hi_exprs = u2p(lappend((pl.hi_exprs) as usize as u64, hi_r)?);
            pl.hi_strats = lappend_int(pl.hi_strats.cast(), hi_strat)?.cast();
        }
        Ok(true)
    }
}
pub fn month_group(p: *mut CScopePlan, g: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        let pl = &mut *p;
        if pl.layout.time_col == 0 || !pl.month_expr.is_null() {
            return Ok(false);
        }
        let mut iv = ZERO_INTERVAL;
        let (mut iv_var, mut neg_iv, mut shifted) =
            (core::ptr::null_mut::<sift_abi::PgNode>(), false, false);
        let mut inner = strip_period_interval(
            (g) as usize as u64,
            p,
            &mut iv,
            Some(&mut *(&raw mut iv_var).cast()),
            Some(&mut neg_iv),
            &mut shifted,
        )?;
        if inner == 0 {
            return Ok(false);
        }
        if !shifted {
            inner = nodes::strip_zero_interval(inner)?;
        }
        let mut outer_is_date = false;
        if tag(inner)? == 4 {
            let fe = nodes::func_expr_fields(inner)?;
            if list_len(fe.0)? == 1
                && (fe.1 as u32 == F_DATE_TIMESTAMP || fe.1 as u32 == F_DATE_TIMESTAMPTZ)
            {
                outer_is_date = true;
                inner = list_nth(fe.0, 0)?;
            }
        }
        if tag(inner)? != 4 {
            return Ok(false);
        }
        let fe = nodes::func_expr_fields(inner)?;
        let nargs = list_len(fe.0)?;
        if tail::function_info(fe.1)? as u32 != PG_CATALOG_NS
            || { crate::guard::cstr_or_empty(tail::function_name(fe.1)?.cast::<c_char>()) }
                != "date_trunc"
            || (nargs != 2 && nargs != 3)
        {
            return Ok(false);
        }
        let Some(grain) = parse_grain_node(list_nth(fe.0, 0)?)? else {
            return Ok(false);
        };
        let mut arg = list_nth(fe.0, 1)?;
        if nargs == 3 {
            let z = list_nth(fe.0, 2)?;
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
            let afe = nodes::func_expr_fields(arg)?;
            if list_len(afe.0)? == 1
                && (afe.1 as u32 == F_TIMESTAMP_DATE || afe.1 as u32 == F_TIMESTAMPTZ_DATE)
            {
                cast_tz = afe.1 as u32 == F_TIMESTAMPTZ_DATE;
                arg = list_nth(afe.0, 0)?;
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
            fe.2 as u32,
            vty,
            cast_tz,
            !iv_var.is_null(),
            !pl.period_rel.is_null(),
            grain,
        ) else {
            return Ok(false);
        };
        pl.month_expr = g.cast();
        pl.spec.by_month = true;
        pl.spec.time_type = vty;
        pl.spec.month_type = expr_type_mod_coll((g) as usize as u64)?.0;
        pl.spec.month_utc = month_utc;
        pl.spec.month_zoned = month_zoned;
        pl.spec.month_shifted = shifted;
        pl.spec.shift_months = iv.month;
        pl.spec.shift_days = iv.day;
        pl.spec.shift_time = iv.time;
        pl.period_shift_var = iv_var.cast_const().cast();
        pl.period_shift_neg = neg_iv;
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_agg_scope_expr_grain(e: *const sift_abi::PgNode) -> u32 {
    unsafe { scope_pg_call(0, || expr_grain(e.cast())) }
}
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
    e: *const sift_abi::PgNode,
    strat: i32,
) -> Result<window::SiftRsWindowBound, SiftError> {
    let mut out = window::SiftRsWindowBound {
        val: 0,
        btype: 0,
        strat,
        is_const: false,
        is_null: false,
    };
    if !e.is_null() && tag((e.cast_mut()) as usize as u64)? == 2 {
        let kc = scope_pg::constant((e.cast_mut()) as usize as u64, 0)?;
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
pub fn window_grain_buckets(p: &CScopePlan) -> Result<Option<f64>, SiftError> {
    use sift_scope_plan::window::{
        BOUND_UTC_ONLY, GRAIN_DAY, GRAIN_MONTH, GRAIN_QUARTER, GRAIN_WEEK, GRAIN_YEAR,
        OID_TIMESTAMPTZ, USECS_PER_DAY, pg_days_to_ymd,
    };
    if !p.spec.by_month || p.month_expr.is_null() || !p.spec.ranged {
        return Ok(None);
    }
    let nlo = p.spec.nlo.max(0) as usize;
    let nhi = p.spec.nhi.max(0) as usize;
    if nlo == 0 || nhi == 0 || p.spec.bound_strat.is_null() {
        return Ok(None);
    }
    let np = p.spec.nperiods.max(1) as usize;
    let strats = unsafe { crate::guard::opt_slice(p.spec.bound_strat, nlo + nhi) };
    let grain = expr_grain(p.month_expr.cast_const().cast())? as u8;
    let mut max_buckets = 1i64;
    for pi in 0..np {
        let mut lo_day = i64::MIN;
        let mut hi_day = i64::MAX;
        for (i, &st) in strats.iter().enumerate().take(nlo) {
            let Some(e) =
                (unsafe { sift_pg_base::pg::ast::list_nth::<sift_abi::PgNode>(p.lo_exprs.cast(), pi * nlo + i) })
            else {
                return Ok(None);
            };
            let b = window_extract_bound(e.cast_const(), st)?;
            if !b.is_const || b.is_null {
                return Ok(None);
            }
            let base = b.strat & !BOUND_UTC_ONLY;
            let d = match b.btype {
                OID_DATE => {
                    if b.val == i64::from(i32::MIN) || b.val == i64::from(i32::MAX) {
                        return Ok(None);
                    }
                    let Some(d) = b.val.checked_add(i64::from(base == 5)) else {
                        return Ok(None);
                    };
                    d
                }
                OID_TIMESTAMP | OID_TIMESTAMPTZ => {
                    if b.val == i64::MIN || b.val == i64::MAX {
                        return Ok(None);
                    }
                    b.val
                        .checked_add(i64::from(base == 5))
                        .map(|t| t.div_euclid(USECS_PER_DAY))
                        .unwrap_or(i64::MAX)
                }
                _ => return Ok(None),
            };
            lo_day = lo_day.max(d);
        }
        for i in 0..nhi {
            let Some(e) =
                (unsafe { sift_pg_base::pg::ast::list_nth::<sift_abi::PgNode>(p.hi_exprs.cast(), pi * nhi + i) })
            else {
                return Ok(None);
            };
            let b = window_extract_bound(e.cast_const(), strats[nlo + i])?;
            if !b.is_const || b.is_null {
                return Ok(None);
            }
            let base = b.strat & !BOUND_UTC_ONLY;
            let d = match b.btype {
                OID_DATE => {
                    if b.val == i64::from(i32::MIN) || b.val == i64::from(i32::MAX) {
                        return Ok(None);
                    }
                    let Some(d) = b.val.checked_add(i64::from(base == 2)) else {
                        return Ok(None);
                    };
                    d
                }
                OID_TIMESTAMP | OID_TIMESTAMPTZ => {
                    if b.val == i64::MIN || b.val == i64::MAX {
                        return Ok(None);
                    }
                    let Some(t) = b.val.checked_add(i64::from(base == 2)) else {
                        return Ok(None);
                    };
                    t.div_euclid(USECS_PER_DAY) + i64::from(t.rem_euclid(USECS_PER_DAY) != 0)
                }
                _ => return Ok(None),
            };
            hi_day = hi_day.min(d);
        }
        if lo_day == i64::MIN || hi_day == i64::MAX {
            return Ok(None);
        }
        let buckets = if hi_day <= lo_day {
            1
        } else {
            let end_day = hi_day - 1;
            match grain {
                GRAIN_DAY => (hi_day - lo_day).max(1),
                GRAIN_WEEK => ((hi_day - lo_day + 6) / 7).max(1),
                GRAIN_MONTH => {
                    let (ly, lm, _) = pg_days_to_ymd(lo_day);
                    let (hy, hm, _) = pg_days_to_ymd(end_day);
                    (i64::from(hy - ly) * 12 + i64::from(hm - lm) + 1).max(1)
                }
                GRAIN_QUARTER => {
                    let (ly, lm, _) = pg_days_to_ymd(lo_day);
                    let (hy, hm, _) = pg_days_to_ymd(end_day);
                    (i64::from(hy - ly) * 4 + i64::from((hm - 1) / 3 - (lm - 1) / 3) + 1).max(1)
                }
                GRAIN_YEAR => {
                    (i64::from(pg_days_to_ymd(end_day).0 - pg_days_to_ymd(lo_day).0) + 1).max(1)
                }
                _ => return Ok(None),
            }
        };
        max_buckets = max_buckets.max(buckets);
    }
    Ok(Some(max_buckets as f64))
}
