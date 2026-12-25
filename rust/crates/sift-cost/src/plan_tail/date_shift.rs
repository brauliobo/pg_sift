//! Safe-Rust injective date-shift recognition and placement for `src/agg/plan/date_shift.c`.

use super::host::*;
use sift_abi::pg::USECS_PER_DAY;

/// Extension ops in `date_shift.c`.
pub const DS_EXT_PLAN_INFO: u32 = 1;
pub const DS_EXT_DATE_IN_RANGE: u32 = 2;
pub const DS_EXT_APPEND_AND: u32 = 3;
pub const DS_EXT_PLACE_KEYS: u32 = 4;

const DATEBIN_MONTH_DAY_MIN: i64 = -2_451_544;
const DATEBIN_MONTH_DAY_MAX: i64 = 2_147_483_647;

fn op_date_kind<H: PlanTailHost>(h: &H, op: u64) -> Result<u64, H::Error> {
    let oi = h.op_info(op)?;
    let fnoid = if oi.opfuncid != PT_OID_INVALID {
        oi.opfuncid
    } else {
        h.pg(PT_OP_EXPR, oi.opno, 0, 0, PT_EX_OP_META)?[2]
    };
    Ok(h.pg(PT_OP_EXPR, fnoid, 0, 0, PT_EX_DATE_OP_KIND)?[0])
}

fn pure_day_interval_const<H: PlanTailHost>(h: &H, n: u64) -> Result<Option<i32>, H::Error> {
    if n == 0 || h.tag(n)? != PT_TAG_CONST {
        return Ok(None);
    }
    let ci = h.const_info(n)?;
    if ci.isnull || ci.consttype != PT_OID_INTERVAL {
        return Ok(None);
    }
    let iv = h.pg(PT_OP_NODE_GET, n, 0, 0, PT_NG_INTERVAL)?;
    if iv[0] != 0 || iv[1] != 0 || iv[3] != 0 {
        return Ok(None);
    }
    Ok(Some(iv[2] as i64 as i32))
}

fn split_date_op<H: PlanTailHost>(
    h: &H,
    op: u64,
    k_add: u64,
    k_sub: u64,
    k_rev: u64,
) -> Result<Option<(u64, u64, bool)>, H::Error> {
    let args = h.op_info(op)?.args;
    if h.list_len(args)? != 2 {
        return Ok(None);
    }
    let k = op_date_kind(h, op)?;
    let (base, delta, neg) = if k == k_add || k == k_sub {
        (h.list_nth(args, 0)?, h.list_nth(args, 1)?, k == k_sub)
    } else if k == k_rev {
        (h.list_nth(args, 1)?, h.list_nth(args, 0)?, false)
    } else {
        return Ok(None);
    };
    if h.expr_type_info(base)?.0 != PT_OID_DATE {
        return Ok(None);
    }
    Ok(Some((base, delta, neg)))
}

/// Entrypoint for `sift_agg_union_date_shift_day`.
pub fn union_date_shift_day<H: PlanTailHost>(
    h: &H,
    expr: u64,
) -> Result<Option<(u64, i32)>, H::Error> {
    let (tag, e) = h.strip_relabel(expr, 2)?;
    if e == 0 || h.expr_type_info(e)?.0 != PT_OID_DATE {
        return Ok(None);
    }
    let (base, neg, d) = if tag == PT_TAG_OP {
        let Some((b, delta, neg)) =
            split_date_op(h, e, PT_DATE_OP_PLI, PT_DATE_OP_MII, PT_DATE_OP_INT_PL_DATE)?
        else {
            return Ok(None);
        };
        if h.tag(delta)? != PT_TAG_CONST {
            return Ok(None);
        }
        let ci = h.const_info(delta)?;
        if ci.isnull || ci.consttype != PT_OID_INT4 {
            return Ok(None);
        }
        (b, neg, ci.value as i32)
    } else if tag == PT_TAG_FUNC {
        let f = h.pg(PT_OP_NODE_GET, e, 0, 0, PT_NG_FUNC)?;
        let fk = h.pg(PT_OP_EXPR, f[0], 0, 0, PT_EX_DATE_OP_KIND)?[0];
        if fk != PT_DATE_OP_DATE_TS || h.list_len(f[3])? != 1 {
            return Ok(None);
        }
        let a0 = h.list_nth(f[3], 0)?;
        if h.tag(a0)? != PT_TAG_OP {
            return Ok(None);
        }
        let Some((b, delta, neg)) = split_date_op(
            h,
            a0,
            PT_DATE_OP_PL_IV,
            PT_DATE_OP_MI_IV,
            PT_DATE_OP_IV_PL_DATE,
        )?
        else {
            return Ok(None);
        };
        let Some(days) = pure_day_interval_const(h, delta)? else {
            return Ok(None);
        };
        (b, neg, days)
    } else {
        return Ok(None);
    };
    if neg && d == i32::MIN {
        return Ok(None);
    }
    Ok(Some((base, if neg { -d } else { d })))
}

