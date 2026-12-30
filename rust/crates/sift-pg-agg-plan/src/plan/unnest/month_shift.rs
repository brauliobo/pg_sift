use crate::hooks::{
    sift_rs_un_date_is_month_start, sift_rs_un_extract_unit_month_inv,
    sift_rs_un_is_plain_date_col, sift_rs_un_month_unit_by_name, sift_rs_un_rdim_iv_pay,
    sift_rs_un_single_date_col,
};
use crate::plan::abi::unnest::{
    F_DATE_GE, F_DATE_GT, F_DATE_LE, F_DATE_LT, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ,
    F_DATE_TRUNC_TEXT_TIMESTAMP, F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE,
    F_TIMESTAMPTZ_DATE, PROVOLATILE_VOLATILE, SIFT_MUNIT_DAY, SIFT_MUNIT_MONTH, SIFT_MUNIT_WEEK,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    F_DATE_MII, F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ,
    F_DATE_PL_INTERVAL, F_DATE_PLI, F_EXTRACT_TEXT_DATE, F_EXTRACT_TEXT_TIMESTAMP,
    F_EXTRACT_TEXT_TIMESTAMPTZ, F_INTEGER_PL_DATE, F_INTERVAL_PL_DATE, SIFT_AGG_PGX_RELID,
};
use crate::plan::unnest::host::{SiftUnPgNode, TAG_ARRAYEXPR, TAG_CASETESTEXPR, requests};
use crate::plan::unnest::host::{
    UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR, UNNEST_TAG_CASEEXPR as TAG_CASEEXPR,
    UNNEST_TAG_COALESCE as TAG_COALESCE, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_NULLTEST as TAG_NULLTEST,
    UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_SAOP as TAG_SAOP,
    UNNEST_TAG_VAR as TAG_VAR,
};
use crate::plan::unnest::host::{
    contain_volatile, expr_type, get_opcode, list_first, list_len, list_nth, mcxt_pfree,
    node_inspect, strip_relabel_const, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::load_derive_pgexpr;
use core::ffi::c_int;
use sift_abi::pg::{DATEOID, INT4OID, INTERVALOID, TEXTOID};
use sift_agg_exec::unnest::plan::shift_interval_ok;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CPgInterval;
fn function_args(
    ni: &SiftUnPgNode,
    fnid: u32,
    nargs: i32,
) -> Result<Option<*mut sift_abi::PgNode>, SiftError> {
    if ni.tag == TAG_FUNCEXPR && ni.u32s[0] == fnid && list_len(ni.ptrs[0].cast())? == nargs {
        Ok(Some(ni.ptrs[0].cast()))
    } else {
        Ok(None)
    }
}
struct MonthColumn {
    unit: u32,
    index: usize,
}
fn match_date_var(
    vn: &SiftUnPgNode,
    cols: &[CSiftAggCol],
    munit: u32,
) -> Result<Option<MonthColumn>, SiftError> {
    if vn.tag != TAG_VAR
        || vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
        || vn.i32s[2] != 0
        || vn.i32s[1] < 1
        || vn.i32s[1] as usize > cols.len()
    {
        return Ok(None);
    }
    let idx = (vn.i32s[1] - 1) as usize;
    let dc = &cols[idx];
    if !unsafe { sift_rs_un_is_plain_date_col(dc) } {
        return Ok(None);
    }
    Ok(Some(MonthColumn {
        unit: munit,
        index: idx,
    }))
}
fn match_month_trunc(
    fi: &SiftUnPgNode,
    cols: &[CSiftAggCol],
) -> Result<Option<MonthColumn>, SiftError> {
    if fi.tag != TAG_FUNCEXPR {
        return Ok(None);
    }
    let tz = fi.u32s[0] == F_DATE_TIMESTAMPTZ;
    if (!tz && fi.u32s[0] != F_DATE_TIMESTAMP) || list_len(fi.ptrs[0].cast())? != 1 {
        return Ok(None);
    }
    let trunc = strip_relabel_const(list_first(fi.ptrs[0].cast())?)?;
    let Some(targs) = function_args(
        &node_inspect(trunc)?,
        if tz {
            F_DATE_TRUNC_TEXT_TIMESTAMPTZ
        } else {
            F_DATE_TRUNC_TEXT_TIMESTAMP
        },
        2,
    )?
    else {
        return Ok(None);
    };
    let u = node_inspect(strip_relabel_const(list_first(targs)?.cast())?.cast())?;
    if u.tag != TAG_CONST || u.i32s[2] != 0 || u.u32s[0] != TEXTOID {
        return Ok(None);
    }
    let unit_str = text_datum_to_cstr(u.u64s[0])?;
    let mut munit = SIFT_MUNIT_MONTH;
    let matched = unsafe { sift_rs_un_month_unit_by_name(unit_str, &mut munit) };
    mcxt_pfree(unit_str.cast())?;
    if !matched {
        return Ok(None);
    }
    let cast = strip_relabel_const(list_nth(targs, 1)?)?;
    let Some(sargs) = function_args(
        &node_inspect(cast)?,
        if tz {
            F_TIMESTAMPTZ_DATE
        } else {
            F_TIMESTAMP_DATE
        },
        1,
    )?
    else {
        return Ok(None);
    };
    let arg = strip_relabel_const(list_first(sargs)?)?;
    match_date_var(&node_inspect(arg)?, cols, munit)
}
unsafe fn split_shifted_month_op(
    expr: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, bool, bool)>, SiftError> {
    let n = strip_relabel_const(expr.cast())?;
    if n.is_null() || expr_type(n.cast())? != DATEOID {
        return Ok(None);
    }
    let ni = node_inspect(n.cast())?;
    if ni.tag == TAG_OPEXPR {
        if list_len(ni.ptrs[0].cast())? != 2 {
            return Ok(None);
        }
        let opfn = if ni.u32s[1] != 0 {
            ni.u32s[1]
        } else {
            get_opcode(ni.u32s[0])?
        };
        if opfn == F_DATE_PLI || opfn == F_DATE_MII {
            return Ok(Some((
                list_first(ni.ptrs[0].cast())?,
                list_nth(ni.ptrs[0].cast(), 1)?,
                true,
                opfn == F_DATE_MII,
            )));
        }
        if opfn == F_INTEGER_PL_DATE {
            return Ok(Some((
                list_nth(ni.ptrs[0].cast(), 1)?,
                list_first(ni.ptrs[0].cast())?,
                true,
                false,
            )));
        }
        return Ok(None);
    }
    if ni.tag != TAG_FUNCEXPR || ni.u32s[0] != F_DATE_TIMESTAMP || list_len(ni.ptrs[0].cast())? != 1
    {
        return Ok(None);
    }
    let inner = node_inspect(strip_relabel_const(list_first(ni.ptrs[0].cast())?.cast())?.cast())?;
    if inner.tag != TAG_OPEXPR || list_len(inner.ptrs[0].cast())? != 2 {
        return Ok(None);
    }
    let opfn = if inner.u32s[1] != 0 {
        inner.u32s[1]
    } else {
        get_opcode(inner.u32s[0])?
    };
    if opfn == F_DATE_PL_INTERVAL {
        return Ok(Some((
            list_first(inner.ptrs[0].cast())?,
            list_nth(inner.ptrs[0].cast(), 1)?,
            false,
            false,
        )));
    }
    if opfn == F_INTERVAL_PL_DATE {
        return Ok(Some((
            list_nth(inner.ptrs[0].cast(), 1)?,
            list_first(inner.ptrs[0].cast())?,
            false,
            false,
        )));
    }
    Ok(None)
}
struct MonthMatch {
    date: MonthColumn,
    interval: CPgInterval,
    variable: Option<i32>,
}
pub(super) struct MonthExpr<C> {
    pub unit: u32,
    pub column: C,
    pub pay: c_int,
    pub interval: CPgInterval,
}
unsafe fn match_month_expr(
    expr: *const sift_abi::PgNode,
    cols: &[CSiftAggCol],
    check_iv_bound: bool,
) -> Result<Option<MonthMatch>, SiftError> {
    let mut interval = CPgInterval {
        time: 0,
        day: 0,
        month: 0,
    };
    let Some((dt_node, iv_raw, int_days, neg_days)) = (unsafe { split_shifted_month_op(expr)? })
    else {
        let node = node_inspect(strip_relabel_const(expr)?)?;
        return Ok(match_month_trunc(&node, cols)?.map(|date| MonthMatch {
            date,
            interval,
            variable: None,
        }));
    };
    let node = node_inspect(strip_relabel_const(dt_node)?)?;
    let date = if let Some(date) = match_month_trunc(&node, cols)? {
        date
    } else if let Some(date) = match_date_var(&node, cols, SIFT_MUNIT_DAY)? {
        date
    } else {
        return Ok(None);
    };
    let iv_node = strip_relabel_const(iv_raw.cast())?;
    let ivi = node_inspect(iv_node.cast())?;
    if ivi.tag == TAG_VAR
        && !neg_days
        && ivi.i32s[0] as u32 == SIFT_AGG_PGX_RELID
        && ivi.i32s[2] == 0
    {
        return Ok(Some(MonthMatch {
            date,
            interval,
            variable: Some(ivi.i32s[1]),
        }));
    }
    if ivi.tag != TAG_CONST || ivi.i32s[2] != 0 {
        return Ok(None);
    }
    if int_days {
        if ivi.u32s[0] != INT4OID {
            return Ok(None);
        }
        let days = i64::from(ivi.u64s[0] as i32);
        let days = if neg_days { -days } else { days };
        if !(-365_000..=365_000).contains(&days) {
            return Ok(None);
        }
        interval.day = days as i32;
    } else {
        if ivi.u32s[0] != INTERVALOID {
            return Ok(None);
        }
        let mut ir = requests::Datum::default();
        ir.i32s[0] = 7;
        ir.u64s[0] = ivi.u64s[0];
        ir.arg0 = core::ptr::from_mut(&mut interval).cast();
        ir.execute()?;
        let finite = !matches!(
            (interval.month, interval.day, interval.time),
            (i32::MIN, i32::MIN, i64::MIN) | (i32::MAX, i32::MAX, i64::MAX)
        );
        let ok = if check_iv_bound {
            shift_interval_ok(finite, interval.time, interval.day, interval.month)
        } else {
            finite && interval.time == 0
        };
        if !ok {
            return Ok(None);
        }
    }
    Ok(Some(MonthMatch {
        date,
        interval,
        variable: None,
    }))
}
pub(super) unsafe fn month_expr_derive_inner(
    spec: &CSiftAggSpec,
    derive_idx: c_int,
) -> Result<Option<MonthExpr<CSiftAggCol>>, SiftError> {
    let Some(it) = (unsafe { load_derive_pgexpr(spec, derive_idx, true)? }) else {
        return Ok(None);
    };
    if it.restype != DATEOID || it.nin != 1 {
        return Ok(None);
    }
    let Some(MonthMatch {
        date,
        interval,
        variable: None,
    }) = (unsafe { match_month_expr(it.expr.cast(), &it.col[..1], true)? })
    else {
        return Ok(None);
    };
    Ok(Some(MonthExpr {
        unit: date.unit,
        column: it.col[date.index],
        pay: -1,
        interval,
    }))
}
pub unsafe extern "C" fn sift_agg_month_expr_derive(
    spec: *const CSiftAggSpec,
    derive_idx: c_int,
    _rdim: c_int,
    unit_out: *mut u32,
    date_col_out: *mut CSiftAggCol,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> bool {
    pg_call_ret(false, || unsafe {
        let Some(spec) = spec.as_ref() else {
            return Ok(false);
        };
        let Some(month) = month_expr_derive_inner(spec, derive_idx)? else {
            return Ok(false);
        };
        sift_pg_base::guard::write_opt(unit_out, month.unit);
        sift_pg_base::guard::write_opt(date_col_out, month.column);
        sift_pg_base::guard::write_opt(iv_pay_out, month.pay);
        sift_pg_base::guard::write_opt(const_iv_out, month.interval);
        Ok(true)
    })
}
pub(super) unsafe fn month_expr_jexpr_inner(
    spec: &CSiftAggSpec,
    jexpr_idx: c_int,
    rdim: c_int,
    check_iv_bound: bool,
) -> Result<Option<MonthExpr<c_int>>, SiftError> {
    let Some(x) = (unsafe { spec.ext.as_ref() }) else {
        return Ok(None);
    };
    if jexpr_idx < 0 || jexpr_idx >= list_len(x.jexpr.cast())? {
        return Ok(None);
    }
    let nrcol = (x.nrcol as usize).min(sift_pg_agg_abi::agg::SIFT_AGG_RESID_COLS);
    let Some(m) = (unsafe {
        match_month_expr(
            list_nth(x.jexpr.cast(), jexpr_idx)?.cast(),
            &x.rcol[..nrcol],
            check_iv_bound,
        )?
    }) else {
        return Ok(None);
    };
    let pay = if let Some(attno) = m.variable {
        let pay = unsafe { sift_rs_un_rdim_iv_pay(x, rdim, attno) };
        if pay < 0 {
            return Ok(None);
        }
        pay
    } else {
        -1
    };
    Ok(Some(MonthExpr {
        unit: m.date.unit,
        column: m.date.index as c_int,
        pay,
        interval: m.interval,
    }))
}
pub unsafe extern "C" fn sift_agg_month_expr_jexpr(
    spec: *const CSiftAggSpec,
    jexpr_idx: c_int,
    rdim: c_int,
    check_iv_bound: bool,
    unit_out: *mut u32,
    date_rcol_out: *mut c_int,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> bool {
    pg_call_ret(false, || unsafe {
        let Some(spec) = spec.as_ref() else {
            return Ok(false);
        };
        let Some(month) = month_expr_jexpr_inner(spec, jexpr_idx, rdim, check_iv_bound)? else {
            return Ok(false);
        };
        sift_pg_base::guard::write_opt(unit_out, month.unit);
        sift_pg_base::guard::write_opt(date_rcol_out, month.column);
        sift_pg_base::guard::write_opt(iv_pay_out, month.pay);
        sift_pg_base::guard::write_opt(const_iv_out, month.interval);
        Ok(true)
    })
}
fn extract_unit_month_inv(unit_node: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let u = node_inspect(strip_relabel_const(unit_node.cast())?.cast())?;
    if u.tag != TAG_CONST || u.i32s[2] != 0 || u.u32s[0] != TEXTOID {
        return Ok(false);
    }
    let s = text_datum_to_cstr(u.u64s[0])?;
    let ok = unsafe { sift_rs_un_extract_unit_month_inv(s) };
    mcxt_pfree(s.cast())?;
    Ok(ok)
}
fn node_is_date_var(
    n: *const sift_abi::PgNode,
    date_attno: i32,
    allow_ts_cast: bool,
) -> Result<bool, SiftError> {
    let mut s = strip_relabel_const(n.cast())?;
    if s.is_null() {
        return Ok(false);
    }
    let mut ni = node_inspect(s.cast())?;
    if allow_ts_cast && ni.tag == TAG_FUNCEXPR {
        if (ni.u32s[0] == F_TIMESTAMP_DATE || ni.u32s[0] == F_TIMESTAMPTZ_DATE)
            && list_len(ni.ptrs[0].cast())? == 1
        {
            s = strip_relabel_const(list_first(ni.ptrs[0].cast())?.cast())?;
            ni = node_inspect(s.cast())?;
        }
    }
    Ok(ni.tag == TAG_VAR
        && ni.i32s[0] as u32 == SIFT_AGG_PGX_RELID
        && ni.i32s[2] == 0
        && ni.i32s[1] == date_attno)
}
fn month_inv_list(
    args: *const sift_abi::PgNode,
    cols: &[CSiftAggCol],
    date_attno: i32,
) -> Result<bool, SiftError> {
    for item in crate::plan::unnest::host::list_ptrs(args.cast()) {
        if !month_inv_node(item, cols, date_attno)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn month_inv_node(
    n: *const sift_abi::PgNode,
    cols: &[CSiftAggCol],
    date_attno: i32,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    let ni = node_inspect(s.cast())?;
    if matches!(ni.tag, 0 | TAG_CONST | TAG_PARAM | TAG_CASETESTEXPR) {
        return Ok(true);
    }
    if ni.tag == TAG_VAR {
        return Ok(!(ni.i32s[0] as u32 == SIFT_AGG_PGX_RELID
            && ni.i32s[2] == 0
            && ni.i32s[1] == date_attno));
    }
    if ni.tag == TAG_FUNCEXPR {
        if let Some(date) = match_month_trunc(&ni, cols)?
            && date.index as i32 + 1 == date_attno
            && date.unit != SIFT_MUNIT_DAY
            && date.unit != SIFT_MUNIT_WEEK
        {
            return Ok(true);
        }
        let fid = ni.u32s[0];
        if matches!(
            fid,
            F_EXTRACT_TEXT_DATE
                | F_DATE_PART_TEXT_DATE
                | F_EXTRACT_TEXT_TIMESTAMP
                | F_DATE_PART_TEXT_TIMESTAMP
                | F_EXTRACT_TEXT_TIMESTAMPTZ
                | F_DATE_PART_TEXT_TIMESTAMPTZ
        ) && list_len(ni.ptrs[0].cast())? == 2
            && extract_unit_month_inv(list_first(ni.ptrs[0].cast())?.cast())?
            && node_is_date_var(
                list_nth(ni.ptrs[0].cast(), 1)?.cast(),
                date_attno,
                fid != F_EXTRACT_TEXT_DATE && fid != F_DATE_PART_TEXT_DATE,
            )?
        {
            return Ok(true);
        }
        if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
            && list_len(ni.ptrs[0].cast())? == 2
            && extract_unit_month_inv(list_first(ni.ptrs[0].cast())?.cast())?
            && node_is_date_var(list_nth(ni.ptrs[0].cast(), 1)?.cast(), date_attno, true)?
        {
            return Ok(true);
        }
        if i32::from(crate::plan::host::pg::function_info(u64::from(fid))?.volatility as u8 as i8)
            == PROVOLATILE_VOLATILE
        {
            return Ok(false);
        }
        return month_inv_list(ni.ptrs[0].cast_const().cast(), cols, date_attno);
    }
    if ni.tag == TAG_OPEXPR {
        let opfn = if ni.u32s[1] != 0 {
            ni.u32s[1]
        } else {
            get_opcode(ni.u32s[0])?
        };
        if list_len(ni.ptrs[0].cast())? == 2
            && matches!(opfn, F_DATE_GE | F_DATE_LT | F_DATE_LE | F_DATE_GT)
        {
            let a = strip_relabel_const(list_first(ni.ptrs[0].cast())?.cast())?;
            let b = strip_relabel_const(list_nth(ni.ptrs[0].cast(), 1)?.cast())?;
            let an = node_inspect(a.cast())?;
            let bn = node_inspect(b.cast())?;
            let (cn, add_one) = if node_is_date_var(a.cast_const().cast(), date_attno, false)?
                && bn.tag == TAG_CONST
            {
                (Some(bn), opfn == F_DATE_LE || opfn == F_DATE_GT)
            } else if node_is_date_var(b.cast_const().cast(), date_attno, false)?
                && an.tag == TAG_CONST
            {
                (Some(an), opfn == F_DATE_GE || opfn == F_DATE_LT)
            } else {
                (None, false)
            };
            if let Some(c) = cn
                && c.i32s[2] == 0
                && c.u32s[0] == DATEOID
            {
                let d = c.u64s[0] as i32;
                if d != i32::MIN
                    && d != i32::MAX
                    && (!add_one || d < i32::MAX - 1)
                    && sift_rs_un_date_is_month_start(if add_one { d + 1 } else { d })
                {
                    return Ok(true);
                }
            }
        }
        if opfn == 0 {
            return Ok(false);
        }
        if i32::from(crate::plan::host::pg::function_info(u64::from(opfn))?.volatility as u8 as i8)
            == PROVOLATILE_VOLATILE
        {
            return Ok(false);
        }
        return month_inv_list(ni.ptrs[0].cast_const().cast(), cols, date_attno);
    }
    if ni.tag == TAG_CASEEXPR {
        if !month_inv_node(ni.ptrs[0].cast_const().cast(), cols, date_attno)?
            || !month_inv_node(ni.ptrs[2].cast_const().cast(), cols, date_attno)?
        {
            return Ok(false);
        }
        for item in crate::plan::unnest::host::list_ptrs(ni.ptrs[1].cast()) {
            let w = node_inspect(item)?;
            if !month_inv_node(w.ptrs[0].cast_const().cast(), cols, date_attno)?
                || !month_inv_node(w.ptrs[1].cast_const().cast(), cols, date_attno)?
            {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if matches!(
        ni.tag,
        TAG_BOOLEXPR | TAG_SAOP | TAG_COALESCE | TAG_ARRAYEXPR
    ) {
        return month_inv_list(ni.ptrs[0].cast_const().cast(), cols, date_attno);
    }
    if ni.tag == TAG_NULLTEST {
        if node_is_date_var(ni.ptrs[0].cast(), date_attno, false)? {
            return Ok(true);
        }
        return month_inv_node(ni.ptrs[0].cast_const().cast(), cols, date_attno);
    }
    Ok(false)
}
pub unsafe fn month_invariant_derive_inner(
    spec_ptr: *const CSiftAggSpec,
    derive_idx: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(it) = load_derive_pgexpr(spec_ptr, derive_idx, true)? else {
            return Ok(false);
        };
        if it.expr.is_null() || it.nin < 1 || contain_volatile(it.expr.cast())? {
            return Ok(false);
        }
        let date_attno = sift_rs_un_single_date_col(&it.col[..it.nin.max(0) as usize]);
        Ok(date_attno != 0
            && month_inv_node(it.expr.cast(), &it.col[..it.nin as usize], date_attno)?)
    }
}
pub unsafe extern "C" fn sift_agg_month_invariant_derive(
    spec: *const CSiftAggSpec,
    derive_idx: c_int,
) -> bool {
    pg_call_ret(false, || unsafe {
        month_invariant_derive_inner(spec, derive_idx)
    })
}
