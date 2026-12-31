use super::bounds::IleBoundsHost;
use crate::ile::pg::{expr_type, list_first, list_len, list_nth};
use crate::ile_pg_entry;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use sift_abi::PgList;
use sift_abi::pg::{INT4OID, INT8OID};
use sift_col_am::bounds_eval::{
    date_in_range_depth, run_date_op_safe, run_extract_date_range, run_int_const_in, run_int_op_overflows,
    run_interval_day_bounds, run_iso_date_cast_bounds, run_time_in_range, ts_safe_depth,
};
use sift_host::SiftError;
pub fn int_op_overflows_impl(
    name: &str,
    args: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_int_op_overflows(&h, name, u64_p(args), u64_p(quals), u64_p(rtable))
}
pub fn int_const_in_impl(n: *mut sift_abi::PgNode, lo: i64, hi: i64, null_ok: bool) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_int_const_in(&h, u64_p(n), lo, hi, null_ok)
}
pub unsafe extern "C" fn agg_int_const_in(n: *mut c_void, lo: i64, hi: i64, null_ok: bool) -> bool {
    ile_pg_entry!(false, { int_const_in_impl(n.cast(), lo, hi, null_ok) })
}
pub fn series_raises_impl(args: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let t = expr_type(list_first(args))?;
    if t != INT4OID && t != INT8OID {
        return Ok(true);
    }
    if list_len(args) != 3 {
        return Ok(false);
    }
    let step = list_nth(args, 2);
    Ok(!int_const_in_impl(step, 1, i64::MAX, false)? && !int_const_in_impl(step, i64::MIN, -1, false)?)
}
pub fn iso_date_cast_bounds_impl(c: *const sift_abi::PgNode) -> Result<Option<(i32, i32, bool)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_iso_date_cast_bounds(&h, u64_p(c))
}
pub fn interval_day_bounds_impl(
    n: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_interval_day_bounds(&h, u64_p(n), u64_p(rtable), u64_p(queries))
}
pub unsafe extern "C" fn agg_interval_day_bounds(
    n: *mut c_void,
    rtable: *mut PgList,
    queries: *mut PgList,
    min_days: *mut i64,
    max_days: *mut i64,
) -> bool {
    ile_pg_entry!(false, {
        Ok(unsafe {
            crate::ile::pg::write_opt_pair(interval_day_bounds_impl(n.cast(), rtable, queries)?, min_days, max_days)
        })
    })
}
pub unsafe extern "C" fn agg_date_in_range(
    n: *mut c_void,
    lo: i32,
    hi: i32,
    allow_inf: bool,
    quals: *mut c_void,
    rtable: *mut PgList,
) -> bool {
    ile_pg_entry!(false, {
        let h = IleBoundsHost::new()?;
        date_in_range_depth(&h, u64_p(n), lo, hi, allow_inf, u64_p(quals), u64_p(rtable), 0)
    })
}
pub fn time_in_range_impl(
    n: *mut sift_abi::PgNode,
    lo_us: i64,
    hi_us: i64,
    allow_inf: bool,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_time_in_range(&h, u64_p(n), lo_us, hi_us, allow_inf, u64_p(quals), u64_p(rtable))
}
pub fn ts_arg_safe_in_quals_impl(
    ts_arg: *const sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
    check_hi: bool,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    ts_safe_depth(&h, u64_p(ts_arg), u64_p(quals), u64_p(rtable), u64_p(queries), check_hi, 0)
}
pub fn extract_date_range_impl(
    args: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
) -> Result<Option<(i64, i64)>, SiftError> {
    let h = IleBoundsHost::new()?;
    run_extract_date_range(&h, u64_p(args), u64_p(quals), u64_p(rtable))
}
pub fn date_op_safe_impl(
    name: &str,
    args: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    rtable: *mut PgList,
    queries: *mut PgList,
    ignore_bc_trunc: bool,
) -> Result<bool, SiftError> {
    let h = IleBoundsHost::new()?;
    run_date_op_safe(&h, name, u64_p(args), u64_p(quals), u64_p(rtable), u64_p(queries), ignore_bc_trunc)
}
