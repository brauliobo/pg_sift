use crate::guard::call_host;
use crate::test::leaves::{
    sift_check_arg, sift_check_array, sift_check_cstring, sift_check_error, sift_check_exists,
    sift_check_float, sift_check_interrupt, sift_check_numeric, sift_check_output, sift_check_put,
    sift_check_record, sift_check_srf, sift_check_timestamp, sift_check_timestamptz,
    sift_check_unpack,
};
use crate::test::radix::run_radix_par;
use crate::test::store::{
    run_agg_card, run_agg_check, run_agg_filter, run_agg_guards, run_agg_query_rls, run_store_ops,
    run_store_rows,
};
use crate::test::suites::{
    run_agg_cost, run_aggkern_equiv, run_aggkern_level, run_apipe, run_apipe_filter,
    run_dist_cells, run_dist_set, run_du_bucket, run_du_stats, run_ht_ext, run_ht_grow,
    run_ht_text_groups, run_salted_ht, run_sip, run_sip_adapt, run_sip_filter, run_sorts,
    run_stream_exec,
};
use crate::test::suites_topn::{
    run_agg_explain, run_f64_order, run_topn, run_topn_stats, run_window_tail_tie,
};
use crate::test::vexpr::{run_vexpr, run_vexpr_compiles};
use crate::test::win::{run_window, run_window_stats};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::ReturnSetInfo;
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::pg_try_call;
use std::ffi::CString;

pub type TestResult<T> = Result<T, sift_host::SiftError>;

