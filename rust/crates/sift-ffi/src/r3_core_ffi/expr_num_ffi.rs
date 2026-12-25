//! Rust numeric-expression & Aggref rewrite driver for `src/agg/expr/num.h`,
//! backed by `#![forbid(unsafe_code)]` `sift_col_am::expr_num`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int};

use sift_col_am::expr_num::{
    ExprNumHost, NumFactor, match_vn_derive, run_bind_agg, run_case_mut_aggref, run_filter_to_case,
    run_null_mut_aggref,
};
use sift_host::SiftError;

use super::host_cb::{pg_bool, pg_i64, pg_op, pg_slice};
use sift_abi::pg::{BOOLOID, INT8OID, NUMERICOID};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::r3_apv_ffi::expr_num::sift_rs_vn_parse_scaled;
use crate::r3_apv_ffi::s1_host::{
    pg_list_op, pg_make_i64_const, pg_make_node, pg_make_null_const, pg_make_op,
    pg_make_zero_const, s1_ast_q,
};

const F_COUNT_STAR: u64 = 2803;
const F_COUNT_ANY: u64 = 2147;
const IS_NOT_TRUE: u64 = 1;

const SIFT_VN_MAX_FACTORS: usize = 3;

struct CNumHost {
    rs: u64,
    cols: RefCell<Vec<CSiftAggCol>>,
}

impl CNumHost {
    fn new(rs: u64) -> Self {
        Self {
            rs,
            cols: RefCell::new(Vec::with_capacity(SIFT_VN_MAX_FACTORS)),
        }
    }

    fn count_star_of(a: u64) -> Result<u64, SiftError> {
        // bit0=aggstar(1), bit2=clear args/argtypes, bit6=INT8OID aggtype/transtype
        pg_make_node(8, [a, F_COUNT_STAR, 0, 0, 0, 0], 1 | 4 | 64)
    }

    fn filtered_of(a: u64, cond: u64, val: u64, cs: bool) -> Result<u64, SiftError> {
        let base = if cs { Self::count_star_of(a)? } else { a };
        let ccopy = pg_op(4, cond, 0, 0)?;
        if cs {
            pg_make_node(8, [base, 0, ccopy, 0, 0, 0], 1 | 2)
        } else {
            let vcopy = pg_op(4, val, 0, 0)?;
            pg_make_node(8, [base, 0, ccopy, vcopy, 0, 0], 2 | 16)
        }
    }

    fn count_arg_of(a: u64, arg: u64, filter: u64) -> Result<u64, SiftError> {
        let vcopy = pg_op(4, arg, 0, 0)?;
        // bit1=set aggfilter, bit3=sift_agg_arg_list(v)+argtypes+collid, bit6=INT8OID
        pg_make_node(8, [a, F_COUNT_ANY, filter, vcopy, 0, 0], 2 | 8 | 64)
    }

    fn unless_none(nc: u64, wn: u64, inner: u64) -> Result<u64, SiftError> {
        let z = pg_make_i64_const(0)?;
        let none = pg_make_op(0, BOOLOID, nc, z, 0, Some(c"="), INT8OID, INT8OID)?;
        let w = pg_make_node(1, [none, wn, 0, 0, 0, 0], -1)?;
        let wl = pg_list_op(5, [w, 0, 0, 0, 0, 0])?;
        let itype = pg_op(6, inner, 0, 0)?;
        pg_make_node(2, [itype, 0, wl, inner, 0, 0], -1)
    }
}

