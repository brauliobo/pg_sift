//! Static integer range inference over the planner AST.

use sift_host::SiftError;

use super::*;

fn int_op_range(
    host: &impl BoundsHost,
    op: i32,
    args: u64,
    quals: u64,
    rtable: u64,
) -> Result<Option<IRange>, SiftError> {
    let n = host.list_len(args)?;
    let a0 = host.list_nth(args, 0)?;
    if op == 5 && n == 2 {
        let a1 = host.list_nth(args, 1)?;
        if host.node_tag(a1)? == TAG_CONST
            && let Some(b) = int_range_of(host, a1, 0, 0)?
            && b.lo != 0
            && b.lo != i64::MIN
        {
            let abs = b.lo.abs();
            return Ok(Some(IRange {
                lo: -(abs - 1),
                hi: abs - 1,
            }));
        }
    }
    let Some(a) = int_range_of(host, a0, quals, rtable)? else {
        return Ok(None);
    };
    let b = if n == 2 {
        let Some(bv) = int_range_of(host, host.list_nth(args, 1)?, quals, rtable)? else {
            return Ok(None);
        };
        bv
    } else {
        IRange { lo: 0, hi: 0 }
    };
    if op != 6 && op != 7 && n != 2 {
        return Ok(None);
    }
    let same_nv = op == 2
        && n == 2
        && host.equal(a0, host.list_nth(args, 1)?)?
        && !host.contain_volatile(a0)?;
    Ok(host.int_op_range(op, a, b, same_nv))
}

fn int_call_range(
    host: &impl BoundsHost,
    fid: u32,
    args: u64,
    quals: u64,
    rtable: u64,
) -> Result<Option<IRange>, SiftError> {
    let n = host.list_len(args)?;
    if fid >= FIRST_NORMAL_OID || !(1..=3).contains(&n) {
        return Ok(None);
    }
    if matches!(
        fid,
        F_GEN_SERIES_I4_2 | F_GEN_SERIES_I4_3 | F_GEN_SERIES_I8_2 | F_GEN_SERIES_I8_3
    ) {
        let a0 = host.list_nth(args, 0)?;
        let a1 = host.list_nth(args, 1)?;
        if host.node_tag(a0)? != TAG_CONST || host.node_tag(a1)? != TAG_CONST {
            return Ok(None);
        }
        let (Some(a), Some(b)) = (int_range_of(host, a0, 0, 0)?, int_range_of(host, a1, 0, 0)?)
        else {
            return Ok(None);
        };
        return Ok(Some(IRange {
            lo: a.lo.min(b.lo),
            hi: a.hi.max(b.hi),
        }));
    }
    if matches!(fid, F_INT8_INT4 | F_INT8_INT2 | F_INT4_INT2) {
        return int_range_of(host, host.list_nth(args, 0)?, quals, rtable);
    }
    if matches!(
        fid,
        F_LENGTH_TEXT
            | F_CHAR_LENGTH_TEXT
            | F_CHARACTER_LENGTH_TEXT
            | F_OCTET_LENGTH_TEXT
            | F_LENGTH_BPCHAR
    ) {
        return Ok(Some(IRange {
            lo: 0,
            hi: MAX_ALLOC_SIZE,
        }));
    }
    if fid == F_INT4_NUMERIC
        && let Some((lo, hi)) = run_extract_date_range(host, args, quals, rtable)?
    {
        return Ok(Some(IRange { lo, hi }));
    }
    let (max, op) = host.int_op_parse_fid(fid)?;
    if max != 0 && op != 0 {
        return int_op_range(host, op, args, quals, rtable);
    }
    Ok(None)
}