pub fn fc_arg(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<(u64, bool, i32)> {
    let (mut val, mut isnull, mut count) = (0u64, false, 0i32);
    call_host(|_| unsafe { sift_check_arg(fcinfo, idx, &mut count, &mut isnull, &mut val) })?;
    Ok((val, isnull, count))
}
pub fn fc_i64(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<i64> {
    Ok(fc_arg(fcinfo, idx)?.0 as i64)
}
pub fn fc_i32(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<i32> {
    Ok(fc_arg(fcinfo, idx)?.0 as i32)
}
pub fn fc_oid(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<u32> {
    Ok(fc_arg(fcinfo, idx)?.0 as u32)
}
pub fn fc_bool(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<bool> {
    Ok(fc_arg(fcinfo, idx)?.0 != 0)
}
pub fn fc_f64(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<f64> {
    Ok(f64::from_bits(fc_arg(fcinfo, idx)?.0))
}
pub fn datum_to_string(datum: u64) -> TestResult<String> {
    let mut p = ptr::null_mut();
    call_host(|err| unsafe { sift_check_cstring(datum, &mut p, err) })?;
    Ok(unsafe { sift_pg_base::cstr::cstr_lossy(p).into_owned() })
}
pub fn fc_string(fcinfo: *mut sift_abi::HostCallInfo, idx: i32) -> TestResult<String> {
    let (d, isnull, _) = fc_arg(fcinfo, idx)?;
    if isnull {
        return Ok(String::new());
    }
    datum_to_string(d)
}
pub fn str_to_text_datum(s: &str) -> TestResult<u64> {
    let bytes = if s.contains('\0') { b"" } else { s.as_bytes() };
    unsafe {
        pg_try_call(|| {
            crate::abi::pg_leaves::p_u64(sift_pg_base::pg::server::cstring_to_text_with_len(
                bytes.as_ptr().cast::<c_char>(),
                bytes.len() as c_int,
            ))
        })
    }
}
pub fn deconstruct_arr(arr_datum: u64, oid: u32) -> TestResult<(*const u64, *const bool, usize)> {
    let (mut vals, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0i32);
    call_host(|err| unsafe {
        sift_check_unpack(
            arr_datum, oid as i32, &mut vals, &mut nulls, &mut count, err,
        )
    })?;
    Ok((vals.cast_const(), nulls.cast_const(), count.max(0) as usize))
}
fn read_arr<T: Default>(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
    oid: u32,
    conv: impl Fn(u64) -> TestResult<T>,
) -> TestResult<(Vec<T>, Vec<bool>)> {
    unsafe {
        let (d, isnull, _) = fc_arg(fcinfo, idx)?;
        if isnull {
            return Ok((Vec::new(), Vec::new()));
        }
        let (dp, np, n) = deconstruct_arr(d, oid)?;
        let datums = sift_pg_base::guard::opt_slice(dp, n);
        let nulls = sift_pg_base::guard::opt_slice(np, n);
        let mut vals = Vec::with_capacity(n);
        for (&datum, &null) in datums.iter().zip(nulls) {
            vals.push(if null { T::default() } else { conv(datum)? });
        }
        Ok((vals, nulls.to_vec()))
    }
}
pub fn read_i64_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<i64>, Vec<bool>)> {
    read_arr(fcinfo, idx, INT8OID, |v| Ok(v as i64))
}
pub fn read_i32_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<i32>, Vec<bool>)> {
    read_arr(fcinfo, idx, INT4OID, |v| Ok(v as i32))
}
pub fn read_f64_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<f64>, Vec<bool>)> {
    read_arr(fcinfo, idx, FLOAT8OID, |v| Ok(f64::from_bits(v)))
}
pub fn read_bool_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<bool>, Vec<bool>)> {
    read_arr(fcinfo, idx, BOOLOID, |v| Ok(v != 0))
}
pub fn read_text_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<String>, Vec<bool>)> {
    read_arr(fcinfo, idx, TEXTOID, datum_to_string)
}
pub fn read_raw_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
    oid: u32,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    let (dp, np, n) = deconstruct_arr(d, oid)?;
    unsafe {
        Ok((
            sift_pg_base::guard::opt_slice(dp, n).to_vec(),
            sift_pg_base::guard::opt_slice(np, n).to_vec(),
        ))
    }
}
pub fn init_srf(fcinfo: *mut sift_abi::HostCallInfo) -> TestResult<*mut ReturnSetInfo> {
    let mut rsi = ptr::null_mut();
    call_host(|err| unsafe { sift_check_srf(fcinfo, &mut rsi, err) })?;
    Ok(rsi)
}
pub fn srf_put(rsi: *mut ReturnSetInfo, vals: &[u64], nulls: &[bool]) -> TestResult<()> {
    call_host(|err| unsafe {
        sift_check_put(
            rsi,
            vals.as_ptr().cast_mut(),
            nulls.as_ptr().cast_mut(),
            err,
        )
    })
}
pub fn form_tuple(
    fcinfo: *mut sift_abi::HostCallInfo,
    vals: &[u64],
    nulls: &[bool],
) -> TestResult<u64> {
    let mut out = 0u64;
    call_host(|err| unsafe {
        sift_check_record(
            fcinfo,
            vals.as_ptr().cast_mut(),
            nulls.as_ptr().cast_mut(),
            &mut out,
            err,
        )
    })?;
    Ok(out)
}
pub fn make_text_array(strs: &[Option<String>]) -> TestResult<u64> {
    let mut datums = Vec::with_capacity(strs.len());
    let mut nulls = Vec::with_capacity(strs.len());
    for s in strs {
        match s {
            Some(t) => {
                datums.push(str_to_text_datum(t)?);
                nulls.push(false);
            }
            None => {
                datums.push(0);
                nulls.push(true);
            }
        }
    }
    let mut out = 0u64;
    call_host(|err| unsafe {
        sift_check_array(
            datums.as_mut_ptr(),
            nulls.as_mut_ptr(),
            datums.len() as i32,
            TEXTOID as i32,
            &mut out,
            err,
        )
    })?;
    Ok(out)
}
pub fn make_i64_array(vals: &[u64]) -> TestResult<u64> {
    let mut out = 0u64;
    call_host(|err| unsafe {
        sift_check_array(
            vals.as_ptr().cast_mut(),
            ptr::null_mut(),
            vals.len() as i32,
            INT8OID as i32,
            &mut out,
            err,
        )
    })?;
    Ok(out)
}
pub fn pg_raise(errcode: i32, msg: &str) -> sift_host::SiftError {
    let cs = CString::new(msg).unwrap_or_else(|_| CString::new("error").unwrap_or_default());
    match call_host(|err| unsafe { sift_check_error(errcode, cs.as_ptr().cast_mut(), err) }) {
        Err(e) => e,
        Ok(()) => sift_host::SiftError::invariant(msg.to_owned()),
    }
}
pub fn pg_check_interrupts() -> TestResult<()> {
    call_host(|err| unsafe { sift_check_interrupt(err) })
}
pub fn pg_palloc_aligned(bytes: usize, align: usize, zero: bool) -> TestResult<*mut c_void> {
    unsafe {
        pg_try_call(|| {
            sift_pg_base::pg::server::MemoryContextAllocAligned(
                sift_pg_base::pg::mcxt_current(),
                bytes,
                if align != 0 { align } else { 8 },
                if zero { 4 } else { 0 },
            )
            .cast()
        })
    }
}
pub fn pg_work_mem_kb() -> TestResult<i64> {
    Ok(i64::from(unsafe { sift_pg_base::pg::externs::work_mem }))
}
pub fn pg_cur_mcxt() -> TestResult<*mut sift_abi::HostMemCtx> {
    Ok(unsafe { sift_pg_base::pg::mcxt_current() }.cast())
}
pub fn pg_datum_fmt(sub: i32, datum: u64, f0: f64, n1: i32) -> TestResult<String> {
    let mut p = ptr::null_mut();
    call_host(|err| unsafe {
        match sub {
            0 => sift_check_numeric(datum, &mut p, err),
            1 => sift_check_timestamp(datum, &mut p, err),
            2 => sift_check_timestamptz(datum, &mut p, err),
            3 => sift_check_float(f0, &mut p, err),
            _ => sift_check_output(n1, datum, &mut p, err),
        }
    })?;
    Ok(unsafe { sift_pg_base::cstr::cstr_lossy(p).into_owned() })
}
pub fn pg_jsonb_exists(datum: u64, key: &str) -> TestResult<bool> {
    let cs = CString::new(key).unwrap_or_else(|_| CString::new("").unwrap_or_default());
    let mut exists = false;
    call_host(|err| unsafe { sift_check_exists(datum, cs.as_ptr().cast_mut(), &mut exists, err) })?;
    Ok(exists)
}
pub fn pg_numeric_is_nan(datum: u64) -> TestResult<bool> {
    unsafe {
        pg_try_call(|| crate::abi::pg_sys::numeric_is_nan(crate::abi::pg_leaves::u64_p(datum)))
    }
}
pub fn pg_read_jsonb_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    read_raw_arr(fcinfo, idx, JSONBOID)
}
pub fn pg_read_numeric_arr(
    fcinfo: *mut sift_abi::HostCallInfo,
    idx: i32,
) -> TestResult<(Vec<u64>, Vec<bool>)> {
    read_raw_arr(fcinfo, idx, NUMERICOID)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_test_sql_dispatch(
    id: u32,
    fcinfo: *mut sift_abi::HostCallInfo,
    res_out: *mut u64,
    is_null_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: TestResult<(u64, bool)> = match id {
        1 => run_ht_grow(),
        2 => run_ht_ext(fcinfo),
        3 => run_dist_set(fcinfo),
        4 => run_ht_text_groups(fcinfo),
        5 => run_salted_ht(fcinfo),
        6 => run_agg_cost(fcinfo),
        7 => run_stream_exec(fcinfo),
        8 => run_apipe(fcinfo),
        9 => run_apipe_filter(fcinfo),
        10 => run_sip_adapt(fcinfo),
        11 => run_sip(fcinfo),
        12 => run_sip_filter(fcinfo),
        13 => run_du_stats(fcinfo),
        14 => run_du_bucket(fcinfo),
        15 => run_sorts(fcinfo),
        16 => run_dist_cells(fcinfo),
        17 => run_aggkern_equiv(fcinfo),
        18 => run_aggkern_level(fcinfo),
        19 => run_agg_explain(fcinfo),
        20 => run_window(fcinfo),
        21 => run_window_stats(fcinfo),
        22 => run_window_tail_tie(fcinfo),
        23 => run_vexpr(fcinfo),
        24 => run_vexpr_compiles(fcinfo),
        25 => run_radix_par(fcinfo),
        26 => run_store_rows(fcinfo),
        27 => run_store_ops(fcinfo),
        28 => run_topn(fcinfo),
        29 => run_topn_stats(fcinfo),
        30 => run_f64_order(fcinfo),
        31 => run_agg_guards(fcinfo),
        32 => run_agg_query_rls(fcinfo),
        33 => run_agg_filter(fcinfo),
        34 => run_agg_check(fcinfo),
        35 => run_agg_card(fcinfo),
        _ => Ok((0, true)),
    };
    match res {
        Ok((v, is_null)) => {
            unsafe {
                *res_out = v;
                *is_null_out = is_null;
            }
            SiftStatus::Ok
        }
        Err(e) => unsafe { crate::guard::write_error(err, &e) },
    }
}
