//! Thin PG host callback wrapper (`sift_test_pg_op`) and unified SQL test dispatcher
//! (`sift_rs_test_sql_dispatch`) for all 35 `sift._test_*` SQL functions (`testing` only).

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::pg::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::test::radix::run_radix_par;
use crate::agg::exec::test::store_bridge::{
    run_agg_card, run_agg_check, run_agg_filter, run_agg_guards, run_agg_query_rls, run_store_ops,
    run_store_rows,
};
use crate::agg::exec::test::suites::{
    run_agg_cost, run_aggkern_equiv, run_aggkern_level, run_apipe, run_apipe_filter,
    run_dist_cells, run_dist_set, run_du_bucket, run_du_stats, run_ht_ext, run_ht_grow,
    run_ht_text_groups, run_salted_ht, run_sip, run_sip_adapt, run_sip_filter, run_sorts,
    run_stream_exec,
};
use crate::agg::exec::test::suites_topn::{
    run_agg_explain, run_f64_order, run_topn, run_topn_stats, run_window_tail_tie,
};
use crate::agg::exec::test::vexpr::{run_vexpr, run_vexpr_compiles};
use crate::agg::exec::test::win::{run_window, run_window_stats};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftTestPgArgs {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub u3: u64,
    pub i0: i64,
    pub i1: i64,
    pub n0: i32,
    pub n1: i32,
    pub f0: f64,
    pub f1: f64,
    pub b0: bool,
    pub b1: bool,
}

impl Default for SiftTestPgArgs {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            u0: 0,
            u1: 0,
            u2: 0,
            u3: 0,
            i0: 0,
            i1: 0,
            n0: 0,
            n1: 0,
            f0: 0.0,
            f1: 0.0,
            b0: false,
            b1: false,
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_test_pg_op(
        op: u32,
        a: *mut SiftTestPgArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) type TestResult<T> = Result<T, SiftStatus>;

#[inline]
pub(crate) fn pg_op(op: u32, a: &mut SiftTestPgArgs, err: *mut SiftErrBuf) -> TestResult<()> {
    // SAFETY: `sift_test_pg_op` wraps PG calls inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_test_pg_op(op, a, err) };
    if st.is_ok() { Ok(()) } else { Err(st) }
}

pub(crate) fn fc_arg(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool, i32)> {
    let mut a = SiftTestPgArgs {
        p0: fcinfo,
        n0: idx,
        ..Default::default()
    };
    pg_op(1, &mut a, err)?;
    Ok((a.u0, a.b0, a.n1))
}

pub(crate) fn fc_i64(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<i64> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as i64)
}

pub(crate) fn fc_i32(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<i32> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as i32)
}

pub(crate) fn fc_oid(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<u32> {
    Ok(fc_arg(fcinfo, idx, err)?.0 as u32)
}

pub(crate) fn fc_bool(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<bool> {
    Ok(fc_arg(fcinfo, idx, err)?.0 != 0)
}

pub(crate) fn fc_f64(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<f64> {
    Ok(f64::from_bits(fc_arg(fcinfo, idx, err)?.0))
}

pub(crate) fn datum_to_string(datum: u64, err: *mut SiftErrBuf) -> TestResult<String> {
    let mut a = SiftTestPgArgs {
        u0: datum,
        n0: 0,
        ..Default::default()
    };
    pg_op(2, &mut a, err)?;
    if a.p0.is_null() {
        return Ok(String::new());
    }
    // SAFETY: `p0` is a NUL-terminated palloc'd C string from `text_to_cstring`.
    Ok(unsafe { CStr::from_ptr(a.p0.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned())
}

pub(crate) fn fc_string(fcinfo: *mut c_void, idx: i32, err: *mut SiftErrBuf) -> TestResult<String> {
    let (d, isnull, _) = fc_arg(fcinfo, idx, err)?;
    if isnull {
        return Ok(String::new());
    }
    datum_to_string(d, err)
}

pub(crate) fn str_to_text_datum(s: &str, err: *mut SiftErrBuf) -> TestResult<u64> {
    let cs = CString::new(s).unwrap_or_else(|_| CString::new("").unwrap_or_default());
    let mut a = SiftTestPgArgs {
        p0: cs.as_ptr().cast_mut().cast(),
        n0: 1,
        ..Default::default()
    };
    pg_op(2, &mut a, err)?;
    Ok(a.u0)
}

pub(crate) fn deconstruct_arr(
    arr_datum: u64,
    oid: u32,
    err: *mut SiftErrBuf,
) -> TestResult<(*const u64, *const bool, usize)> {
    let mut a = SiftTestPgArgs {
        u0: arr_datum,
        n0: oid as i32,
        ..Default::default()
    };
    pg_op(3, &mut a, err)?;
    Ok((a.p0.cast(), a.p1.cast(), a.n1.max(0) as usize))
}

fn read_prim_arr<T: Copy>(
    fcinfo: *mut c_void,
    idx: i32,
    oid: u32,
    default: T,
    conv: fn(u64) -> T,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<T>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx, err)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    let (dp, np, n) = deconstruct_arr(d, oid, err)?;
    let mut vals = Vec::with_capacity(n);
    let mut nulls = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `dp` and `np` cover `n` elements.
        let nl = unsafe { *np.add(i) };
        let v = if nl {
            default
        } else {
            conv(unsafe { *dp.add(i) })
        };
        vals.push(v);
        nulls.push(nl);
    }
    Ok((vals, nulls))
}

pub(crate) fn read_i64_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<i64>, Vec<bool>)> {
    read_prim_arr(fcinfo, idx, INT8OID, 0, |v| v as i64, err)
}

pub(crate) fn read_i32_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<i32>, Vec<bool>)> {
    read_prim_arr(fcinfo, idx, INT4OID, 0, |v| v as i32, err)
}

pub(crate) fn read_f64_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<f64>, Vec<bool>)> {
    read_prim_arr(fcinfo, idx, FLOAT8OID, 0.0, f64::from_bits, err)
}

