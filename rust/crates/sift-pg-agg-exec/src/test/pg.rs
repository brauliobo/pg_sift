use crate::guard::call_host;
use crate::test::leaves::{
    check_arg, check_array, check_cstring, check_datum_fmt, check_error, check_exists, check_put, check_record,
    check_srf, check_unpack, sift_check_interrupt,
};
use crate::test::radix::run_radix_par;
use crate::test::store::{
    run_agg_card, run_agg_check, run_agg_filter, run_agg_guards, run_agg_query_rls, run_store_ops, run_store_rows,
};
use crate::test::suites::{
    run_agg_cost, run_apipe, run_apipe_filter, run_dist_cells, run_dist_set, run_du_bucket, run_du_stats, run_ht_ext,
    run_ht_grow, run_ht_text_groups, run_salted_ht, run_sip, run_sip_adapt, run_sip_filter, run_sorts, run_stream_exec,
};
use crate::test::suites_topn::{run_agg_explain, run_f64_order, run_topn, run_topn_stats, run_window_tail_tie};
use crate::test::vexpr::{run_gpu_kernel, run_vexpr, run_vexpr_compiles};
use crate::test::win::{run_window, run_window_stats};
use core::ffi::{c_char, c_int, c_void};
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::pg_try_call;
use sift_pg_base::sys::pg::ReturnSetInfo;
use std::ffi::CString;

pub type TestResult<T> = Result<T, sift_host::SiftError>;

/// Handle to the PostgreSQL `ReturnSetInfo` initialized for a test SRF call.
#[derive(Copy, Clone, Debug)]
pub struct SrfOut(core::ptr::NonNull<ReturnSetInfo>);

pub fn fc_arg(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(u64, bool, i32)> {
    Ok(check_arg(fcinfo, idx))
}
pub fn fc_i64(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<i64> {
    Ok(fc_arg(fcinfo, idx)?.0 as i64)
}
pub fn fc_i32(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<i32> {
    Ok(fc_arg(fcinfo, idx)?.0 as i32)
}
pub fn fc_oid(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<u32> {
    Ok(fc_arg(fcinfo, idx)?.0 as u32)
}
pub fn fc_bool(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<bool> {
    Ok(fc_arg(fcinfo, idx)?.0 != 0)
}
pub fn fc_f64(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<f64> {
    Ok(f64::from_bits(fc_arg(fcinfo, idx)?.0))
}
pub fn datum_to_string(datum: u64) -> TestResult<String> {
    check_cstring(datum)
}
pub fn fc_string(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<String> {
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
pub fn deconstruct_arr(arr_datum: u64, oid: u32) -> TestResult<(Vec<u64>, Vec<bool>)> {
    check_unpack(arr_datum, oid)
}
fn read_arr<T: Default>(
    fcinfo: &sift_abi::HostCallInfo,
    idx: i32,
    oid: u32,
    conv: impl Fn(u64) -> TestResult<T>,
) -> TestResult<(Vec<T>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    let (datums, nulls) = deconstruct_arr(d, oid)?;
    let mut vals = Vec::with_capacity(datums.len());
    for (&datum, &null) in datums.iter().zip(&nulls) {
        vals.push(if null { T::default() } else { conv(datum)? });
    }
    Ok((vals, nulls))
}
pub fn read_i64_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<i64>, Vec<bool>)> {
    read_arr(fcinfo, idx, INT8OID, |v| Ok(v as i64))
}
pub fn read_i32_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<i32>, Vec<bool>)> {
    read_arr(fcinfo, idx, INT4OID, |v| Ok(v as i32))
}
pub fn read_f64_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<f64>, Vec<bool>)> {
    read_arr(fcinfo, idx, FLOAT8OID, |v| Ok(f64::from_bits(v)))
}
pub fn read_bool_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<bool>, Vec<bool>)> {
    read_arr(fcinfo, idx, BOOLOID, |v| Ok(v != 0))
}
pub fn read_text_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<String>, Vec<bool>)> {
    read_arr(fcinfo, idx, TEXTOID, datum_to_string)
}
pub fn read_raw_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32, oid: u32) -> TestResult<(Vec<u64>, Vec<bool>)> {
    let (d, isnull, _) = fc_arg(fcinfo, idx)?;
    if isnull {
        return Ok((Vec::new(), Vec::new()));
    }
    deconstruct_arr(d, oid)
}
pub fn init_srf(fcinfo: &sift_abi::HostCallInfo) -> TestResult<SrfOut> {
    check_srf(fcinfo)?
        .map(SrfOut)
        .ok_or_else(|| sift_host::SiftError::invariant("sift_check_srf returned null ReturnSetInfo"))
}
pub fn srf_put(rsi: SrfOut, vals: &[u64], nulls: &[bool]) -> TestResult<()> {
    // SAFETY: `rsi` was initialized by `init_srf` and lives for this SQL call.
    check_put(unsafe { &mut *rsi.0.as_ptr() }, vals, nulls)
}
pub fn form_tuple(fcinfo: &sift_abi::HostCallInfo, vals: &[u64], nulls: &[bool]) -> TestResult<u64> {
    check_record(fcinfo, vals, nulls)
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
    check_array(&datums, Some(&nulls), TEXTOID)
}
pub fn make_i64_array(vals: &[u64]) -> TestResult<u64> {
    check_array(vals, None, INT8OID)
}
pub fn pg_raise(errcode: i32, msg: &str) -> sift_host::SiftError {
    check_error(errcode, msg)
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
    check_datum_fmt(sub, datum, f0, n1)
}
pub fn pg_jsonb_exists(datum: u64, key: &str) -> TestResult<bool> {
    let cs = CString::new(key).unwrap_or_else(|_| CString::new("").unwrap_or_default());
    check_exists(datum, &cs)
}
pub fn pg_numeric_is_nan(datum: u64) -> TestResult<bool> {
    unsafe { pg_try_call(|| crate::abi::pg_sys::numeric_is_nan(crate::abi::pg_leaves::u64_p(datum))) }
}
pub fn pg_read_jsonb_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<u64>, Vec<bool>)> {
    read_raw_arr(fcinfo, idx, JSONBOID)
}
pub fn pg_read_numeric_arr(fcinfo: &sift_abi::HostCallInfo, idx: i32) -> TestResult<(Vec<u64>, Vec<bool>)> {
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
    // SAFETY: PostgreSQL passes a valid `FunctionCallInfo` for the duration of this SQL call.
    let fcinfo = unsafe { &*fcinfo };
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
        36 => run_gpu_kernel(fcinfo),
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
