//! Overflow safety of date and timestamp operators.

use sift_host::SiftError;

use super::*;

pub fn ts_safe_depth(
    host: &impl BoundsHost,
    mut ts_arg: u64,
    quals: u64,
    rtable: u64,
    queries: u64,
    mut check_hi: bool,
    depth: i32,
) -> Result<bool, SiftError> {
    while ts_arg != 0 {
        let peeled = host.peel(ts_arg)?;
        if peeled != ts_arg {
            ts_arg = peeled;
            continue;
        }
        if host.node_tag(ts_arg)? == TAG_FUNCEXPR {
            let (fid, fargs) = host.func_info(ts_arg)?;
            let nf = host.list_len(fargs)?;
            if nf == 1
                && matches!(
                    fid,
                    F_TIMESTAMPTZ_DATE | F_TIMESTAMP_DATE | F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP
                )
            {
                if matches!(fid, F_DATE_TIMESTAMPTZ | F_DATE_TIMESTAMP) {
                    check_hi = true;
                }
                ts_arg = host.list_nth(fargs, 0)?;
                continue;
            }
            if nf >= 2
                && host.node_tag(host.list_nth(fargs, 0)?)? == TAG_CONST
                && matches!(
                    fid,
                    F_DATE_TRUNC_TS | F_DATE_TRUNC_TSTZ | F_DATE_TRUNC_TSTZ_TZ
                )
            {
                check_hi = true;
                ts_arg = host.list_nth(fargs, 1)?;
                continue;
            }
        }
        break;
    }
    if ts_arg == 0
        || host.node_tag(ts_arg)? != TAG_VAR
        || quals == 0
        || host.var_info(ts_arg)?.2 != 0
    {
        return Ok(false);
    }
    let vtype = host.var_info(ts_arg)?.3;
    let mut hlo = false;
    let mut hhi = false;
    for c in host.flatten_and_quals(quals)? {
        let arm = |q| ts_safe_depth(host, ts_arg, q, rtable, queries, check_hi, depth + 1);
        if let Some(all) = or_arms_all(host, c, depth, arm)? {
            if all {
                return Ok(true);
            }
            continue;
        }
        if host.node_tag(c)? == TAG_OPEXPR {
            let (_, oargs, opcode) = host.op_info(c)?;
            if host.list_len(oargs)? == 2
                && opcode == F_ELEM_CONTAINED_BY_RANGE
                && host.same_date_var(host.list_nth(oargs, 0)?, ts_arg)?
            {
                let r = host.list_nth(oargs, 1)?;
                if host.range_expr_safe(r, vtype, check_hi)? {
                    return Ok(true);
                }
                if host.node_tag(r)? == TAG_VAR
                    && let Some((vlists, att)) = host.cte_values_rows(r, rtable, queries)?
                    && vlists != 0
                    && att >= 1
                {
                    let mut vsafe = true;
                    for i in 0..host.list_len(vlists)? {
                        let safe = match values_cell(host, vlists, i, att)? {
                            Some(cell) => host.range_expr_safe(cell, vtype, check_hi)?,
                            None => false,
                        };
                        if !safe {
                            vsafe = false;
                            break;
                        }
                    }
                    if vsafe {
                        return Ok(true);
                    }
                }
            }
        }
        let (strat, lo, hi) = if vtype == DATEOID {
            let Some((st, other)) = host.cmp_bound_other(c, ts_arg, DATEOID)? else {
                continue;
            };
            let Some((dlo, dhi, _, _)) = host.date_operand_bounds(other, rtable)? else {
                continue;
            };
            (st, i64::from(dlo), i64::from(dhi))
        } else {
            let Some((st, other)) = host.cmp_bound_other(c, ts_arg, vtype)? else {
                continue;
            };
            if host.node_tag(other)? != TAG_CONST || host.const_info(other)?.0 != vtype {
                continue;
            }
            let Some((false, _, ts)) = host.const_ts_info(other)? else {
                continue;
            };
            (st, ts, ts)
        };
        hlo |= strat >= BT_EQ && host.date_or_ts_safe(vtype, lo, false);
        hhi |= strat <= BT_EQ && host.date_or_ts_safe(vtype, hi, true);
        if hlo && (!check_hi || hhi) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn run_date_op_safe(
    host: &impl BoundsHost,
    name: &str,
    args: u64,
    quals: u64,
    rtable: u64,
    queries: u64,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    let n = host.list_len(args)?;
    let (min_d_base, _, max_ts_d_base) = host.date_limits();
    if matches!(name, "date_timestamp" | "date_timestamptz") && n == 1 {
        let m = i32::from(name == "date_timestamptz");
        let min_d = min_d_base + m;
        let max_d = max_ts_d_base - m;
        let a0 = host.list_nth(args, 0)?;
        if ignore_bc_trunc || date_in_range_depth(host, a0, min_d, max_d, true, quals, rtable, 0)? {
            return Ok(true);
        }
        if let Some((dlo, dhi)) = run_date_arg_bounds(host, a0, quals, rtable, queries)?
            && dlo >= min_d
            && dhi <= max_d
        {
            return Ok(true);
        }
        return ts_safe_depth(host, a0, quals, rtable, queries, true, 0);
    }
    if matches!(name, "date_pli" | "date_mii" | "integer_pl_date") && n == 2 {
        let ifirst = name == "integer_pl_date";
        let k = host.list_nth(args, usize::from(!ifirst))?;
        let d = host.list_nth(args, usize::from(ifirst))?;
        if host.node_tag(k)? != TAG_CONST {
            return Ok(host.expr_type(k)? == INT4OID && run_int_expr_in(host, k, 0, 0, 0, rtable)?);
        }
        let (cty, cnull, iv) = host.const_info(k)?;
        if cty != INT4OID {
            return Ok(false);
        }
        if cnull {
            return Ok(true);
        }
        let Some((lo, hi)) = host.date_pli_window(name == "date_mii", iv as i32) else {
            return Ok(false);
        };
        return date_in_range_depth(host, d, lo, hi, true, quals, rtable, 0);
    }
    if matches!(
        name,
        "date_pl_interval" | "date_mi_interval" | "interval_pl_date"
    ) && n == 2
    {
        let ivf = name == "interval_pl_date";
        let iv = host.list_nth(args, usize::from(!ivf))?;
        let d = host.list_nth(args, usize::from(ivf))?;
        let min_d = min_d_base + 2;
        let max_d = max_ts_d_base - 2;
        let Some((mut iv_lo, mut iv_hi)) = run_interval_day_bounds(host, iv, rtable, queries)?
        else {
            return Ok(false);
        };
        if name == "date_mi_interval" {
            let t = -iv_hi;
            iv_hi = -iv_lo;
            iv_lo = t;
        }
        if let Some((alo, ahi)) = run_date_arg_bounds(host, d, quals, rtable, queries)?
            && i64::from(alo) + iv_lo >= i64::from(min_d)
            && i64::from(ahi) + iv_hi <= i64::from(max_d)
        {
            return Ok(true);
        }
        let dlo = i64::from(min_d).max(i64::from(min_d) - iv_lo);
        let dhi = i64::from(max_d).min(i64::from(max_d) - iv_hi);
        if dlo <= dhi
            && date_in_range_depth(host, d, dlo as i32, dhi as i32, true, quals, rtable, 0)?
        {
            return Ok(true);
        }
        return Ok(iv_lo >= -200_000
            && iv_hi <= 200_000
            && ts_safe_depth(host, d, quals, rtable, queries, true, 0)?);
    }
    Ok(false)
}