pub(crate) fn read_bool_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<bool>, Vec<bool>)> {
    read_prim_arr(fcinfo, idx, BOOLOID, false, |v| v != 0, err)
}

pub(crate) fn read_text_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<String>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx, err)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    let (dp, np, n) = deconstruct_arr(d, TEXTOID, err)?;
    let mut vals = Vec::with_capacity(n);
    let mut nulls = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `dp` and `np` cover `n` elements.
        let nl = unsafe { *np.add(i) };
        let s = if nl {
            String::new()
        } else {
            datum_to_string(unsafe { *dp.add(i) }, err)?
        };
        vals.push(s);
        nulls.push(nl);
    }
    Ok((vals, nulls))
}

pub(crate) fn read_raw_arr(
    fcinfo: *mut c_void,
    idx: i32,
    oid: u32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx, err)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    let (dp, np, n) = deconstruct_arr(d, oid, err)?;
    let mut vals = Vec::with_capacity(n);
    let mut nulls = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `dp` and `np` cover `n` elements.
        nulls.push(unsafe { *np.add(i) });
        vals.push(unsafe { *dp.add(i) });
    }
    Ok((vals, nulls))
}

pub(crate) fn init_srf(fcinfo: *mut c_void, err: *mut SiftErrBuf) -> TestResult<*mut c_void> {
    let mut a = SiftTestPgArgs {
        p0: fcinfo,
        ..Default::default()
    };
    pg_op(4, &mut a, err)?;
    Ok(a.p1)
}

