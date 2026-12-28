use crate::hooks::{
    sift_agg_shift_interval_ok, sift_rs_un_date_is_month_start, sift_rs_un_extract_unit_month_inv,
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
use crate::plan::unnest::host::UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR;
use crate::plan::unnest::host::UNNEST_TAG_CASEEXPR as TAG_CASEEXPR;
use crate::plan::unnest::host::UNNEST_TAG_COALESCE as TAG_COALESCE;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_PARAM as TAG_PARAM;
use crate::plan::unnest::host::UNNEST_TAG_SAOP as TAG_SAOP;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{TAG_ARRAYEXPR, TAG_CASETESTEXPR, requests};
use crate::plan::unnest::host::{
    contain_volatile, expr_type, get_opcode, list_len, list_nth, mcxt_pfree, node_inspect,
    strip_relabel_const, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::load_derive_pgexpr;
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::{DATEOID, INT4OID, INTERVALOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CPgInterval;
fn strip_func(
    n: *const sift_abi::PgNode,
    fnid: u32,
    nargs: i32,
) -> Result<Option<*mut sift_abi::handles::FuncExpr>, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    let ni = node_inspect(s.cast())?;
    if ni.tag == TAG_FUNCEXPR && ni.u32s[0] == fnid && list_len(ni.ptrs[0].cast())? == nargs {
        Ok(Some(ni.ptrs[0].cast()))
    } else {
        Ok(None)
    }
}
fn match_date_var(
    n: *const sift_abi::PgNode,
    cols: &[CSiftAggCol],
    munit: u32,
    unit_out: &mut u32,
    date_col_out: Option<&mut CSiftAggCol>,
    col_idx_out: Option<&mut c_int>,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    let vn = node_inspect(s.cast())?;
    if vn.tag != TAG_VAR
        || vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID
        || vn.i32s[2] != 0
        || vn.i32s[1] < 1
        || vn.i32s[1] as usize > cols.len()
    {
        return Ok(false);
    }
    let idx = (vn.i32s[1] - 1) as usize;
    let dc = &cols[idx];
    if !unsafe { sift_rs_un_is_plain_date_col(dc) } {
        return Ok(false);
    }
    *unit_out = munit;
    if let Some(d) = date_col_out {
        *d = *dc;
    }
    if let Some(ci) = col_idx_out {
        *ci = idx as c_int;
    }
    Ok(true)
}
fn match_month_trunc(
    n: *const sift_abi::PgNode,
    cols: &[CSiftAggCol],
    unit_out: &mut u32,
    date_col_out: Option<&mut CSiftAggCol>,
    col_idx_out: Option<&mut c_int>,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n.cast())?;
    let fi = node_inspect(s.cast())?;
    if fi.tag != TAG_FUNCEXPR {
        return Ok(false);
    }
    let tz = fi.u32s[0] == F_DATE_TIMESTAMPTZ;
    if (!tz && fi.u32s[0] != F_DATE_TIMESTAMP) || list_len(fi.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let Some(targs) = strip_func(
        list_nth(fi.ptrs[0].cast(), 0)?.cast(),
        if tz {
            F_DATE_TRUNC_TEXT_TIMESTAMPTZ
        } else {
            F_DATE_TRUNC_TEXT_TIMESTAMP
        },
        2,
    )?
    else {
        return Ok(false);
    };
    let u = node_inspect(strip_relabel_const(list_nth(targs.cast(), 0)?.cast())?.cast())?;
    if u.tag != TAG_CONST || u.i32s[2] != 0 || u.u32s[0] != TEXTOID {
        return Ok(false);
    }
    let unit_str = text_datum_to_cstr(u.u64s[0])?;
    let mut munit = SIFT_MUNIT_MONTH;
    let matched = unsafe { sift_rs_un_month_unit_by_name(unit_str, &mut munit) };
    mcxt_pfree(unit_str.cast())?;
    if !matched {
        return Ok(false);
    }
    let Some(sargs) = strip_func(
        list_nth(targs.cast(), 1)?.cast(),
        if tz {
            F_TIMESTAMPTZ_DATE
        } else {
            F_TIMESTAMP_DATE
        },
        1,
    )?
    else {
        return Ok(false);
    };
    match_date_var(
        list_nth(sargs.cast(), 0)?,
        cols,
        munit,
        unit_out,
        date_col_out,
        col_idx_out,
    )
}
fn split_shifted_month_op(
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
                list_nth(ni.ptrs[0].cast(), 0)?,
                list_nth(ni.ptrs[0].cast(), 1)?,
                true,
                opfn == F_DATE_MII,
            )));
        }
        if opfn == F_INTEGER_PL_DATE {
            return Ok(Some((
                list_nth(ni.ptrs[0].cast(), 1)?,
                list_nth(ni.ptrs[0].cast(), 0)?,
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
    let inner = node_inspect(strip_relabel_const(list_nth(ni.ptrs[0].cast(), 0)?.cast())?.cast())?;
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
            list_nth(inner.ptrs[0].cast(), 0)?,
            list_nth(inner.ptrs[0].cast(), 1)?,
            false,
            false,
        )));
    }
    if opfn == F_INTERVAL_PL_DATE {
        return Ok(Some((
            list_nth(inner.ptrs[0].cast(), 1)?,
            list_nth(inner.ptrs[0].cast(), 0)?,
            false,
            false,
        )));
    }
    Ok(None)
}
struct MatchMonthExprArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    expr: *const sift_abi::PgNode,
    cols: &'a0 [CSiftAggCol],
    check_iv_bound: bool,
    munit: &'a1 mut u32,
    date_col: Option<&'a2 mut CSiftAggCol>,
    date_idx: Option<&'a3 mut c_int>,
    iv_var: &'a4 mut *mut sift_abi::PgNode,
    const_iv: &'a5 mut CPgInterval,
}
fn match_month_expr(
    MatchMonthExprArgs {
        expr,
        cols,
        check_iv_bound,
        munit,
        mut date_col,
        mut date_idx,
        iv_var,
        const_iv,
    }: MatchMonthExprArgs<'_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    *iv_var = ptr::null_mut();
    *const_iv = CPgInterval {
        time: 0,
        day: 0,
        month: 0,
    };
    let Some((dt_node, iv_raw, int_days, neg_days)) = split_shifted_month_op(expr)? else {
        return match_month_trunc(expr.cast(), cols, munit, date_col, date_idx);
    };
    let mut matched = match_month_trunc(
        dt_node,
        cols,
        munit,
        date_col.as_deref_mut(),
        date_idx.as_deref_mut(),
    )?;
    if !matched {
        matched = match_date_var(dt_node, cols, SIFT_MUNIT_DAY, munit, date_col, date_idx)?;
    }
    if !matched {
        return Ok(false);
    }
    let iv_node = strip_relabel_const(iv_raw.cast())?;
    let ivi = node_inspect(iv_node.cast())?;
    if int_days {
        if ivi.tag == TAG_CONST {
            if ivi.i32s[2] != 0 || ivi.u32s[0] != INT4OID {
                return Ok(false);
            }
            let mut days = i64::from(ivi.u64s[0] as i32);
            if neg_days {
                days = -days;
            }
            if !(-365_000..=365_000).contains(&days) {
                return Ok(false);
            }
            const_iv.day = days as i32;
            return Ok(true);
        }
        if neg_days || ivi.tag != TAG_VAR {
            return Ok(false);
        }
        *iv_var = iv_node.cast();
        return Ok(true);
    }
    if ivi.tag == TAG_CONST {
        if ivi.i32s[2] != 0 || ivi.u32s[0] != INTERVALOID {
            return Ok(false);
        }
        let mut ir = requests::Datum::default();
        ir.i32s[0] = 7;
        ir.u64s[0] = ivi.u64s[0];
        ir.arg0 = core::ptr::from_mut(const_iv).cast();
        ir.execute()?;
        let iv_ok = if check_iv_bound {
            unsafe { sift_agg_shift_interval_ok(const_iv) }
        } else {
            let not_fin = (const_iv.month == i32::MIN
                && const_iv.day == i32::MIN
                && const_iv.time == i64::MIN)
                || (const_iv.month == i32::MAX
                    && const_iv.day == i32::MAX
                    && const_iv.time == i64::MAX);
            !not_fin && const_iv.time == 0
        };
        return Ok(iv_ok);
    }
    if ivi.tag == TAG_VAR {
        *iv_var = iv_node.cast();
        return Ok(true);
    }
    Ok(false)
}
pub unsafe fn month_expr_derive_inner(
    spec_ptr: *const CSiftAggSpec,
    derive_idx: c_int,
    _rdim: c_int,
    unit_out: *mut u32,
    date_col_out: *mut CSiftAggCol,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(it) = load_derive_pgexpr(spec_ptr, derive_idx, true)? else {
            return Ok(false);
        };
        let mut munit = SIFT_MUNIT_MONTH;
        let mut date_col = CSiftAggCol::default();
        let mut iv_var = ptr::null_mut();
        let mut iv = CPgInterval {
            time: 0,
            day: 0,
            month: 0,
        };
        if it.restype != DATEOID
            || it.nin != 1
            || !match_month_expr(MatchMonthExprArgs {
                expr: it.expr.cast(),
                cols: &it.col[..it.nin as usize],
                check_iv_bound: true,
                munit: &mut munit,
                date_col: Some(&mut date_col),
                date_idx: None,
                iv_var: &mut iv_var,
                const_iv: &mut iv,
            })?
            || !iv_var.is_null()
        {
            return Ok(false);
        }
        sift_pg_base::guard::write_opt(unit_out, munit);
        sift_pg_base::guard::write_opt(date_col_out, date_col);
        sift_pg_base::guard::write_opt(iv_pay_out, -1);
        sift_pg_base::guard::write_opt(const_iv_out, iv);
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_agg_month_expr_derive(
    spec: *const CSiftAggSpec,
    derive_idx: c_int,
    rdim: c_int,
    unit_out: *mut u32,
    date_col_out: *mut CSiftAggCol,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> bool {
    pg_call_ret(false, || unsafe {
        month_expr_derive_inner(
            spec,
            derive_idx,
            rdim,
            unit_out,
            date_col_out,
            iv_pay_out,
            const_iv_out,
        )
    })
}
#[derive(Debug)]
pub struct MonthExprJexprInnerArgs {
    pub spec_ptr: *const CSiftAggSpec,
    pub jexpr_idx: c_int,
    pub rdim: c_int,
    pub check_iv_bound: bool,
    pub unit_out: *mut u32,
    pub date_rcol_out: *mut c_int,
    pub iv_pay_out: *mut c_int,
    pub const_iv_out: *mut CPgInterval,
}
pub unsafe fn month_expr_jexpr_inner(
    MonthExprJexprInnerArgs {
        spec_ptr,
        jexpr_idx,
        rdim,
        check_iv_bound,
        unit_out,
        date_rcol_out,
        iv_pay_out,
        const_iv_out,
    }: MonthExprJexprInnerArgs,
) -> Result<bool, SiftError> {
    if spec_ptr.is_null() {
        return Ok(false);
    }
    unsafe {
        let x = (*spec_ptr).ext;
        if x.is_null() || jexpr_idx < 0 || jexpr_idx >= list_len((*x).jexpr.cast())? {
            return Ok(false);
        }
        let mut munit = SIFT_MUNIT_MONTH;
        let (mut date_rcol, mut iv_var) = (-1, ptr::null_mut());
        let mut iv = CPgInterval {
            time: 0,
            day: 0,
            month: 0,
        };
        let x_ref = &*x;
        let nrcol = (x_ref.nrcol as usize).min(sift_pg_agg_abi::agg::SIFT_AGG_RESID_COLS);
        if !match_month_expr(MatchMonthExprArgs {
            expr: list_nth(x_ref.jexpr.cast(), jexpr_idx)?.cast(),
            cols: &x_ref.rcol[..nrcol],
            check_iv_bound,
            munit: &mut munit,
            date_col: None,
            date_idx: Some(&mut date_rcol),
            iv_var: &mut iv_var,
            const_iv: &mut iv,
        })? {
            return Ok(false);
        }
        let mut iv_pay = -1;
        if !iv_var.is_null() {
            let vn = node_inspect(iv_var)?;
            if vn.i32s[0] as u32 != SIFT_AGG_PGX_RELID || vn.i32s[2] != 0 {
                return Ok(false);
            }
            iv_pay = sift_rs_un_rdim_iv_pay(x, rdim, vn.i32s[1]);
            if iv_pay < 0 {
                return Ok(false);
            }
        }
        sift_pg_base::guard::write_opt(unit_out, munit);
        sift_pg_base::guard::write_opt(date_rcol_out, date_rcol);
        sift_pg_base::guard::write_opt(iv_pay_out, iv_pay);
        sift_pg_base::guard::write_opt(const_iv_out, iv);
        Ok(true)
    }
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
        month_expr_jexpr_inner(MonthExprJexprInnerArgs {
            spec_ptr: spec,
            jexpr_idx,
            rdim,
            check_iv_bound,
            unit_out,
            date_rcol_out,
            iv_pay_out,
            const_iv_out,
        })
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
            s = strip_relabel_const(list_nth(ni.ptrs[0].cast(), 0)?.cast())?;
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
    for i in 0..list_len(args.cast())? {
        if !month_inv_node(list_nth(args.cast(), i)?, cols, date_attno)? {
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
        let (mut munit, mut cidx) = (SIFT_MUNIT_MONTH, -1);
        if match_month_trunc(s.cast(), cols, &mut munit, None, Some(&mut cidx))?
            && cidx + 1 == date_attno
            && munit != SIFT_MUNIT_DAY
            && munit != SIFT_MUNIT_WEEK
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
            && extract_unit_month_inv(list_nth(ni.ptrs[0].cast(), 0)?.cast())?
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
            && extract_unit_month_inv(list_nth(ni.ptrs[0].cast(), 0)?.cast())?
            && node_is_date_var(list_nth(ni.ptrs[0].cast(), 1)?.cast(), date_attno, true)?
        {
            return Ok(true);
        }
        let mut vr = requests::FunctionInfo::default();
        vr.u32s[0] = fid;
        if vr.execute(13)?.u64s[0] as i32 == PROVOLATILE_VOLATILE {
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
            let a = strip_relabel_const(list_nth(ni.ptrs[0].cast(), 0)?.cast())?;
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
        let mut vr = requests::FunctionInfo::default();
        vr.u32s[0] = opfn;
        if vr.execute(13)?.u64s[0] as i32 == PROVOLATILE_VOLATILE {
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
        for i in 0..list_len(ni.ptrs[1].cast())? {
            let w = node_inspect(list_nth(ni.ptrs[1].cast(), i)?)?;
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