/// Entrypoint for `sift_agg_union_day_shifts`.
pub fn union_day_shifts<H: PlanTailHost>(
    h: &H,
    exprs: &[u64],
) -> Result<Option<(u64, Vec<u64>)>, H::Error> {
    let mut base = 0u64;
    for &ex in exprs {
        if let Some((b, _)) = union_date_shift_day(h, ex)? {
            base = b;
            break;
        }
    }
    if base == 0 {
        return Ok(None);
    }
    let mut shifts = Vec::with_capacity(exprs.len());
    for &ex in exprs {
        let days = if h.equal(ex, base)? {
            0i32
        } else {
            let Some((ab, ad)) = union_date_shift_day(h, ex)? else {
                return Ok(None);
            };
            if !h.equal(ab, base)? {
                return Ok(None);
            }
            ad
        };
        shifts.push(h.pg(PT_OP_BUILD, days as i64 as u64, 0, 0, PT_BLD_CONST_INT4)?[0]);
    }
    Ok(Some((base, shifts)))
}

fn const_not_distinct<H: PlanTailHost>(h: &H, a: u64, b: u64) -> Result<bool, H::Error> {
    let ca = h.const_info(a)?;
    let cb = h.const_info(b)?;
    if ca.isnull || cb.isnull {
        return Ok(ca.isnull == cb.isnull);
    }
    if ca.consttype != cb.consttype {
        return Ok(false);
    }
    Ok(h.pg(PT_OP_EXPR, a, b, 0, PT_EX_CONST_EQ)?[0] != 0)
}

fn values_shift_fd_ok<H: PlanTailHost>(
    h: &H,
    q: u64,
    shift_var: u64,
    group_exprs: u64,
) -> Result<Option<i64>, H::Error> {
    let sv = h.var_info(shift_var)?;
    let rtable = h.query_info(q)?.rtable;
    let rlen = h.list_len(rtable)? as u32;
    if sv.varlevelsup != 0 || sv.vartype != PT_OID_INT4 || sv.varno < 1 || sv.varno > rlen {
        return Ok(None);
    }
    let rte = h.rt_fetch(sv.varno, rtable)?;
    if h.rte_info(rte)?.kind() != PT_RK_VALUES {
        return Ok(None);
    }
    let vlists = h.rte_part(rte, 1)?[3];
    let rows = h.list_collect(vlists)?;
    if rows.is_empty() || rows.len() > 256 {
        return Ok(None);
    }
    let mut shifts = Vec::with_capacity(rows.len());
    let mut max_days = 0i64;
    for &row in &rows {
        let len = h.list_len(row)?;
        if sv.varattno < 1 || (sv.varattno as usize) > len {
            return Ok(None);
        }
        let val = h.list_nth(row, (sv.varattno - 1) as usize)?;
        if h.tag(val)? != PT_TAG_CONST {
            return Ok(None);
        }
        let ci = h.const_info(val)?;
        if ci.isnull || ci.consttype != PT_OID_INT4 {
            return Ok(None);
        }
        max_days = max_days.max((ci.value as i32 as i64).abs());
        shifts.push(val);
    }
    let mut key_atts: Vec<i32> = Vec::new();
    for g in h.list_collect(group_exprs)? {
        let (t, ge) = h.strip_relabel(g, 2)?;
        if t == PT_TAG_VAR {
            let gv = h.var_info(ge)?;
            if gv.varlevelsup == 0
                && gv.varno == sv.varno
                && gv.varattno >= 1
                && !key_atts.contains(&gv.varattno)
            {
                key_atts.push(gv.varattno);
            }
        }
    }
    for r1 in 0..rows.len() {
        let len1 = h.list_len(rows[r1])?;
        for r2 in (r1 + 1)..rows.len() {
            if const_not_distinct(h, shifts[r1], shifts[r2])? {
                continue;
            }
            let len2 = h.list_len(rows[r2])?;
            let mut distinguished = false;
            for &att in &key_atts {
                if (att as usize) > len1 || (att as usize) > len2 {
                    continue;
                }
                let v1 = h.list_nth(rows[r1], (att - 1) as usize)?;
                let v2 = h.list_nth(rows[r2], (att - 1) as usize)?;
                if h.tag(v1)? == PT_TAG_CONST
                    && h.tag(v2)? == PT_TAG_CONST
                    && !const_not_distinct(h, v1, v2)?
                {
                    distinguished = true;
                    break;
                }
            }
            if !distinguished {
                return Ok(None);
            }
        }
    }
    Ok(Some(max_days))
}

