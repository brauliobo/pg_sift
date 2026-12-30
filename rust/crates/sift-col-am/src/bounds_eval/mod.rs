//! Safe Rust integer, date, timestamp, and interval static range-bounds inference
//! (`src/agg/inset/bounds_host.c`).

use sift_host::SiftError;

mod date;
mod int;
mod op_safe;

use crate::pg::{
    BT_EQ, BT_GE, BT_GT, BT_LE, BT_LT, DATEOID, END_TIMESTAMP, F_DATE_TIMESTAMP,
    F_DATE_TIMESTAMPTZ, F_INT4_INT2, FIRST_NORMAL_OID, INT2OID, INT4OID, INT8OID, INTERVALOID,
    MIN_TIMESTAMP, OR_EXPR, TAG_BOOLEXPR, TAG_CASEEXPR, TAG_CONST, TAG_FUNCEXPR, TAG_OPEXPR,
    TAG_SAOP, TAG_VAR, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
pub(crate) use date::run_date_arg_bounds;
pub use date::{
    date_in_range_depth, run_interval_day_bounds, run_iso_date_cast_bounds, run_time_in_range,
};
pub(crate) use int::run_int_expr_in;
pub use int::{run_extract_date_range, run_int_const_in, run_int_op_overflows};
pub use op_safe::{run_date_op_safe, ts_safe_depth};

const MAX_ALLOC_SIZE: i64 = 0x3fff_ffff;
use sift_abi::pg::USECS_PER_DAY;

const F_INT8_INT4: u32 = 481;
const F_INT8_INT2: u32 = 754;
const F_INT4_NUMERIC: u32 = 1744;
const F_LENGTH_TEXT: u32 = 1317;
const F_CHAR_LENGTH_TEXT: u32 = 1381;
const F_CHARACTER_LENGTH_TEXT: u32 = 1369;
const F_OCTET_LENGTH_TEXT: u32 = 1374;
const F_LENGTH_BPCHAR: u32 = 1318;
const F_GEN_SERIES_I4_2: u32 = 1067;
const F_GEN_SERIES_I4_3: u32 = 1068;
const F_GEN_SERIES_I8_2: u32 = 1069;
const F_GEN_SERIES_I8_3: u32 = 1070;
const F_TIMESTAMP_DATE: u32 = 2024;
const F_TIMESTAMPTZ_DATE: u32 = 1174;
const F_DATE_TRUNC_TS: u32 = 2020;
const F_DATE_TRUNC_TSTZ: u32 = 1217;
const F_DATE_TRUNC_TSTZ_TZ: u32 = 1284;
const F_EXTRACT_TEXT_DATE: u32 = 6199;
const F_ELEM_CONTAINED_BY_RANGE: u32 = 3860;

#[derive(Copy, Clone, Debug)]
pub struct IRange {
    pub lo: i64,
    pub hi: i64,
}

/// Abstract host over PG AST + existing `sift_rs_*` bounds math primitives.
pub trait BoundsHost {
    fn date_limits(&self) -> (i32, i32, i32); // (min_d, max_date_d, max_ts_d)
    fn node_tag(&self, n: u64) -> Result<u64, SiftError>;
    fn peel(&self, n: u64) -> Result<u64, SiftError>;
    fn list_len(&self, l: u64) -> Result<usize, SiftError>;
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError>;

    #[inline]
    fn list_items(&self, l: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        let n = self.list_len(l)?;
        let mut out = sift_host::StackVec::with_capacity(n);
        for item in self.list_items(l)? {
            out.push(item);
        }
        Ok(out)
    }

    #[inline]
    fn list_pair(&self, l: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if self.list_len(l)? != 2 {
            return Ok(None);
        }
        Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, SiftError>;
    fn expr_type(&self, e: u64) -> Result<u32, SiftError>;
    fn contain_volatile(&self, n: u64) -> Result<bool, SiftError>;
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError>; // (opno, args, opcode)
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError>;
    fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError>;
    fn var_info(&self, v: u64) -> Result<(u16, i16, u16, u32), SiftError>;
    fn case_info(&self, ce: u64) -> Result<(u64, u64), SiftError>; // (args, defresult)
    fn casewhen_result(&self, cw: u64) -> Result<u64, SiftError>;
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError>;
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64), SiftError>;
    // Pure math / existing Rust bounds functions:
    fn int_op_parse_fid(&self, fid: u32) -> Result<(i64, i32), SiftError>;
    fn int_op_parse_name(&self, name: &str) -> (i64, i32);
    fn int_op_range(&self, op: i32, a: IRange, b: IRange, same_nv: bool) -> Option<IRange>;
    fn int_type_range(&self, oid: u32) -> Option<IRange>;
    fn int_narrow_by(&self, op: i32, right: bool, b: IRange, r: &mut IRange);
    fn date_apply_strat(
        &self,
        strat: i32,
        blo: i32,
        bhi: i32,
        nb: bool,
        ne: bool,
        no_lo_inf: &mut bool,
        no_hi_inf: &mut bool,
        dlo: &mut i32,
        dhi: &mut i32,
    );
    fn ts_apply_strat(
        &self,
        strat: i32,
        ts: i64,
        no_lo_inf: &mut bool,
        no_hi_inf: &mut bool,
        vlo: &mut i64,
        vhi: &mut i64,
    );
    fn date_or_ts_safe(&self, typid: u32, val: i64, check_hi: bool) -> bool;
    fn date_pli_window(&self, is_mii: bool, delta: i32) -> Option<(i32, i32)>;
    // Domain-specific PG helpers:
    fn flatten_and_quals(&self, quals: u64) -> Result<Vec<u64>, SiftError>;
    fn rte_values_int_range(&self, v: u64, rtable: u64) -> Result<Option<IRange>, SiftError>;
    fn rte_func_call(&self, v: u64, rtable: u64) -> Result<Option<(u32, u64)>, SiftError>;
    fn const_int_array_bounds(&self, c: u64) -> Result<Option<IRange>, SiftError>;
    fn const_iso_date(&self, n: u64) -> Result<Option<(bool, i32)>, SiftError>;
    fn is_coerce_via_io_date(&self, n: u64) -> Result<Option<u64>, SiftError>;
    fn const_date_info(&self, c: u64) -> Result<Option<(bool, bool, bool, i32)>, SiftError>; // (isnull, is_nb, is_ne, d)
    fn const_ts_info(&self, c: u64) -> Result<Option<(bool, bool, i64)>, SiftError>; // (isnull, not_finite, ts)
    fn const_interval_days(&self, c: u64) -> Result<Option<(i64, i64)>, SiftError>;
    fn trunc_unit_back_days(&self, c: u64) -> Result<i32, SiftError>;
    fn extract_date_field(&self, c: u64) -> Result<Option<(i64, i64, bool)>, SiftError>;
    fn current_date_if_svf(&self, n: u64) -> Result<Option<i32>, SiftError>;
    fn same_date_var(&self, a: u64, v: u64) -> Result<bool, SiftError>;
    fn cmp_bound_other(&self, c: u64, v: u64, typid: u32) -> Result<Option<(i32, u64)>, SiftError>;
    fn date_operand_bounds(
        &self,
        other: u64,
        rtable: u64,
    ) -> Result<Option<(i32, i32, bool, bool)>, SiftError>;
    fn cte_values_rows(
        &self,
        v: u64,
        rtable: u64,
        queries: u64,
    ) -> Result<Option<(u64, i32)>, SiftError>; // (values_lists, att)
    fn range_date_bounds(&self, e: u64) -> Result<Option<(i32, i32, bool)>, SiftError>;
    fn range_expr_safe(&self, e: u64, et: u32, check_hi: bool) -> Result<bool, SiftError>;
}

/// `None` unless `c` is an `OR` below the recursion cap, else whether it has arms and every one holds.
fn or_arms_all(
    host: &impl BoundsHost,
    c: u64,
    depth: i32,
    mut arm: impl FnMut(u64) -> Result<bool, SiftError>,
) -> Result<Option<bool>, SiftError> {
    if depth >= 4 || host.node_tag(c)? != TAG_BOOLEXPR {
        return Ok(None);
    }
    let (bop, arms) = host.bool_info(c)?;
    if bop != OR_EXPR {
        return Ok(None);
    }
    let na = host.list_len(arms)?;
    for item in host.list_items(arms)? {
        if !arm(item)? {
            return Ok(Some(false));
        }
    }
    Ok(Some(na > 0))
}

/// Cell `att` (1-based) of `VALUES` row `i`, `None` when the row is too short.
fn values_cell(
    host: &impl BoundsHost,
    vlists: u64,
    i: usize,
    att: i32,
) -> Result<Option<u64>, SiftError> {
    let row = host.list_nth(vlists, i)?;
    if (att as usize) > host.list_len(row)? {
        return Ok(None);
    }
    host.list_nth(row, (att - 1) as usize).map(Some)
}
