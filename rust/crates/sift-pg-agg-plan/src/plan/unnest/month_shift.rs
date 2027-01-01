use crate::hooks::{
    sift_rs_un_date_is_month_start, sift_rs_un_extract_unit_month_inv, sift_rs_un_is_plain_date_col,
    sift_rs_un_month_unit_by_name, sift_rs_un_rdim_iv_pay, sift_rs_un_single_date_col,
};
use crate::plan::abi::unnest::{
    F_DATE_GE, F_DATE_GT, F_DATE_LE, F_DATE_LT, F_DATE_TIMESTAMP, F_DATE_TIMESTAMPTZ, F_DATE_TRUNC_TEXT_TIMESTAMP,
    F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMP_DATE, F_TIMESTAMPTZ_DATE, PROVOLATILE_VOLATILE, SIFT_MUNIT_DAY,
    SIFT_MUNIT_WEEK,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    F_DATE_MII, F_DATE_PART_TEXT_DATE, F_DATE_PART_TEXT_TIMESTAMP, F_DATE_PART_TEXT_TIMESTAMPTZ, F_DATE_PL_INTERVAL,
    F_DATE_PLI, F_EXTRACT_TEXT_DATE, F_EXTRACT_TEXT_TIMESTAMP, F_EXTRACT_TEXT_TIMESTAMPTZ, F_INTEGER_PL_DATE,
    F_INTERVAL_PL_DATE, SIFT_AGG_PGX_RELID,
};
use crate::plan::unnest::host::{contain_volatile, mcxt_pfree, requests, text_datum_to_cstr};
use crate::plan::unnest::host_plan::load_derive_pgexpr;
use core::ffi::c_int;
use sift_abi::pg::{DATEOID, INT4OID, INTERVALOID, TEXTOID};
use sift_agg_exec::unnest::plan::shift_interval_ok;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CPgInterval;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::exprs::{function_of, type_of, unrelabeled};
use sift_pg_sys::{
    Node,
    pg::{self, NodeTag},
};