fn date_in_range_or<H: PlanTailHost>(
    h: &H,
    base: u64,
    lo: i32,
    hi: i32,
    qual: u64,
    rtable: u64,
) -> Result<bool, H::Error> {
    if qual == 0 {
        return Ok(false);
    }
    if h.ext(DS_EXT_DATE_IN_RANGE, base, qual, rtable, 0, &[], &[lo, hi])?[0] != 0 {
        return Ok(true);
    }
    match h.tag(qual)? {
        PT_TAG_LIST => {
            for item in h.list_collect(qual)? {
                if date_in_range_or(h, base, lo, hi, item, rtable)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        PT_TAG_BOOL => {
            let b = h.pg(PT_OP_NODE_GET, qual, 0, 0, PT_NG_BOOL)?;
            if b[0] != PT_BOOL_OR || b[1] == 0 {
                return Ok(false);
            }
            for arg in h.list_collect(b[1])? {
                if !date_in_range_or(h, base, lo, hi, arg, rtable)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn date_shift_safe_to_place<H: PlanTailHost>(
    h: &H,
    plan_info: [u64; 4],
    out_expr: u64,
    base: u64,
    max_days: i64,
) -> Result<bool, H::Error> {
    let q = plan_info[0];
    let baserestrict = plan_info[1];
    let out_exprs = plan_info[2];
    let has_parent_root = plan_info[3] != 0;
    let lo = DATEBIN_MONTH_DAY_MIN + max_days + 2;
    let hi = DATEBIN_MONTH_DAY_MAX - max_days - 2;
    let qi = h.query_info(q)?;
    if lo <= hi {
        let mut quals = 0u64;
        if qi.jointree != 0 {
            let jq = h.pg(PT_OP_NODE_GET, qi.jointree, 0, 0, PT_NG_FROM)?[1];
            if jq != 0 {
                quals = h.ext(DS_EXT_APPEND_AND, quals, jq, 0, 0, &[], &[])?[0];
            }
        }
        for ri in h.list_collect(baserestrict)? {
            let clause = h.pg(PT_OP_NODE_GET, ri, 0, 0, PT_NG_RINFO)?[0];
            quals = h.ext(DS_EXT_APPEND_AND, quals, clause, 0, 0, &[], &[])?[0];
        }
        if quals != 0 && date_in_range_or(h, base, lo as i32, hi as i32, quals, qi.rtable)? {
            return Ok(true);
        }
    }
    let forbid = PT_QF_HAS_HAVING | PT_QF_HAS_LIMIT | PT_QF_HAS_OFFSET;
    Ok(!has_parent_root
        && (qi.flags & forbid) == 0
        && out_exprs != 0
        && h.list_member(out_exprs, out_expr)?)
}

/// Entrypoint for `sift_agg_place_date_shift_key`.
pub fn run_place_date_shift_key<H: PlanTailHost>(
    h: &H,
    out_expr: u64,
    group_exprs: u64,
) -> Result<bool, H::Error> {
    let pinfo = h.ext(DS_EXT_PLAN_INFO, 0, 0, 0, 0, &[], &[])?;
    let q = pinfo[0];
    if (h.query_info(q)?.flags & PT_QF_HAS_GSETS) != 0 {
        return Ok(false);
    }
    let (tag, e) = h.strip_relabel(out_expr, 2)?;
    if e == 0 {
        return Ok(false);
    }
    let base: u64;
    let mut shift_var = 0u64;
    let max_days: i64;
    if tag == PT_TAG_OP {
        let args = h.op_info(e)?.args;
        if h.list_len(args)? != 2 {
            return Ok(false);
        }
        let k = op_date_kind(h, e)?;
        let a0 = h.list_nth(args, 0)?;
        let a1 = h.list_nth(args, 1)?;
        let mut rhs = 0u64;
        if k == PT_DATE_OP_PLI || k == PT_DATE_OP_MII {
            base = a0;
            rhs = a1;
            max_days = 0;
        } else if k == PT_DATE_OP_INT_PL_DATE {
            rhs = a0;
            base = a1;
            max_days = 0;
        } else if k == PT_DATE_OP_PL_IV || k == PT_DATE_OP_MI_IV || k == PT_DATE_OP_IV_PL_DATE {
            let ivn = if k == PT_DATE_OP_IV_PL_DATE { a0 } else { a1 };
            base = if k == PT_DATE_OP_IV_PL_DATE { a1 } else { a0 };
            if h.tag(ivn)? != PT_TAG_CONST {
                return Ok(false);
            }
            let ci = h.const_info(ivn)?;
            if ci.isnull || ci.consttype != PT_OID_INTERVAL {
                return Ok(false);
            }
            let iv = h.pg(PT_OP_NODE_GET, ivn, 0, 0, PT_NG_INTERVAL)?;
            if iv[0] != 0 || iv[1] != 0 {
                return Ok(false);
            }
            max_days = (iv[2] as i64).abs() + ((iv[3] as i64) / USECS_PER_DAY).abs() + 2;
        } else {
            return Ok(false);
        }
        let max_days = if rhs != 0 {
            match h.tag(rhs)? {
                PT_TAG_CONST => {
                    let ci = h.const_info(rhs)?;
                    if ci.isnull || ci.consttype != PT_OID_INT4 {
                        return Ok(false);
                    }
                    (ci.value as i32 as i64).abs()
                }
                PT_TAG_VAR => {
                    let Some(md) = values_shift_fd_ok(h, q, rhs, group_exprs)? else {
                        return Ok(false);
                    };
                    shift_var = rhs;
                    md
                }
                _ => return Ok(false),
            }
        } else {
            max_days
        };
        if base == 0
            || h.tag(base)? != PT_TAG_VAR
            || h.var_info(base)?.varlevelsup != 0
            || h.expr_type_info(base)?.0 != PT_OID_DATE
            || !date_shift_safe_to_place(h, pinfo, out_expr, base, max_days)?
        {
            return Ok(false);
        }
    } else if tag == PT_TAG_FUNC {
        let Some((b, days)) = union_date_shift_day(h, e)? else {
            return Ok(false);
        };
        base = b;
        max_days = (days as i64).abs();
        if base == 0
            || h.tag(base)? != PT_TAG_VAR
            || h.var_info(base)?.varlevelsup != 0
            || h.expr_type_info(base)?.0 != PT_OID_DATE
            || !date_shift_safe_to_place(h, pinfo, out_expr, base, max_days)?
        {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }
    Ok(h.ext(DS_EXT_PLACE_KEYS, base, shift_var, 0, 0, &[], &[])?[0] != 0)
}