impl ExprNumHost for CNumHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(9, n, 0, 0)
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_op(1, l, 0, 0)? as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        pg_op(2, l, 0, i as i64)
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, SiftError> {
        pg_bool(3, a, b, 0)
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(pg_op(6, e, 0, 0)? as u32)
    }
    fn expr_coll(&self, e: u64) -> Result<u32, SiftError> {
        Ok(pg_op(6, e, 0, 2)? as u32)
    }
    fn expr_safe(&self, e: u64) -> Result<bool, SiftError> {
        Ok(!pg_bool(8, e, 0, 3)? && !pg_bool(8, e, 0, 0)?)
    }
    fn contain_volatile(&self, e: u64) -> Result<bool, SiftError> {
        pg_bool(8, e, 0, 0)
    }
    fn type_is_rowtype(&self, t: u32) -> Result<bool, SiftError> {
        Ok((pg_op(25, u64::from(t), 0, 7)? & 2) != 0)
    }
    fn agg_class(&self, t: u32) -> Result<i32, SiftError> {
        Ok(pg_op(25, u64::from(t), 0, 10)? as i32)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (pg_op(12, op, 0, 0)? & 0xffff_ffff) as u32,
            pg_op(12, op, 0, 1)?,
        ))
    }
    fn numeric_op_code(&self, e: u64) -> Result<u8, SiftError> {
        if pg_op(9, e, 0, 0)? != 4 {
            return Ok(0);
        }
        let (opno, args) = self.op_info(e)?;
        if pg_op(1, args, 0, 0)? != 2
            || pg_op(6, pg_op(2, args, 0, 0)?, 0, 0)? != 1700
            || pg_op(6, pg_op(2, args, 0, 1)?, 0, 0)? != 1700
        {
            return Ok(0);
        }
        Ok(pg_op(25, u64::from(opno), 0, 2)? as u8)
    }
    fn func_code(&self, fid: u32) -> Result<u64, SiftError> {
        pg_op(25, u64::from(fid), 0, 1)
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (pg_op(13, f, 0, 0)? & 0xffff_ffff) as u32,
            pg_op(13, f, 0, 1)?,
        ))
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(14, b, 0, 0)?, pg_op(14, b, 0, 1)?))
    }
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = pg_op(15, nt, 0, 0)?;
        Ok(((f & 0xff) as u8, ((f >> 8) & 1) != 0, pg_op(15, nt, 0, 1)?))
    }
    fn aggref_info(
        &self,
        a: u64,
    ) -> Result<(u32, u32, u64, u64, u8, bool, bool, bool, bool), SiftError> {
        let p = pg_op(16, a, 0, 0)?;
        let args = pg_op(16, a, 0, 1)?;
        let filter = pg_op(16, a, 0, 2)?;
        let fl = pg_op(16, a, 0, 3)?;
        Ok((
            (p & 0xffff_ffff) as u32,
            (p >> 32) as u32,
            args,
            filter,
            (fl & 0xff) as u8,
            ((fl >> 8) & 1) != 0,
            ((fl >> 9) & 1) != 0,
            ((fl >> 10) & 1) != 0,
            ((fl >> 11) & 1) != 0,
        ))
    }
    fn te_expr(&self, te: u64) -> Result<u64, SiftError> {
        pg_op(18, te, 0, 0)
    }
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64, u32, u32), SiftError> {
        let tc = pg_op(17, ce, 0, 3)?;
        Ok((
            pg_op(17, ce, 0, 0)?,
            pg_op(17, ce, 0, 1)?,
            pg_op(17, ce, 0, 2)?,
            (tc & 0xffff_ffff) as u32,
            (tc >> 32) as u32,
        ))
    }
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(17, cw, 0, 4)?, pg_op(17, cw, 0, 5)?))
    }
    fn coalesce_info(&self, c: u64) -> Result<(u64, u32), SiftError> {
        Ok((pg_op(26, c, 0, 0)?, pg_op(26, c, 0, 1)? as u32))
    }
    fn const_info(&self, k: u64) -> Result<(u32, bool, i64), SiftError> {
        let p = pg_op(11, k, 0, 0)?;
        let ty = (p & 0xffff_ffff) as u32;
        let isnull = (p >> 32) != 0;
        let iv = if !isnull && matches!(ty, 20 | 21 | 23) {
            pg_i64(11, k, 0, 1)?
        } else {
            0
        };
        Ok((ty, isnull, iv))
    }
    fn const_scaled_numeric(&self, k: u64) -> Result<Option<(i64, i32)>, SiftError> {
        let cstr = s1_ast_q(21, k, 0, 0, 0, 8)?[0] as usize as *const c_char;
        let mut v = 0i64;
        let mut sc: c_int = 0;
        // SAFETY: `cstr` is a NUL-terminated string returned by `numeric_out`.
        if unsafe { sift_rs_vn_parse_scaled(cstr, &mut v, &mut sc) } {
            Ok(Some((v, sc)))
        } else {
            Ok(None)
        }
    }
    fn resolve_num_col(&self, var_node: u64) -> Result<Option<(usize, i32)>, SiftError> {
        let mut cols = self.cols.borrow_mut();
        if cols.len() >= SIFT_VN_MAX_FACTORS {
            return Ok(None);
        }
        // SAFETY: zero-init `CSiftAggCol`.
        let mut col: CSiftAggCol = unsafe { core::mem::zeroed() };
        let res = s1_ast_q(
            20,
            self.rs,
            var_node,
            (&mut col as *mut CSiftAggCol) as usize as u64,
            0,
            1,
        )?;
        if res[0] != 0 && col.typid == NUMERICOID && col.scale <= 18 {
            let idx = cols.len();
            let scale = col.scale;
            cols.push(col);
            return Ok(Some((idx, scale)));
        }
        Ok(None)
    }
    fn make_and2(&self, a: u64, b: u64) -> Result<u64, SiftError> {
        pg_op(7, a, b, 2)
    }
    fn make_and_list(&self, nodes: &[u64]) -> Result<u64, SiftError> {
        if nodes.is_empty() {
            return Ok(0);
        }
        if nodes.len() == 1 {
            return pg_op(4, nodes[0], 0, 0);
        }
        let list = pg_slice(1, 0, 0, 0, nodes, &[])?;
        let cp = pg_op(4, list, 0, 0)?;
        pg_op(7, cp, 0, 1)
    }
    fn build_filtered_agg(
        &self,
        a: u64,
        cond: u64,
        val: u64,
        count_star: bool,
    ) -> Result<u64, SiftError> {
        Self::filtered_of(a, cond, val, count_star)
    }
    fn build_count_star(&self, a: u64) -> Result<u64, SiftError> {
        Self::count_star_of(a)
    }
    fn build_count_arg(&self, a: u64, arg: u64, filter: u64) -> Result<u64, SiftError> {
        Self::count_arg_of(a, arg, filter)
    }
    fn build_copy_with_filter(&self, a: u64, filter: u64) -> Result<u64, SiftError> {
        let is_star = ((pg_op(16, a, 0, 3)? >> 8) & 1) as i64;
        pg_make_node(8, [a, 0, filter, 0, 0, 0], is_star | 2)
    }
    fn build_case_sum1_else0(&self, a: u64, cond: u64) -> Result<u64, SiftError> {
        let cs = Self::count_star_of(a)?;
        let nc = pg_make_null_const(INT8OID, -1, 0)?;
        let fl = Self::filtered_of(a, cond, 0, true)?;
        Self::unless_none(cs, nc, fl)
    }
    fn build_case_sum_else0(&self, a: u64, cond: u64, val: u64) -> Result<u64, SiftError> {
        let aggtype = (pg_op(16, a, 0, 0)? >> 32) as u32;
        let t = pg_make_node(4, [pg_op(4, cond, 0, 0)?, IS_NOT_TRUE, 0, 0, 0, 0], -1)?;
        let ce = pg_make_node(8, [Self::count_star_of(a)?, 0, t, 0, 0, 0], 1 | 2)?;
        let f1 = Self::filtered_of(a, cond, val, false)?;
        let z0 = pg_make_zero_const(aggtype)?;
        let z = pg_make_node(
            3,
            [u64::from(aggtype), pg_list_op(2, [f1, z0, 0, 0, 0, 0])?, 0, 0, 0, 0],
            0,
        )?;
        let f2 = Self::filtered_of(a, cond, val, false)?;
        Self::unless_none(ce, f2, z)
    }
    fn build_count_null_diff(&self, a: u64, v: u64, rest: u64) -> Result<u64, SiftError> {
        let ac = pg_make_node(8, [Self::count_star_of(a)?, 0, rest, 0, 0, 0], 1 | 2)?;
        let ca = Self::count_arg_of(a, v, pg_op(4, rest, 0, 0)?)?;
        pg_make_op(0, INT8OID, ac, ca, 0, Some(c"-"), INT8OID, INT8OID)
    }
    fn build_sum_coalesce0(&self, a: u64, sum_fn: u32, cv: u64) -> Result<u64, SiftError> {
        let aggtype = (pg_op(16, a, 0, 0)? >> 32) as u32;
        let vcopy = pg_op(4, cv, 0, 0)?;
        let sr = pg_make_node(8, [a, u64::from(sum_fn), 0, vcopy, 0, 0], 8)?;
        let z0 = pg_make_zero_const(aggtype)?;
        let coal = pg_make_node(
            3,
            [u64::from(aggtype), pg_list_op(2, [sr, z0, 0, 0, 0, 0])?, 0, 0, 0, 0],
            0,
        )?;
        let nc = pg_make_null_const(aggtype, -1, 0)?;
        Self::unless_none(Self::count_star_of(a)?, nc, coal)
    }
    fn build_sum1_unless_none(&self, a: u64) -> Result<u64, SiftError> {
        let nc = pg_make_null_const(INT8OID, -1, 0)?;
        Self::unless_none(Self::count_star_of(a)?, nc, Self::count_star_of(a)?)
    }
    fn build_filter_to_case(&self, a: u64) -> Result<u64, SiftError> {
        let args = pg_op(16, a, 0, 1)?;
        let aggfilter = pg_op(16, a, 0, 2)?;
        let val = pg_op(18, pg_op(2, args, 0, 0)?, 0, 0)?;
        let vcopy = pg_op(4, val, 0, 0)?;
        let fcopy = pg_op(4, aggfilter, 0, 0)?;
        let ct = pg_op(6, val, 0, 0)? as u32;
        let cm = pg_op(6, val, 0, 1)? as i32;
        let cc = pg_op(6, val, 0, 2)? as u32;
        let w = pg_make_node(1, [fcopy, vcopy, 0, 0, 0, 0], -1)?;
        let wl = pg_list_op(5, [w, 0, 0, 0, 0, 0])?;
        let def = pg_make_null_const(ct, cm, cc)?;
        let ce = pg_make_node(2, [u64::from(ct), u64::from(cc), wl, def, 0, 0], -1)?;
        // bit1=aggfilter=NULL, bit4=replace first TE expr (without overwriting aggargtypes? wait: filter_to_case keeps aggargtypes, so use bit7=replace TE expr only!)
        pg_make_node(8, [a, 0, 0, ce, 0, 0], 2 | 128)
    }
}

/// Runs `match_vn_derive` directly from Rust and returns `(factors, resolved_cols, scale)`.
pub(crate) fn expr_num_derive(
    rs: u64,
    e: u64,
    max_factors: usize,
) -> Result<Option<(Vec<NumFactor>, Vec<CSiftAggCol>, i32)>, SiftError> {
    let host = CNumHost::new(rs);
    match match_vn_derive(&host, e, max_factors)? {
        Some((facs, scale)) => Ok(Some((facs, host.cols.into_inner(), scale))),
        None => Ok(None),
    }
}

/// Unified Aggref rewrite entrypoint (`mode`: `1=filter_to_case`, `2=bind_agg`, `3=case_mut`, `4=null_mut`).
pub(crate) fn expr_num_rewrite(
    mode: c_int,
    node: u64,
    nonempty_groups: bool,
) -> Result<u64, SiftError> {
    let host = CNumHost::new(0);
    match mode {
        1 => run_filter_to_case(&host, node),
        2 => run_bind_agg(&host, node, nonempty_groups),
        3 => run_case_mut_aggref(&host, node),
        4 => run_null_mut_aggref(&host, node),
        _ => Ok(0),
    }
}
