//! Static date, timestamp and interval range inference.

use sift_host::SiftError;

use super::*;

pub fn run_iso_date_cast_bounds(
    host: &impl BoundsHost,
    c: u64,
) -> Result<Option<(i32, i32, bool)>, SiftError> {
    let Some(arg) = host.is_coerce_via_io_date(c)? else {
        return Ok(None);
    };
    let (mut lo, mut hi, mut any) = (i32::MAX, i32::MIN, false);
    let mut widen = |(isnull, d): (bool, i32)| {
        if !isnull {
            (lo, hi, any) = (lo.min(d), hi.max(d), true);
        }
    };
    if let Some(c) = host.const_iso_date(arg)? {
        widen(c);
    } else if arg != 0 && host.node_tag(arg)? == TAG_CASEEXPR {
        let (cargs, defres) = host.case_info(arg)?;
        for i in 0..host.list_len(cargs)? {
            let res = host.casewhen_result(host.list_nth(cargs, i)?)?;
            let Some(c) = host.const_iso_date(res)? else {
                return Ok(None);
            };
            widen(c);
        }
        if defres != 0 {
            let Some(c) = host.const_iso_date(defres)? else {
                return Ok(None);
            };
            widen(c);
        }
    } else {
        return Ok(None);
    }
    Ok(Some((lo, hi, any)))
}