type Expr<'a> = Option<PgRef<'a, Node>>;
fn function_args(expr: Expr<'_>, fnid: u32, nargs: usize) -> Option<PgListRef<'_, Node>> {
    let call = expr.and_then(unrelabeled)?.cast::<pg::FuncExpr>()?;
    (call.funcid() == fnid && call.args().len() == nargs).then(|| call.args())
}
fn column(expr: Expr<'_>) -> Option<i32> {
    let var = expr.and_then(unrelabeled)?.cast::<pg::Var>()?;
    (var.varno() as u32 == SIFT_AGG_PGX_RELID && var.varlevelsup() == 0).then(|| i32::from(var.varattno()))
}
fn constant(expr: Expr<'_>, ty: u32) -> Option<u64> {
    let c = expr.and_then(unrelabeled)?.cast::<pg::Const>()?;
    (c.consttype() == ty).then(|| c.value()).flatten().map(|v| v as u64)
}
struct MonthColumn {
    unit: u32,
    index: usize,
}
fn match_date_var(expr: Expr<'_>, cols: &[CSiftAggCol], unit: u32) -> Option<MonthColumn> {
    let index = usize::try_from(column(expr)? - 1).ok()?;
    let col = cols.get(index)?;
    // SAFETY: col is borrowed from the live input slice.
    sift_rs_un_is_plain_date_col(col).then_some(MonthColumn { unit, index })
}
fn match_month_trunc(expr: Expr<'_>, cols: &[CSiftAggCol]) -> Result<Option<MonthColumn>, SiftError> {
    let Some(call) = expr.and_then(PgRef::cast::<pg::FuncExpr>) else { return Ok(None) };
    let (trunc, cast) = match call.funcid() {
        F_DATE_TIMESTAMP => (F_DATE_TRUNC_TEXT_TIMESTAMP, F_TIMESTAMP_DATE),
        F_DATE_TIMESTAMPTZ => (F_DATE_TRUNC_TEXT_TIMESTAMPTZ, F_TIMESTAMPTZ_DATE),
        _ => return Ok(None),
    };
    if call.args().len() != 1 {
        return Ok(None);
    }
    let Some(args) = function_args(call.args().get(0), trunc, 2) else { return Ok(None) };
    let Some(unit) = constant(args.get(0), TEXTOID) else { return Ok(None) };
    let unit_str = text_datum_to_cstr(unit)?;
    let mut munit = 0;
    // SAFETY: The unit string belongs to this call and is freed after the lookup.
    let matched = unsafe {
        let ok = !unit_str.is_null() && sift_rs_un_month_unit_by_name(core::ffi::CStr::from_ptr(unit_str), &mut munit);
        mcxt_pfree(unit_str.cast())?;
        ok
    };
    if !matched {
        return Ok(None);
    }
    let date = function_args(args.get(1), cast, 1).and_then(|a| a.get(0));
    Ok(match_date_var(date, cols, munit))
}
enum Shift {
    AddDays,
    SubtractDays,
    Interval,
}
fn split_shifted_month_op(expr: Expr<'_>) -> Result<Option<(Expr<'_>, Expr<'_>, Shift)>, SiftError> {
    if type_of(expr)? != DATEOID {
        return Ok(None);
    }
    let cast = function_args(expr, F_DATE_TIMESTAMP, 1);
    let op = match cast {
        Some(args) => args.get(0).and_then(unrelabeled),
        None => expr,
    };
    let Some(op) = op.filter(|n| n.tag() == NodeTag::T_OpExpr).and_then(PgRef::cast::<pg::OpExpr>) else {
        return Ok(None);
    };
    let args = op.args();
    if args.len() != 2 {
        return Ok(None);
    }
    let (a, b) = (args.get(0).and_then(unrelabeled), args.get(1).and_then(unrelabeled));
    Ok(match (cast.is_some(), function_of(op.opno(), op.opfuncid())?) {
        (false, F_DATE_PLI) => Some((a, b, Shift::AddDays)),
        (false, F_DATE_MII) => Some((a, b, Shift::SubtractDays)),
        (false, F_INTEGER_PL_DATE) => Some((b, a, Shift::AddDays)),
        (true, F_DATE_PL_INTERVAL) => Some((a, b, Shift::Interval)),
        (true, F_INTERVAL_PL_DATE) => Some((b, a, Shift::Interval)),
        _ => None,
    })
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
fn match_month_expr(
    expr: Expr<'_>,
    cols: &[CSiftAggCol],
    check_iv_bound: bool,
) -> Result<Option<MonthMatch>, SiftError> {
    let mut interval = CPgInterval { time: 0, day: 0, month: 0 };
    let expr = expr.and_then(unrelabeled);
    let Some((dt, iv, shift)) = split_shifted_month_op(expr)? else {
        return Ok(match_month_trunc(expr, cols)?.map(|date| MonthMatch { date, interval, variable: None }));
    };
    let Some(date) = match_month_trunc(dt, cols)?.or_else(|| match_date_var(dt, cols, SIFT_MUNIT_DAY)) else {
        return Ok(None);
    };
    if !matches!(shift, Shift::SubtractDays)
        && let Some(attno) = column(iv)
    {
        return Ok(Some(MonthMatch { date, interval, variable: Some(attno) }));
    }
    if !matches!(shift, Shift::Interval) {
        let Some(value) = constant(iv, INT4OID) else { return Ok(None) };
        let days = i64::from(value as i32);
        let days = if matches!(shift, Shift::SubtractDays) { -days } else { days };
        if !(-365_000..=365_000).contains(&days) {
            return Ok(None);
        }
        interval.day = days as i32;
    } else {
        let Some(value) = constant(iv, INTERVALOID) else { return Ok(None) };
        let mut ir = requests::Datum::default();
        ir.i32s[0] = 7;
        ir.u64s[0] = value;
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
    Ok(Some(MonthMatch { date, interval, variable: None }))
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
    // SAFETY: The loaded expression is held by the borrowed specification.
    let Some(MonthMatch { date, interval, variable: None }) =
        match_month_expr(unsafe { PgRef::from_raw(it.expr.cast()) }, &it.col[..1], true)?
    else {
        return Ok(None);
    };
    Ok(Some(MonthExpr { unit: date.unit, column: it.col[date.index], pay: -1, interval }))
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
    // SAFETY: The extension holds a PostgreSQL list of expression nodes.
    let exprs = unsafe { PgListRef::from_raw(x.jexpr.cast()) };
    if jexpr_idx < 0 || jexpr_idx as usize >= exprs.len() {
        return Ok(None);
    }
    let nrcol = (x.nrcol as usize).min(sift_pg_agg_abi::agg::SIFT_AGG_RESID_COLS);
    let Some(m) = match_month_expr(exprs.get(jexpr_idx as usize), &x.rcol[..nrcol], check_iv_bound)? else {
        return Ok(None);
    };
    let pay = if let Some(attno) = m.variable {
        let pay = sift_rs_un_rdim_iv_pay(x, rdim, attno);
        if pay < 0 {
            return Ok(None);
        }
        pay
    } else {
        -1
    };
    Ok(Some(MonthExpr { unit: m.date.unit, column: m.date.index as c_int, pay, interval: m.interval }))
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
fn extract_unit_month_inv(unit_node: Expr<'_>) -> Result<bool, SiftError> {
    let Some(value) = constant(unit_node, TEXTOID) else { return Ok(false) };
    let s = text_datum_to_cstr(value)?;
    // SAFETY: The unit string belongs to this call and is freed after the lookup.
    unsafe {
        let ok = !s.is_null() && sift_rs_un_extract_unit_month_inv(core::ffi::CStr::from_ptr(s));
        mcxt_pfree(s.cast())?;
        Ok(ok)
    }
}
fn node_is_date_var(n: Expr<'_>, date_attno: i32, allow_ts_cast: bool) -> bool {
    let mut expr = n.and_then(unrelabeled);
    if allow_ts_cast
        && let Some(call) = expr.and_then(PgRef::cast::<pg::FuncExpr>)
        && matches!(call.funcid(), F_TIMESTAMP_DATE | F_TIMESTAMPTZ_DATE)
        && call.args().len() == 1
    {
        expr = call.args().get(0);
    }
    column(expr) == Some(date_attno)
}
fn month_inv_node(expr: Expr<'_>, cols: &[CSiftAggCol], date_attno: i32) -> Result<bool, SiftError> {
    let Some(n) = expr.and_then(unrelabeled) else { return Ok(true) };
    if matches!(n.tag(), NodeTag::T_Const | NodeTag::T_Param | NodeTag::T_CaseTestExpr) {
        return Ok(true);
    }
    if n.tag() == NodeTag::T_Var {
        return Ok(column(Some(n)) != Some(date_attno));
    }
    let args = if let Some(call) = n.cast::<pg::FuncExpr>() {
        if let Some(date) = match_month_trunc(Some(n), cols)?
            && date.index as i32 + 1 == date_attno
            && !matches!(date.unit, SIFT_MUNIT_DAY | SIFT_MUNIT_WEEK)
        {
            return Ok(true);
        }
        let fid = call.funcid();
        let args = call.args();
        if matches!(
            fid,
            F_EXTRACT_TEXT_DATE
                | F_DATE_PART_TEXT_DATE
                | F_DATE_PART_TEXT_TIMESTAMP
                | F_EXTRACT_TEXT_TIMESTAMP
                | F_EXTRACT_TEXT_TIMESTAMPTZ
                | F_DATE_PART_TEXT_TIMESTAMPTZ
                | F_DATE_TRUNC_TEXT_TIMESTAMP
                | F_DATE_TRUNC_TEXT_TIMESTAMPTZ
        ) && args.len() == 2
            && extract_unit_month_inv(args.get(0))?
            && node_is_date_var(args.get(1), date_attno, !matches!(fid, F_EXTRACT_TEXT_DATE | F_DATE_PART_TEXT_DATE))
        {
            return Ok(true);
        }
        if volatile(fid)? {
            return Ok(false);
        }
        args
    } else if n.tag() == NodeTag::T_OpExpr
        && let Some(op) = n.cast::<pg::OpExpr>()
    {
        let opfn = function_of(op.opno(), op.opfuncid())?;
        let args = op.args();
        if args.len() == 2 && matches!(opfn, F_DATE_GE | F_DATE_LT | F_DATE_LE | F_DATE_GT) {
            let (a, b) = (args.get(0), args.get(1));
            let (value, add_one) = if column(a) == Some(date_attno) {
                (constant(b, DATEOID), matches!(opfn, F_DATE_LE | F_DATE_GT))
            } else if column(b) == Some(date_attno) {
                (constant(a, DATEOID), matches!(opfn, F_DATE_GE | F_DATE_LT))
            } else {
                (None, false)
            };
            if let Some(d) = value.map(|v| v as i32)
                && d != i32::MIN
                && d != i32::MAX
                && (!add_one || d < i32::MAX - 1)
                && sift_rs_un_date_is_month_start(d + i32::from(add_one))
            {
                return Ok(true);
            }
        }
        if opfn == 0 || volatile(opfn)? {
            return Ok(false);
        }
        args
    } else if let Some(case) = n.cast::<pg::CaseExpr>() {
        if !month_inv_node(case.arg(), cols, date_attno)? || !month_inv_node(case.defresult(), cols, date_attno)? {
            return Ok(false);
        }
        for arm in case.args().of::<pg::CaseWhen>() {
            if !month_inv_node(arm.expr(), cols, date_attno)? || !month_inv_node(arm.result(), cols, date_attno)? {
                return Ok(false);
            }
        }
        return Ok(true);
    } else if let Some(test) = n.cast::<pg::NullTest>() {
        return Ok(column(test.arg()) == Some(date_attno) || month_inv_node(test.arg(), cols, date_attno)?);
    } else if let Some(node) = n.cast::<pg::BoolExpr>() {
        node.args()
    } else if let Some(node) = n.cast::<pg::ScalarArrayOpExpr>() {
        node.args()
    } else if let Some(node) = n.cast::<pg::CoalesceExpr>() {
        node.args()
    } else if let Some(node) = n.cast::<pg::ArrayExpr>() {
        node.elements()
    } else {
        return Ok(false);
    };
    for arg in args.iter() {
        if !month_inv_node(arg, cols, date_attno)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn volatile(fid: u32) -> Result<bool, SiftError> {
    Ok(i32::from(crate::plan::host::pg::function_info(u64::from(fid))?.volatility as u8 as i8) == PROVOLATILE_VOLATILE)
}
pub unsafe fn month_invariant_derive_inner(spec: &CSiftAggSpec, derive_idx: c_int) -> Result<bool, SiftError> {
    unsafe {
        let Some(it) = load_derive_pgexpr(spec, derive_idx, true)? else {
            return Ok(false);
        };
        if it.expr.is_null() || it.nin < 1 || contain_volatile(it.expr.cast())? {
            return Ok(false);
        }
        let date_attno = sift_rs_un_single_date_col(&it.col[..it.nin.max(0) as usize]);
        Ok(date_attno != 0 && month_inv_node(PgRef::from_raw(it.expr.cast()), &it.col[..it.nin as usize], date_attno)?)
    }
}
pub unsafe extern "C" fn sift_agg_month_invariant_derive(spec: *const CSiftAggSpec, derive_idx: c_int) -> bool {
    pg_call_ret(false, || unsafe {
        Ok(match spec.as_ref() {
            Some(spec) => month_invariant_derive_inner(spec, derive_idx)?,
            None => false,
        })
    })
}