pub(crate) fn srf_put(
    rsi: *mut c_void,
    vals: &[u64],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> TestResult<()> {
    let mut a = SiftTestPgArgs {
        p0: rsi,
        p1: vals.as_ptr().cast_mut().cast(),
        p2: nulls.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    pg_op(5, &mut a, err)
}

pub(crate) fn form_tuple(
    fcinfo: *mut c_void,
    vals: &[u64],
    nulls: &[bool],
    err: *mut SiftErrBuf,
) -> TestResult<u64> {
    let mut a = SiftTestPgArgs {
        p0: fcinfo,
        p1: vals.as_ptr().cast_mut().cast(),
        p2: nulls.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    pg_op(6, &mut a, err)?;
    Ok(a.u0)
}

pub(crate) fn make_text_array(strs: &[Option<String>], err: *mut SiftErrBuf) -> TestResult<u64> {
    let mut datums = Vec::with_capacity(strs.len());
    let mut nulls = Vec::with_capacity(strs.len());
    for s in strs {
        match s {
            Some(t) => {
                datums.push(str_to_text_datum(t, err)?);
                nulls.push(false);
            }
            None => {
                datums.push(0);
                nulls.push(true);
            }
        }
    }
    let mut a = SiftTestPgArgs {
        p0: datums.as_mut_ptr().cast(),
        p1: nulls.as_mut_ptr().cast(),
        n0: datums.len() as i32,
        n1: TEXTOID as i32,
        ..Default::default()
    };
    pg_op(7, &mut a, err)?;
    Ok(a.u0)
}

pub(crate) fn make_i64_array(vals: &[u64], err: *mut SiftErrBuf) -> TestResult<u64> {
    let mut a = SiftTestPgArgs {
        p0: vals.as_ptr().cast_mut().cast(),
        n0: vals.len() as i32,
        n1: INT8OID as i32,
        ..Default::default()
    };
    pg_op(7, &mut a, err)?;
    Ok(a.u0)
}

pub(crate) fn pg_raise(errcode: i32, msg: &str, err: *mut SiftErrBuf) -> SiftStatus {
    let cs = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap_or_default());
    let mut a = SiftTestPgArgs {
        p0: cs.as_ptr().cast_mut().cast(),
        n0: 1,
        n1: errcode,
        ..Default::default()
    };
    // SAFETY: `sift_test_pg_op(9)` catches PG `ereport(ERROR)` in `SIFT_HOST_TRY`.
    unsafe { sift_test_pg_op(9, &mut a, err) }
}

pub(crate) fn pg_check_interrupts(err: *mut SiftErrBuf) -> TestResult<()> {
    let mut a = SiftTestPgArgs {
        n0: 0,
        ..Default::default()
    };
    pg_op(9, &mut a, err)
}

pub(crate) fn pg_palloc_aligned(
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> TestResult<*mut c_void> {
    let mut a = SiftTestPgArgs {
        n0: 2,
        u0: bytes as u64,
        u1: align as u64,
        b0: zero,
        ..Default::default()
    };
    pg_op(9, &mut a, err)?;
    Ok(a.p0)
}

pub(crate) fn pg_work_mem_kb(err: *mut SiftErrBuf) -> TestResult<i64> {
    let mut a = SiftTestPgArgs {
        n0: 6,
        ..Default::default()
    };
    pg_op(9, &mut a, err)?;
    Ok(a.i0)
}

pub(crate) fn pg_cur_mcxt(err: *mut SiftErrBuf) -> TestResult<*mut c_void> {
    let mut a = SiftTestPgArgs {
        n0: 8,
        ..Default::default()
    };
    pg_op(9, &mut a, err)?;
    Ok(a.p0)
}

pub(crate) fn pg_datum_fmt(
    sub: i32,
    datum: u64,
    f0: f64,
    n1: i32,
    err: *mut SiftErrBuf,
) -> TestResult<String> {
    let mut a = SiftTestPgArgs {
        n0: sub,
        n1,
        u0: datum,
        f0,
        ..Default::default()
    };
    pg_op(8, &mut a, err)?;
    if a.p0.is_null() {
        return Ok(String::new());
    }
    // SAFETY: `p0` is a NUL-terminated C string returned by PG output function.
    Ok(unsafe { CStr::from_ptr(a.p0.cast::<c_char>()) }
        .to_string_lossy()
        .into_owned())
}

pub(crate) fn pg_jsonb_exists(datum: u64, key: &str, err: *mut SiftErrBuf) -> TestResult<bool> {
    let cs = CString::new(key).unwrap_or_else(|_| CString::new("").unwrap_or_default());
    let mut a = SiftTestPgArgs {
        n0: 5,
        u0: datum,
        p1: cs.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    pg_op(8, &mut a, err)?;
    Ok(a.b0)
}

pub(crate) fn pg_numeric_is_nan(datum: u64, err: *mut SiftErrBuf) -> TestResult<bool> {
    let mut a = SiftTestPgArgs {
        n0: 6,
        u0: datum,
        ..Default::default()
    };
    pg_op(8, &mut a, err)?;
    Ok(a.b0)
}

pub(crate) fn pg_read_jsonb_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    read_raw_arr(fcinfo, idx, JSONBOID, err)
}

pub(crate) fn pg_read_numeric_arr(
    fcinfo: *mut c_void,
    idx: i32,
    err: *mut SiftErrBuf,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    read_raw_arr(fcinfo, idx, NUMERICOID, err)
}

/// Unified Rust dispatcher for all 35 `sift._test_*` SQL functions.
///
/// # Safety
/// `fcinfo`, `res_out`, `is_null_out`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_sql_dispatch(
    id: u32,
    fcinfo: *mut c_void,
    res_out: *mut u64,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: TestResult<(u64, bool)> = match id {
        1 => run_ht_grow(),
        2 => run_ht_ext(fcinfo, err),
        3 => run_dist_set(fcinfo, err),
        4 => run_ht_text_groups(fcinfo, err),
        5 => run_salted_ht(fcinfo, err),
        6 => run_agg_cost(fcinfo, err),
        7 => run_stream_exec(fcinfo, err),
        8 => run_apipe(fcinfo, err),
        9 => run_apipe_filter(fcinfo, err),
        10 => run_sip_adapt(fcinfo, err),
        11 => run_sip(fcinfo, err),
        12 => run_sip_filter(fcinfo, err),
        13 => run_du_stats(fcinfo, err),
        14 => run_du_bucket(fcinfo, err),
        15 => run_sorts(fcinfo, err),
        16 => run_dist_cells(fcinfo, err),
        17 => run_aggkern_equiv(fcinfo, err),
        18 => run_aggkern_level(fcinfo, err),
        19 => run_agg_explain(fcinfo, err),
        20 => run_window(fcinfo, err),
        21 => run_window_stats(fcinfo, err),
        22 => run_window_tail_tie(fcinfo, err),
        23 => run_vexpr(fcinfo, err),
        24 => run_vexpr_compiles(fcinfo, err),
        25 => run_radix_par(fcinfo, err),
        26 => run_store_rows(fcinfo, err),
        27 => run_store_ops(fcinfo, err),
        28 => run_topn(fcinfo, err),
        29 => run_topn_stats(fcinfo, err),
        30 => run_f64_order(fcinfo, err),
        31 => run_agg_guards(fcinfo, err),
        32 => run_agg_query_rls(fcinfo, err),
        33 => run_agg_filter(fcinfo, err),
        34 => run_agg_check(fcinfo, err),
        35 => run_agg_card(fcinfo, err),
        _ => Ok((0, true)),
    };
    match res {
        Ok((v, is_null)) => {
            // SAFETY: caller provides writable `res_out` and `is_null_out`.
            unsafe {
                *res_out = v;
                *is_null_out = is_null;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