pub(crate) fn int_range_of(
    host: &impl BoundsHost,
    n_raw: u64,
    quals: u64,
    rtable: u64,
) -> Result<Option<IRange>, SiftError> {
    let n = host.peel(n_raw)?;
    if n == 0 {
        return Ok(None);
    }
    let tag = host.node_tag(n)?;
    if tag == TAG_VAR && (quals != 0 || rtable != 0) {
        let Some(mut r) = host.int_type_range(host.expr_type(n)?) else {
            return Ok(None);
        };
        if rtable != 0 {
            if let Some(vb) = host.rte_values_int_range(n, rtable)? {
                r.lo = r.lo.max(vb.lo);
                r.hi = r.hi.min(vb.hi);
            }
            if let Some((fid, fargs)) = host.rte_func_call(n, rtable)?
                && let Some(b) = int_call_range(host, fid, fargs, 0, 0)?
            {
                r.lo = r.lo.max(b.lo);
                r.hi = r.hi.min(b.hi);
            }
        }
        for c in host.flatten_and_quals(quals)? {
            let ctag = host.node_tag(c)?;
            if ctag == TAG_SAOP {
                let (_opno, use_or, sargs) = host.saop_info(c)?;
                if use_or
                    && host.list_len(sargs)? == 2
                    && host.equal(host.list_nth(sargs, 0)?, n)?
                {
                    let a = host.list_nth(sargs, 1)?;
                    if host.node_tag(a)? == TAG_CONST
                        && let Some(b) = host.const_int_array_bounds(c)?
                    {
                        r.lo = r.lo.max(b.lo);
                        r.hi = r.hi.min(b.hi);
                    }
                }
            } else if ctag == TAG_OPEXPR {
                let (_, oargs, fid) = host.op_info(c)?;
                if host.list_len(oargs)? == 2 && fid < FIRST_NORMAL_OID {
                    let a0 = host.list_nth(oargs, 0)?;
                    let a1 = host.list_nth(oargs, 1)?;
                    let right = host.equal(a1, n)?;
                    let k = if right {
                        a0
                    } else if host.equal(a0, n)? {
                        a1
                    } else {
                        0
                    };
                    if k != 0 && host.node_tag(k)? == TAG_CONST && !host.const_info(k)?.1 {
                        let (max, op) = host.int_op_parse_fid(fid)?;
                        if max != 0
                            && (8..=12).contains(&op)
                            && let Some(b) = int_range_of(host, k, 0, 0)?
                        {
                            host.int_narrow_by(op, right, b, &mut r);
                        }
                    }
                }
            }
        }
        return Ok((r.lo <= r.hi).then_some(r));
    }
    if tag == TAG_CONST {
        let (cty, cnull, iv) = host.const_info(n)?;
        if matches!(cty, INT2OID | INT4OID | INT8OID) {
            let v = if cnull { 0 } else { iv };
            return Ok(Some(IRange { lo: v, hi: v }));
        }
    }
    if tag == TAG_FUNCEXPR {
        let (fid, fargs) = host.func_info(n)?;
        if let Some(r) = int_call_range(host, fid, fargs, quals, rtable)? {
            return Ok(Some(r));
        }
    } else if tag == TAG_OPEXPR {
        let (_, oargs, fid) = host.op_info(n)?;
        if let Some(r) = int_call_range(host, fid, oargs, quals, rtable)? {
            return Ok(Some(r));
        }
    }
    Ok(host.int_type_range(host.expr_type(n)?))
}

pub fn run_int_op_overflows(
    host: &impl BoundsHost,
    name: &str,
    args: u64,
    quals: u64,
    rtable: u64,
) -> Result<bool, SiftError> {
    let (max, op) = host.int_op_parse_name(name);
    let hit = max != 0 && matches!(op, 1 | 2 | 3 | 6 | 7);
    if !hit {
        return Ok(false);
    }
    let safe = int_op_range(host, op, args, quals, rtable)?
        .is_some_and(|r| r.lo <= r.hi && r.lo >= -max - 1 && r.hi <= max);
    Ok(!safe)
}

pub fn run_int_const_in(
    host: &impl BoundsHost,
    mut n: u64,
    lo: i64,
    hi: i64,
    null_ok: bool,
) -> Result<bool, SiftError> {
    if n != 0 && host.node_tag(n)? == TAG_FUNCEXPR {
        let (fid, fargs) = host.func_info(n)?;
        if fid == F_INT8_INT4 {
            n = host.list_nth(fargs, 0)?;
        }
    }
    if n == 0 || host.node_tag(n)? != TAG_CONST {
        return Ok(false);
    }
    let (cty, cnull, iv) = host.const_info(n)?;
    if cty != INT4OID && cty != INT8OID {
        return Ok(false);
    }
    Ok(if cnull { null_ok } else { iv >= lo && iv <= hi })
}

pub(crate) fn run_int_expr_in(
    host: &impl BoundsHost,
    n: u64,
    lo: i64,
    hi: i64,
    quals: u64,
    rtable: u64,
) -> Result<bool, SiftError> {
    if n == 0 || host.contain_volatile(n)? {
        return Ok(false);
    }
    Ok(int_range_of(host, n, quals, rtable)?
        .is_some_and(|r| r.lo <= r.hi && r.lo >= lo && r.hi <= hi))
}

pub fn run_extract_date_range(
    host: &impl BoundsHost,
    args: u64,
    quals: u64,
    rtable: u64,
) -> Result<Option<(i64, i64)>, SiftError> {
    if host.list_len(args)? != 1 {
        return Ok(None);
    }
    let arg = host.peel(host.list_nth(args, 0)?)?;
    if arg == 0 || host.node_tag(arg)? != TAG_FUNCEXPR {
        return Ok(None);
    }
    let (fid, fargs) = host.func_info(arg)?;
    if fid != F_EXTRACT_TEXT_DATE || host.list_len(fargs)? != 2 {
        return Ok(None);
    }
    let u = host.list_nth(fargs, 0)?;
    if host.node_tag(u)? != TAG_CONST {
        return Ok(None);
    }
    let (cty, cnull, _) = host.const_info(u)?;
    if cnull || cty != TEXTOID {
        return Ok(None);
    }
    let Some((flo, fhi, noi)) = host.extract_date_field(u)? else {
        return Ok(None);
    };
    let (min_d, max_date_d, _) = host.date_limits();
    if !noi
        && !date_in_range_depth(
            host,
            host.list_nth(fargs, 1)?,
            min_d,
            max_date_d,
            false,
            quals,
            rtable,
            0,
        )?
    {
        return Ok(None);
    }
    Ok(Some((flo, fhi)))
}