pub fn run_interval_day_bounds(
    host: &impl BoundsHost,
    n_raw: u64,
    rtable: u64,
    queries: u64,
) -> Result<Option<(i64, i64)>, SiftError> {
    let n = host.peel(n_raw)?;
    if n == 0 {
        return Ok(None);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_CONST {
        return host.const_interval_days(n);
    }
    if tag == TAG_VAR && rtable != 0 {
        let Some((vlists, att)) = host.cte_values_rows(n, rtable, queries)? else {
            return Ok(None);
        };
        if vlists == 0 || att < 1 {
            return Ok(None);
        }
        let mut mlo = i64::MAX;
        let mut mhi = i64::MIN;
        let mut any = false;
        for i in 0..host.list_len(vlists)? {
            let Some(cell) = values_cell(host, vlists, i, att)? else {
                return Ok(None);
            };
            if host.node_tag(cell)? != TAG_CONST {
                return Ok(None);
            }
            let (cty, cnull, _) = host.const_info(cell)?;
            if cty != INTERVALOID {
                return Ok(None);
            }
            if cnull {
                continue;
            }
            let Some((clo, chi)) = host.const_interval_days(cell)? else {
                return Ok(None);
            };
            mlo = mlo.min(clo);
            mhi = mhi.max(chi);
            any = true;
        }
        return Ok(Some(if any { (mlo, mhi) } else { (0, 0) }));
    }
    Ok(None)
}

pub fn date_in_range_depth(
    host: &impl BoundsHost,
    n_raw: u64,
    lo: i32,
    hi: i32,
    allow_inf: bool,
    quals: u64,
    rtable: u64,
    depth: i32,
) -> Result<bool, SiftError> {
    if depth > 4 {
        return Ok(false);
    }
    let n = host.peel(n_raw)?;
    if n == 0 {
        return Ok(false);
    }
    let (min_d, max_date_d, max_ts_d) = host.date_limits();
    let tag = host.node_tag(n)?;
    if tag == TAG_CASEEXPR {
        let (cargs, defres) = host.case_info(n)?;
        for i in 0..host.list_len(cargs)? {
            let res = host.casewhen_result(host.list_nth(cargs, i)?)?;
            if !date_in_range_depth(host, res, lo, hi, allow_inf, quals, rtable, depth + 1)? {
                return Ok(false);
            }
        }
        return Ok(defres == 0
            || date_in_range_depth(host, defres, lo, hi, allow_inf, quals, rtable, depth + 1)?);
    }
    if depth < 4
        && let Some((clo, chi, hd)) = run_iso_date_cast_bounds(host, n)?
    {
        return Ok(!hd || (clo >= lo && chi <= hi));
    }
    if tag == TAG_FUNCEXPR {
        let (fid, fargs) = host.func_info(n)?;
        if host.list_len(fargs)? == 1 && matches!(fid, F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP) {
            let tr = host.list_nth(fargs, 0)?;
            if host.node_tag(tr)? == TAG_FUNCEXPR {
                let (tfid, targs) = host.func_info(tr)?;
                if host.list_len(targs)? == 2 && matches!(tfid, F_DATE_TRUNC_TSTZ | F_DATE_TRUNC_TS)
                {
                    let back = host.trunc_unit_back_days(host.list_nth(targs, 0)?)?;
                    let ts_arg = host.peel(host.list_nth(targs, 1)?)?;
                    if back >= 0 && ts_arg != 0 && host.node_tag(ts_arg)? == TAG_FUNCEXPR {
                        let (afid, aargs) = host.func_info(ts_arg)?;
                        if host.list_len(aargs)? == 1
                            && matches!(afid, F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE)
                        {
                            let m = i64::from(afid == F_TIMESTAMPTZ_DATE);
                            let nlo = (i64::from(lo) + i64::from(back)).max(i64::from(min_d) + m);
                            let nhi = i64::from(hi).min(i64::from(max_ts_d) - m);
                            return Ok(nlo <= nhi
                                && date_in_range_depth(
                                    host,
                                    host.list_nth(aargs, 0)?,
                                    nlo as i32,
                                    nhi as i32,
                                    allow_inf,
                                    quals,
                                    rtable,
                                    depth + 1,
                                )?);
                        }
                    }
                }
            }
        }
    }
    if tag == TAG_CONST {
        let Some((isnull, is_nb, is_ne, d)) = host.const_date_info(n)? else {
            return Ok(false);
        };
        if isnull {
            return Ok(true);
        }
        return Ok(if is_nb || is_ne {
            allow_inf
        } else {
            d >= lo && d <= hi
        });
    }
    if let Some(today) = host.current_date_if_svf(n)? {
        return Ok(
            i64::from(today) - 3650 >= i64::from(lo) && i64::from(today) + 3650 <= i64::from(hi)
        );
    }
    if tag != TAG_VAR || host.expr_type(n)? != DATEOID {
        return Ok(false);
    }
    let mut dlo = min_d;
    let mut dhi = max_date_d;
    let mut no_lo_inf = false;
    let mut no_hi_inf = false;
    if rtable != 0
        && let Some((vlo, vhi, nb, ne)) = host.date_operand_bounds(n, rtable)?
    {
        if !allow_inf && (nb || ne) {
            return Ok(false);
        }
        if !nb && !ne && vlo >= lo && vhi <= hi {
            return Ok(true);
        }
        if !nb && !ne {
            dlo = dlo.max(vlo);
            dhi = dhi.min(vhi);
            no_lo_inf = true;
            no_hi_inf = true;
        }
    }
    if quals == 0 && !(no_lo_inf && no_hi_inf) {
        return Ok(false);
    }
    for c in host.flatten_and_quals(quals)? {
        let arm = |q| date_in_range_depth(host, n, lo, hi, allow_inf, q, rtable, depth + 1);
        if let Some(all) = or_arms_all(host, c, depth, arm)? {
            if all {
                return Ok(true);
            }
            continue;
        }
        if let Some((strat, other)) = host.cmp_bound_other(c, n, DATEOID)?
            && let Some((blo, bhi, nb, ne)) = host.date_operand_bounds(other, rtable)?
        {
            host.date_apply_strat(
                strat,
                blo,
                bhi,
                nb,
                ne,
                &mut no_lo_inf,
                &mut no_hi_inf,
                &mut dlo,
                &mut dhi,
            );
        }
    }
    Ok((allow_inf || (no_lo_inf && no_hi_inf)) && dlo <= dhi && dlo >= lo && dhi <= hi)
}

pub fn run_time_in_range(
    host: &impl BoundsHost,
    n_raw: u64,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: u64,
    rtable: u64,
) -> Result<bool, SiftError> {
    let n = host.peel(n_raw)?;
    if n == 0 {
        return Ok(false);
    }
    let (min_d, _, max_ts_d) = host.date_limits();
    let t = host.expr_type(n)?;
    let dlo = lo_us / USECS_PER_DAY + i64::from(lo_us % USECS_PER_DAY > 0);
    let dhi = hi_us / USECS_PER_DAY - i64::from(hi_us % USECS_PER_DAY < 0);
    if t == DATEOID {
        return Ok(dlo <= dhi
            && date_in_range_depth(
                host,
                n,
                dlo.max(i64::from(min_d)) as i32,
                dhi.min(i64::from(max_ts_d)) as i32,
                allow_inf,
                quals,
                rtable,
                0,
            )?);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_FUNCEXPR {
        let (fid, fargs) = host.func_info(n)?;
        if host.list_len(fargs)? == 1 {
            if matches!(fid, F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE) {
                let m = i32::from(fid == F_TIMESTAMPTZ_DATE);
                return Ok(dlo <= dhi
                    && date_in_range_depth(
                        host,
                        host.list_nth(fargs, 0)?,
                        dlo.max(i64::from(min_d + m)) as i32,
                        dhi.min(i64::from(max_ts_d - m)) as i32,
                        allow_inf,
                        quals,
                        rtable,
                        0,
                    )?);
            }
            if matches!(fid, F_DATE_TIMESTAMP | F_DATE_TIMESTAMPTZ) {
                let m = if fid == F_DATE_TIMESTAMPTZ {
                    USECS_PER_DAY
                } else {
                    0
                };
                let nlo = lo_us.max(MIN_TIMESTAMP) + m;
                let nhi = hi_us.min(END_TIMESTAMP - 1) - m;
                return Ok(nlo <= nhi
                    && run_time_in_range(
                        host,
                        host.list_nth(fargs, 0)?,
                        nlo,
                        nhi,
                        allow_inf,
                        quals,
                        rtable,
                    )?);
            }
        }
    }
    if tag == TAG_CONST {
        let Some((isnull, nf, ts)) = host.const_ts_info(n)? else {
            return Ok(false);
        };
        if isnull {
            return Ok(true);
        }
        return Ok(if nf {
            allow_inf
        } else {
            ts >= lo_us && ts <= hi_us
        });
    }
    if tag != TAG_VAR || !matches!(t, TIMESTAMPOID | TIMESTAMPTZOID) || quals == 0 {
        return Ok(false);
    }
    let mut vlo = MIN_TIMESTAMP;
    let mut vhi = END_TIMESTAMP - 1;
    let mut nlo = false;
    let mut nhi = false;
    for c in host.flatten_and_quals(quals)? {
        if let Some((strat, other)) = host.cmp_bound_other(c, n, t)?
            && host.node_tag(other)? == TAG_CONST
            && let Some((false, _, ts)) = host.const_ts_info(other)?
            && host.const_info(other)?.0 == t
        {
            host.ts_apply_strat(strat, ts, &mut nlo, &mut nhi, &mut vlo, &mut vhi);
        }
    }
    Ok((allow_inf || (nlo && nhi)) && vlo <= vhi && vlo >= lo_us && vhi <= hi_us)
}

pub(crate) fn run_date_arg_bounds(
    host: &impl BoundsHost,
    e_raw: u64,
    quals: u64,
    rtable: u64,
    queries: u64,
) -> Result<Option<(i32, i32)>, SiftError> {
    let e = host.peel(e_raw)?;
    if e == 0 {
        return Ok(None);
    }
    let tag = host.node_tag(e)?;
    if tag == TAG_CONST {
        let Some((isnull, nb, ne, d)) = host.const_date_info(e)? else {
            return Ok(None);
        };
        if isnull {
            return Ok(Some((0, 0)));
        }
        return Ok((!nb && !ne).then_some((d, d)));
    }
    if tag == TAG_FUNCEXPR {
        let (fid, fargs) = host.func_info(e)?;
        if host.list_len(fargs)? != 1
            || !matches!(
                fid,
                F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP | F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE
            )
        {
            return Ok(None);
        }
        let mut arg = host.list_nth(fargs, 0)?;
        let mut lo_pad = 1i64;
        if host.node_tag(arg)? == TAG_FUNCEXPR {
            let (afid, aargs) = host.func_info(arg)?;
            if matches!(
                afid,
                F_DATE_TRUNC_TSTZ | F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ_TZ
            ) && host.list_len(aargs)? >= 2
            {
                arg = host.list_nth(aargs, 1)?;
                lo_pad = 366_002;
            }
        }
        let Some((lo, hi)) = run_date_arg_bounds(host, arg, quals, rtable, queries)? else {
            return Ok(None);
        };
        return Ok(Some((
            (i64::from(lo) - lo_pad).max(i64::from(i32::MIN)) as i32,
            (i64::from(hi) + 1).min(i64::from(i32::MAX)) as i32,
        )));
    }
    if tag != TAG_VAR || host.expr_type(e)? != DATEOID || host.var_info(e)?.2 != 0 || quals == 0 {
        return Ok(None);
    }
    let mut dlo = i32::MIN;
    let mut dhi = i32::MAX;
    let mut has_lo = false;
    let mut has_hi = false;
    for c in host.flatten_and_quals(quals)? {
        if host.node_tag(c)? == TAG_OPEXPR {
            let (_, oargs, opcode) = host.op_info(c)?;
            if host.list_len(oargs)? == 2
                && opcode == F_ELEM_CONTAINED_BY_RANGE
                && host.same_date_var(host.list_nth(oargs, 0)?, e)?
            {
                let r = host.list_nth(oargs, 1)?;
                let mut rlo = i32::MAX;
                let mut rhi = i32::MIN;
                let mut ok = false;
                if let Some((xlo, xhi, true)) = host.range_date_bounds(r)? {
                    rlo = xlo;
                    rhi = xhi;
                    ok = true;
                } else if host.node_tag(r)? == TAG_VAR
                    && let Some((vlists, att)) = host.cte_values_rows(r, rtable, queries)?
                    && vlists != 0
                    && att >= 1
                {
                    ok = true;
                    for i in 0..host.list_len(vlists)? {
                        let Some(cell) = values_cell(host, vlists, i, att)? else {
                            ok = false;
                            break;
                        };
                        let Some((xlo, xhi, true)) = host.range_date_bounds(cell)? else {
                            ok = false;
                            break;
                        };
                        if xlo <= xhi {
                            rlo = rlo.min(xlo);
                            rhi = rhi.max(xhi);
                        }
                    }
                }
                if ok {
                    dlo = if has_lo { dlo.max(rlo) } else { rlo };
                    dhi = if has_hi { dhi.min(rhi) } else { rhi };
                    has_lo = true;
                    has_hi = true;
                    continue;
                }
            }
        }
        let Some((strat, other)) = host.cmp_bound_other(c, e, DATEOID)? else {
            continue;
        };
        let Some((blo, bhi, false, false)) = host.date_operand_bounds(other, rtable)? else {
            continue;
        };
        if matches!(strat, BT_EQ | BT_GE | BT_GT) {
            let lo = blo + i32::from(strat == BT_GT && blo < i32::MAX);
            dlo = if has_lo { dlo.max(lo) } else { lo };
            has_lo = true;
        }
        if matches!(strat, BT_EQ | BT_LE | BT_LT) {
            let hi = bhi - i32::from(strat == BT_LT && bhi > i32::MIN);
            dhi = if has_hi { dhi.min(hi) } else { hi };
            has_hi = true;
        }
    }
    Ok((has_lo && has_hi && dlo <= dhi).then_some((dlo, dhi)))
}
