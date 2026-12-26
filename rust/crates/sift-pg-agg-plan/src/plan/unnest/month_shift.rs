//! Rust port of `src/host_pg/agg_plan_unnest_month_shift.c`.
//!
//! Shared shifted-month derive and jexpr recognizer for `map_preagg` and
//! `two_preagg`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::pg::{DATEOID, INT4OID, INTERVALOID, TEXTOID};
use sift_host::SiftError;

use crate::hooks::{
    sift_agg_shift_interval_ok, sift_rs_un_date_is_month_start, sift_rs_un_extract_unit_month_inv,
    sift_rs_un_month_unit_by_name,
};
use crate::hooks::{
    sift_rs_un_is_plain_date_col, sift_rs_un_rdim_iv_pay, sift_rs_un_single_date_col,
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
use crate::plan::host::unnest::ops::cat_op;
use crate::plan::host::unnest::plan_exec::exec_op;
use crate::plan::unnest::host::{
    SiftUnPgReq, TAG_ARRAYEXPR, TAG_CASETESTEXPR, UNNEST_TAG_BOOLEXPR as TAG_BOOLEXPR,
    UNNEST_TAG_CASEEXPR as TAG_CASEEXPR, UNNEST_TAG_COALESCE as TAG_COALESCE,
    UNNEST_TAG_CONST as TAG_CONST, UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR,
    UNNEST_TAG_NULLTEST as TAG_NULLTEST, UNNEST_TAG_OPEXPR as TAG_OPEXPR,
    UNNEST_TAG_PARAM as TAG_PARAM, UNNEST_TAG_SAOP as TAG_SAOP, UNNEST_TAG_VAR as TAG_VAR,
    contain_volatile, expr_type, get_opcode, list_len, list_nth, mcxt_pfree, node_inspect,
    strip_relabel_const, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::load_derive_pgexpr;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CPgInterval;

fn strip_func(n: *const c_void, fnid: u32, nargs: i32) -> Result<Option<*mut c_void>, SiftError> {
    let s = strip_relabel_const(n)?;
    let ni = node_inspect(s)?;
    if ni.tag == TAG_FUNCEXPR && ni.u32s[0] == fnid && list_len(ni.ptrs[0])? == nargs {
        Ok(Some(ni.ptrs[0]))
    } else {
        Ok(None)
    }
}

fn match_date_var(
    n: *const c_void,
    cols: &[CSiftAggCol],
    munit: u32,
    unit_out: &mut u32,
    date_col_out: Option<&mut CSiftAggCol>,
    col_idx_out: Option<&mut c_int>,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n)?;
    let vn = node_inspect(s)?;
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
    // SAFETY: `dc` is a valid `CSiftAggCol`.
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
    n: *const c_void,
    cols: &[CSiftAggCol],
    unit_out: &mut u32,
    date_col_out: Option<&mut CSiftAggCol>,
    col_idx_out: Option<&mut c_int>,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n)?;
    let fi = node_inspect(s)?;
    if fi.tag != TAG_FUNCEXPR {
        return Ok(false);
    }
    let tz = fi.u32s[0] == F_DATE_TIMESTAMPTZ;
    if (!tz && fi.u32s[0] != F_DATE_TIMESTAMP) || list_len(fi.ptrs[0])? != 1 {
        return Ok(false);
    }
    let Some(targs) = strip_func(
        list_nth(fi.ptrs[0], 0)?,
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
    let u = node_inspect(strip_relabel_const(list_nth(targs, 0)?)?)?;
    if u.tag != TAG_CONST || u.i32s[2] != 0 || u.u32s[0] != TEXTOID {
        return Ok(false);
    }
    let unit_str = text_datum_to_cstr(u.u64s[0])?;
    let mut munit = SIFT_MUNIT_MONTH;
    // SAFETY: `unit_str` is a valid NUL-terminated C string from `TextDatumGetCString`.
    let matched = unsafe { sift_rs_un_month_unit_by_name(unit_str, &mut munit) };
    mcxt_pfree(unit_str.cast())?;
    if !matched {
        return Ok(false);
    }
    let Some(sargs) = strip_func(
        list_nth(targs, 1)?,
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
        list_nth(sargs, 0)?,
        cols,
        munit,
        unit_out,
        date_col_out,
        col_idx_out,
    )
}

fn split_shifted_month_op(
    expr: *const c_void,
) -> Result<Option<(*mut c_void, *mut c_void, bool, bool)>, SiftError> {
    let n = strip_relabel_const(expr)?;
    if n.is_null() || expr_type(n)? != DATEOID {
        return Ok(None);
    }
    let ni = node_inspect(n)?;
    if ni.tag == TAG_OPEXPR {
        if list_len(ni.ptrs[0])? != 2 {
            return Ok(None);
        }
        let opfn = if ni.u32s[1] != 0 {
            ni.u32s[1]
        } else {
            get_opcode(ni.u32s[0])?
        };
        if opfn == F_DATE_PLI || opfn == F_DATE_MII {
            return Ok(Some((
                list_nth(ni.ptrs[0], 0)?,
                list_nth(ni.ptrs[0], 1)?,
                true,
                opfn == F_DATE_MII,
            )));
        }
        if opfn == F_INTEGER_PL_DATE {
            return Ok(Some((
                list_nth(ni.ptrs[0], 1)?,
                list_nth(ni.ptrs[0], 0)?,
                true,
                false,
            )));
        }
        return Ok(None);
    }
    if ni.tag != TAG_FUNCEXPR || ni.u32s[0] != F_DATE_TIMESTAMP || list_len(ni.ptrs[0])? != 1 {
        return Ok(None);
    }
    let inner = node_inspect(strip_relabel_const(list_nth(ni.ptrs[0], 0)?)?)?;
    if inner.tag != TAG_OPEXPR || list_len(inner.ptrs[0])? != 2 {
        return Ok(None);
    }
    let opfn = if inner.u32s[1] != 0 {
        inner.u32s[1]
    } else {
        get_opcode(inner.u32s[0])?
    };
    if opfn == F_DATE_PL_INTERVAL {
        return Ok(Some((
            list_nth(inner.ptrs[0], 0)?,
            list_nth(inner.ptrs[0], 1)?,
            false,
            false,
        )));
    }
    if opfn == F_INTERVAL_PL_DATE {
        return Ok(Some((
            list_nth(inner.ptrs[0], 1)?,
            list_nth(inner.ptrs[0], 0)?,
            false,
            false,
        )));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn match_month_expr(
    expr: *const c_void,
    cols: &[CSiftAggCol],
    check_iv_bound: bool,
    munit: &mut u32,
    mut date_col: Option<&mut CSiftAggCol>,
    mut date_idx: Option<&mut c_int>,
    iv_var: &mut *mut c_void,
    const_iv: &mut CPgInterval,
) -> Result<bool, SiftError> {
    *iv_var = ptr::null_mut();
    *const_iv = CPgInterval {
        time: 0,
        day: 0,
        month: 0,
    };
    let Some((dt_node, iv_raw, int_days, neg_days)) = split_shifted_month_op(expr)? else {
        return match_month_trunc(expr, cols, munit, date_col, date_idx);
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
    let iv_node = strip_relabel_const(iv_raw)?;
    let ivi = node_inspect(iv_node)?;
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
        *iv_var = iv_node;
        return Ok(true);
    }
    if ivi.tag == TAG_CONST {
        if ivi.i32s[2] != 0 || ivi.u32s[0] != INTERVALOID {
            return Ok(false);
        }
        let mut ir = SiftUnPgReq::default();
        ir.i32s[0] = 7;
        ir.u64s[0] = ivi.u64s[0];
        ir.p[0] = (const_iv as *mut CPgInterval).cast();
        exec_op(3, ir)?;
        let iv_ok = if check_iv_bound {
            // SAFETY: `const_iv` is valid.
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
        *iv_var = iv_node;
        return Ok(true);
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn month_expr_derive_inner(
    spec_ptr: *const CSiftAggSpec,
    derive_idx: c_int,
    _rdim: c_int,
    unit_out: *mut u32,
    date_col_out: *mut CSiftAggCol,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let Some(it) = load_derive_pgexpr(spec_ptr, derive_idx, true)? else {
            return Ok(false);
        };
        let mut munit = SIFT_MUNIT_MONTH;
        let mut date_col = CSiftAggCol::zeroed();
        let mut iv_var = ptr::null_mut();
        let mut iv = CPgInterval {
            time: 0,
            day: 0,
            month: 0,
        };
        if it.restype != DATEOID
            || it.nin != 1
            || !match_month_expr(
                it.expr,
                &it.col[..it.nin as usize],
                true,
                &mut munit,
                Some(&mut date_col),
                None,
                &mut iv_var,
                &mut iv,
            )?
            || !iv_var.is_null()
        {
            return Ok(false);
        }
        if !unit_out.is_null() {
            *unit_out = munit;
        }
        if !date_col_out.is_null() {
            *date_col_out = date_col;
        }
        if !iv_pay_out.is_null() {
            *iv_pay_out = -1;
        }
        if !const_iv_out.is_null() {
            *const_iv_out = iv;
        }
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_month_expr_derive`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/cells.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_month_expr_derive(
    spec: *const CSiftAggSpec,
    derive_idx: c_int,
    rdim: c_int,
    unit_out: *mut u32,
    date_col_out: *mut CSiftAggCol,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe {
            month_expr_derive_inner(
                spec,
                derive_idx,
                rdim,
                unit_out,
                date_col_out,
                iv_pay_out,
                const_iv_out,
            )
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn month_expr_jexpr_inner(
    spec_ptr: *const CSiftAggSpec,
    jexpr_idx: c_int,
    rdim: c_int,
    check_iv_bound: bool,
    unit_out: *mut u32,
    date_rcol_out: *mut c_int,
    iv_pay_out: *mut c_int,
    const_iv_out: *mut CPgInterval,
) -> Result<bool, SiftError> {
    if spec_ptr.is_null() {
        return Ok(false);
    }
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let x = (*spec_ptr).ext;
        if x.is_null() || jexpr_idx < 0 || jexpr_idx >= list_len((*x).jexpr)? {
            return Ok(false);
        }
        let mut munit = SIFT_MUNIT_MONTH;
        let mut date_rcol = -1;
        let mut iv_var = ptr::null_mut();
        let mut iv = CPgInterval {
            time: 0,
            day: 0,
            month: 0,
        };
        let x_ref = &*x;
        let nrcol = (x_ref.nrcol as usize).min(sift_pg_agg_abi::agg::SIFT_AGG_RESID_COLS);
        if !match_month_expr(
            list_nth(x_ref.jexpr, jexpr_idx)?,
            &x_ref.rcol[..nrcol],
            check_iv_bound,
            &mut munit,
            None,
            Some(&mut date_rcol),
            &mut iv_var,
            &mut iv,
        )? {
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
        if !unit_out.is_null() {
            *unit_out = munit;
        }
        if !date_rcol_out.is_null() {
            *date_rcol_out = date_rcol;
        }
        if !iv_pay_out.is_null() {
            *iv_pay_out = iv_pay;
        }
        if !const_iv_out.is_null() {
            *const_iv_out = iv;
        }
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_month_expr_jexpr`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/cells_int.h`.
#[unsafe(no_mangle)]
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
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe {
            month_expr_jexpr_inner(
                spec,
                jexpr_idx,
                rdim,
                check_iv_bound,
                unit_out,
                date_rcol_out,
                iv_pay_out,
                const_iv_out,
            )
        }
    })
}

fn extract_unit_month_inv(unit_node: *const c_void) -> Result<bool, SiftError> {
    let u = node_inspect(strip_relabel_const(unit_node)?)?;
    if u.tag != TAG_CONST || u.i32s[2] != 0 || u.u32s[0] != TEXTOID {
        return Ok(false);
    }
    let s = text_datum_to_cstr(u.u64s[0])?;
    // SAFETY: `s` is a valid C string.
    let ok = unsafe { sift_rs_un_extract_unit_month_inv(s) };
    mcxt_pfree(s.cast())?;
    Ok(ok)
}

fn node_is_date_var(
    n: *const c_void,
    date_attno: i32,
    allow_ts_cast: bool,
) -> Result<bool, SiftError> {
    let mut s = strip_relabel_const(n)?;
    if s.is_null() {
        return Ok(false);
    }
    let mut ni = node_inspect(s)?;
    if allow_ts_cast && ni.tag == TAG_FUNCEXPR {
        if (ni.u32s[0] == F_TIMESTAMP_DATE || ni.u32s[0] == F_TIMESTAMPTZ_DATE)
            && list_len(ni.ptrs[0])? == 1
        {
            s = strip_relabel_const(list_nth(ni.ptrs[0], 0)?)?;
            ni = node_inspect(s)?;
        }
    }
    Ok(ni.tag == TAG_VAR
        && ni.i32s[0] as u32 == SIFT_AGG_PGX_RELID
        && ni.i32s[2] == 0
        && ni.i32s[1] == date_attno)
}

fn month_inv_list(
    args: *const c_void,
    cols: &[CSiftAggCol],
    date_attno: i32,
) -> Result<bool, SiftError> {
    for i in 0..list_len(args)? {
        if !month_inv_node(list_nth(args, i)?, cols, date_attno)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn month_inv_node(
    n: *const c_void,
    cols: &[CSiftAggCol],
    date_attno: i32,
) -> Result<bool, SiftError> {
    let s = strip_relabel_const(n)?;
    let ni = node_inspect(s)?;
    if matches!(ni.tag, 0 | TAG_CONST | TAG_PARAM | TAG_CASETESTEXPR) {
        return Ok(true);
    }
    if ni.tag == TAG_VAR {
        return Ok(!(ni.i32s[0] as u32 == SIFT_AGG_PGX_RELID
            && ni.i32s[2] == 0
            && ni.i32s[1] == date_attno));
    }
    if ni.tag == TAG_FUNCEXPR {
        let mut munit = SIFT_MUNIT_MONTH;
        let mut cidx = -1;
        if match_month_trunc(s, cols, &mut munit, None, Some(&mut cidx))?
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
        ) && list_len(ni.ptrs[0])? == 2
            && extract_unit_month_inv(list_nth(ni.ptrs[0], 0)?)?
            && node_is_date_var(
                list_nth(ni.ptrs[0], 1)?,
                date_attno,
                fid != F_EXTRACT_TEXT_DATE && fid != F_DATE_PART_TEXT_DATE,
            )?
        {
            return Ok(true);
        }
        if (fid == F_DATE_TRUNC_TEXT_TIMESTAMP || fid == F_DATE_TRUNC_TEXT_TIMESTAMPTZ)
            && list_len(ni.ptrs[0])? == 2
            && extract_unit_month_inv(list_nth(ni.ptrs[0], 0)?)?
            && node_is_date_var(list_nth(ni.ptrs[0], 1)?, date_attno, true)?
        {
            return Ok(true);
        }
        let mut vr = SiftUnPgReq::default();
        vr.u32s[0] = fid;
        if cat_op(13, vr)?.u64s[0] as i32 == PROVOLATILE_VOLATILE {
            return Ok(false);
        }
        return month_inv_list(ni.ptrs[0], cols, date_attno);
    }
    if ni.tag == TAG_OPEXPR {
        let opfn = if ni.u32s[1] != 0 {
            ni.u32s[1]
        } else {
            get_opcode(ni.u32s[0])?
        };
        if list_len(ni.ptrs[0])? == 2
            && matches!(opfn, F_DATE_GE | F_DATE_LT | F_DATE_LE | F_DATE_GT)
        {
            let a = strip_relabel_const(list_nth(ni.ptrs[0], 0)?)?;
            let b = strip_relabel_const(list_nth(ni.ptrs[0], 1)?)?;
            let an = node_inspect(a)?;
            let bn = node_inspect(b)?;
            let (cn, add_one) = if node_is_date_var(a, date_attno, false)? && bn.tag == TAG_CONST {
                (Some(bn), opfn == F_DATE_LE || opfn == F_DATE_GT)
            } else if node_is_date_var(b, date_attno, false)? && an.tag == TAG_CONST {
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
        let mut vr = SiftUnPgReq::default();
        vr.u32s[0] = opfn;
        if cat_op(13, vr)?.u64s[0] as i32 == PROVOLATILE_VOLATILE {
            return Ok(false);
        }
        return month_inv_list(ni.ptrs[0], cols, date_attno);
    }
    if ni.tag == TAG_CASEEXPR {
        if !month_inv_node(ni.ptrs[0], cols, date_attno)?
            || !month_inv_node(ni.ptrs[2], cols, date_attno)?
        {
            return Ok(false);
        }
        for i in 0..list_len(ni.ptrs[1])? {
            let w = node_inspect(list_nth(ni.ptrs[1], i)?)?;
            if !month_inv_node(w.ptrs[0], cols, date_attno)?
                || !month_inv_node(w.ptrs[1], cols, date_attno)?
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
        return month_inv_list(ni.ptrs[0], cols, date_attno);
    }
    if ni.tag == TAG_NULLTEST {
        if node_is_date_var(ni.ptrs[0], date_attno, false)? {
            return Ok(true);
        }
        return month_inv_node(ni.ptrs[0], cols, date_attno);
    }
    Ok(false)
}

pub unsafe fn month_invariant_derive_inner(
    spec_ptr: *const CSiftAggSpec,
    derive_idx: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `spec_ptr` is valid.
    unsafe {
        let Some(it) = load_derive_pgexpr(spec_ptr, derive_idx, true)? else {
            return Ok(false);
        };
        if it.expr.is_null() || it.nin < 1 || contain_volatile(it.expr)? {
            return Ok(false);
        }
        let date_attno = sift_rs_un_single_date_col(it.col.as_ptr(), it.nin);
        Ok(date_attno != 0 && month_inv_node(it.expr, &it.col[..it.nin as usize], date_attno)?)
    }
}

/// Exported C-ABI replacement for `sift_agg_month_invariant_derive`.
///
/// # Safety
/// `spec` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_month_invariant_derive(
    spec: *const CSiftAggSpec,
    derive_idx: c_int,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `spec` is valid.
        unsafe { month_invariant_derive_inner(spec, derive_idx) }
    })
}
