use super::host_cb::pg_node_list;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID, NUMERICOID};
use sift_col_am::expr_num::{
    ExprNumHost, NumFactor, match_vn_derive, run_bind_agg, run_case_mut_aggref, run_filter_to_case,
    run_null_mut_aggref,
};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_plan::plan::expr::numeric::sift_rs_vn_parse_scaled;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_agg_plan::plan::s1::aggregate_nodes::{
    AggregateArgument, AggregateCopy, boolean_test, case_expression, case_when, coalesce,
    copy_aggregate,
};
use sift_pg_agg_plan::plan::s1::ast;
use sift_pg_agg_plan::plan::s1::exec::executor;
use sift_pg_agg_plan::plan::s1::host::{
    pg_make_i64_const, pg_make_null_const, pg_make_op, pg_make_zero_const,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_COUNT_STAR: u64 = 2803;
const F_COUNT_ANY: u64 = 2147;
const IS_NOT_TRUE: u64 = 1;
const SIFT_VN_MAX_FACTORS: usize = 3;
struct CNumHost {
    rs: *mut c_void,
    cols: RefCell<Vec<CSiftAggCol>>,
}
impl CNumHost {
    fn new(rs: *mut c_void) -> Self {
        Self {
            rs,
            cols: RefCell::new(Vec::new()),
        }
    }
    fn count_star_of(a: u64) -> Result<u64, SiftError> {
        Ok((copy_aggregate(
            (a as usize as *mut c_void).cast(),
            AggregateCopy {
                function: F_COUNT_STAR as u32,
                star: true,
                argument: AggregateArgument::Star,
                returns_count: true,
                ..AggregateCopy::default()
            },
        )?) as usize as u64)
    }
    fn filtered_of(a: u64, cond: u64, val: u64, cs: bool) -> Result<u64, SiftError> {
        let base = if cs {
            Self::count_star_of(a)? as usize as *mut c_void
        } else {
            a as usize as *mut c_void
        };
        let ccopy = native_ast::copy(cond as *const _)? as usize as *mut c_void;
        if cs {
            Ok(u64_p(copy_aggregate(
                base.cast(),
                AggregateCopy {
                    star: true,
                    filter: Some(ccopy.cast()),
                    ..AggregateCopy::default()
                },
            )?))
        } else {
            let vcopy = native_ast::copy(val as *const _)? as usize as *mut c_void;
            Ok(u64_p(copy_aggregate(
                base.cast(),
                AggregateCopy {
                    filter: Some(ccopy.cast()),
                    argument: AggregateArgument::Retype(vcopy.cast()),
                    ..AggregateCopy::default()
                },
            )?))
        }
    }
    fn count_arg_of(a: u64, arg: u64, filter: u64) -> Result<u64, SiftError> {
        let vcopy = native_ast::copy(arg as *const _)? as usize as *mut c_void;
        Ok(u64_p(copy_aggregate(
            (a as usize as *mut c_void).cast(),
            AggregateCopy {
                function: F_COUNT_ANY as u32,
                filter: Some((filter as usize as *mut c_void).cast()),
                argument: AggregateArgument::Replace(vcopy.cast()),
                returns_count: true,
                ..AggregateCopy::default()
            },
        )?))
    }
    fn unless_none(
        nc: *mut c_void,
        wn: u64,
        inner: *mut sift_abi::PgNode,
    ) -> Result<u64, SiftError> {
        let z = pg_make_i64_const(0)?;
        let none = pg_make_op(sift_pg_agg_plan::plan::s1::host::PgMakeOpArgs {
            opno: 0,
            restype: BOOLOID,
            l: nc.cast(),
            r: z,
            collid: 0,
            name: Some(c"="),
            lt: INT8OID,
            rt: INT8OID,
        })? as usize as *mut c_void;
        let w = case_when(none.cast(), (wn as usize as *mut c_void).cast())?;
        let wl = executor::list1(w)?;
        let itype = native_ast::expr_type(inner.cast_const())?;
        Ok(u64_p(case_expression(itype as u32, 0, wl, inner.cast())?))
    }
    fn coalesce_zero(aggtype: u32, expr: *mut c_void) -> Result<*mut c_void, SiftError> {
        let z0 = pg_make_zero_const(aggtype)? as usize as *mut c_void;
        let args = executor::list2(expr.cast(), z0.cast())?;
        Ok((coalesce(aggtype, args)?).cast())
    }
}
impl ExprNumHost for CNumHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::tag(n as *const _))
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(native_ast::length(l as *const _) as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(l as *const _, i as i64))
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, SiftError> {
        native_ast::equal(a as *const _, b as *const _).map(|value| value != 0)
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(native_ast::expr_type(e as *const _)? as u32)
    }
    fn expr_coll(&self, e: u64) -> Result<u32, SiftError> {
        Ok(native_ast::collation(e as *const _)? as u32)
    }
    fn expr_safe(&self, e: u64) -> Result<bool, SiftError> {
        Ok(!(native_ast::raises(e as *const _)? != 0)
            && !(native_ast::volatile(e as *const _)? != 0))
    }
    fn contain_volatile(&self, e: u64) -> Result<bool, SiftError> {
        native_ast::volatile(e as *const _).map(|value| value != 0)
    }
    fn type_is_rowtype(&self, t: u32) -> Result<bool, SiftError> {
        Ok((native_ast::type_flags(u32::from(t))? & 2) != 0)
    }
    fn agg_class(&self, t: u32) -> Result<i32, SiftError> {
        Ok(native_ast::type_class(u32::from(t))? as i32)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (native_ast::operator(op as *const _) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
        ))
    }
    fn numeric_op_code(&self, e: u64) -> Result<u8, SiftError> {
        if native_ast::tag(e as *const _) != 4 {
            return Ok(0);
        }
        let (opno, args) = self.op_info(e)?;
        if native_ast::length(args as *const _) != 2
            || native_ast::expr_type((native_ast::nth(args as *const _, 0)) as *const _)? != 1700
            || native_ast::expr_type((native_ast::nth(args as *const _, 1)) as *const _)? != 1700
        {
            return Ok(0);
        }
        Ok(native_ast::arithmetic(u32::from(opno))? as u8)
    }
    fn func_code(&self, fid: u32) -> Result<u64, SiftError> {
        native_ast::aggregate_name(u32::from(fid))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (native_ast::function(f as *const _) & 0xffff_ffff) as u32,
            native_ast::func_args(f as *const _),
        ))
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((
            native_ast::bool_kind(b as *const _),
            native_ast::bool_args(b as *const _),
        ))
    }
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = native_ast::null_test(nt as *const _);
        Ok((
            (f & 0xff) as u8,
            ((f >> 8) & 1) != 0,
            native_ast::null_arg(nt as *const _),
        ))
    }
    fn aggref_info(
        &self,
        a: u64,
    ) -> Result<(u32, u32, u64, u64, u8, bool, bool, bool, bool), SiftError> {
        let p = native_ast::agg_info(a as *const _);
        let args = native_ast::agg_args(a as *const _);
        let filter = native_ast::agg_filter(a as *const _);
        let fl = native_ast::agg_flags(a as *const _);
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
        Ok(native_ast::target_expr(te as *const _))
    }
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64, u32, u32), SiftError> {
        let tc = native_ast::case_type(ce as *const _);
        Ok((
            native_ast::case_arg(ce as *const _),
            native_ast::case_arms(ce as *const _),
            native_ast::case_default(ce as *const _),
            (tc & 0xffff_ffff) as u32,
            (tc >> 32) as u32,
        ))
    }
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError> {
        Ok((
            native_ast::when_expr(cw as *const _),
            native_ast::when_result(cw as *const _),
        ))
    }
    fn coalesce_info(&self, c: u64) -> Result<(u64, u32), SiftError> {
        Ok((
            native_ast::coalesce_args(c as *const _),
            native_ast::coalesce_type(c as *const _) as u32,
        ))
    }
    fn const_info(&self, k: u64) -> Result<(u32, bool, i64), SiftError> {
        let p = native_ast::const_info(k as *const _);
        let ty = (p & 0xffff_ffff) as u32;
        let isnull = (p >> 32) != 0;
        let iv = if !isnull && matches!(ty, 20 | 21 | 23) {
            native_ast::const_int(k as *const _) as i64
        } else {
            0
        };
        Ok((ty, isnull, iv))
    }
    fn const_scaled_numeric(&self, k: u64) -> Result<Option<(i64, i32)>, SiftError> {
        let cstr = ast::numeric_out((k as usize as *mut c_void).cast())?.cast::<c_char>();
        let mut v = 0i64;
        let mut sc: c_int = 0;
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
        let mut col = CSiftAggCol::default();
        let res = ast::aggregate_final_info(
            self.rs.cast(),
            (var_node as usize as *mut c_void).cast(),
            ((&mut col as *mut CSiftAggCol).cast::<c_void>()).cast(),
        )?;
        if res != 0 && col.typid == NUMERICOID && col.scale <= 18 {
            let idx = cols.len();
            let scale = col.scale;
            cols.push(col);
            return Ok(Some((idx, scale)));
        }
        Ok(None)
    }
    fn make_and2(&self, a: u64, b: u64) -> Result<u64, SiftError> {
        native_ast::conjunction(a as *const _, b as *const _)
    }
    fn make_and_list(&self, nodes: &[u64]) -> Result<u64, SiftError> {
        if nodes.is_empty() {
            return Ok(0);
        }
        if nodes.len() == 1 {
            return native_ast::copy((nodes[0]) as *const _);
        }
        let list = pg_node_list(nodes, false)? as usize as *mut PgNode;
        let cp = native_ast::copy(list.cast_const())? as usize as *mut PgList;
        native_ast::explicit(cp.cast_const())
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
        let star = (native_ast::agg_flags(a as *const _) >> 8) & 1 != 0;
        Ok(u64_p(copy_aggregate(
            (a as usize as *mut c_void).cast(),
            AggregateCopy {
                star,
                filter: Some((filter as usize as *mut c_void).cast()),
                ..AggregateCopy::default()
            },
        )?))
    }
    fn build_case_sum1_else0(&self, a: u64, cond: u64) -> Result<u64, SiftError> {
        let cs = Self::count_star_of(a)? as usize as *mut c_void;
        let nc = pg_make_null_const(INT8OID, -1, 0)?;
        let fl = Self::filtered_of(a, cond, 0, true)? as usize as *mut c_void;
        Self::unless_none(cs, nc, fl.cast())
    }
    fn build_case_sum_else0(&self, a: u64, cond: u64, val: u64) -> Result<u64, SiftError> {
        let aggtype = (native_ast::agg_info(a as *const _) >> 32) as u32;
        let t = boolean_test(
            (native_ast::copy(cond as *const _)? as usize as *mut c_void).cast(),
            IS_NOT_TRUE,
        )?;
        let ce = copy_aggregate(
            (Self::count_star_of(a)? as usize as *mut c_void).cast(),
            AggregateCopy {
                star: true,
                filter: Some(t),
                ..AggregateCopy::default()
            },
        )?;
        let f1 = Self::filtered_of(a, cond, val, false)? as usize as *mut c_void;
        let z = Self::coalesce_zero(aggtype, f1)?;
        let f2 = Self::filtered_of(a, cond, val, false)?;
        Self::unless_none(ce.cast(), f2, z.cast())
    }
    fn build_count_null_diff(&self, a: u64, v: u64, rest: u64) -> Result<u64, SiftError> {
        let ac = copy_aggregate(
            (Self::count_star_of(a)? as usize as *mut c_void).cast(),
            AggregateCopy {
                star: true,
                filter: Some((rest as usize as *mut c_void).cast()),
                ..AggregateCopy::default()
            },
        )?;
        let ca = Self::count_arg_of(a, v, native_ast::copy(rest as *const _)?)?;
        pg_make_op(sift_pg_agg_plan::plan::s1::host::PgMakeOpArgs {
            opno: 0,
            restype: INT8OID,
            l: ac,
            r: ca,
            collid: 0,
            name: Some(c"-"),
            lt: INT8OID,
            rt: INT8OID,
        })
    }
    fn build_sum_coalesce0(&self, a: u64, sum_fn: u32, cv: u64) -> Result<u64, SiftError> {
        let aggtype = (native_ast::agg_info(a as *const _) >> 32) as u32;
        let vcopy = native_ast::copy(cv as *const _)? as usize as *mut c_void;
        let sr = copy_aggregate(
            (a as usize as *mut c_void).cast(),
            AggregateCopy {
                function: sum_fn,
                argument: AggregateArgument::Replace(vcopy.cast()),
                ..AggregateCopy::default()
            },
        )?;
        let coal = Self::coalesce_zero(aggtype, sr.cast())?;
        let nc = pg_make_null_const(aggtype, -1, 0)?;
        Self::unless_none(
            Self::count_star_of(a)? as usize as *mut c_void,
            nc,
            coal.cast(),
        )
    }
    fn build_sum1_unless_none(&self, a: u64) -> Result<u64, SiftError> {
        let nc = pg_make_null_const(INT8OID, -1, 0)?;
        Self::unless_none(
            Self::count_star_of(a)? as usize as *mut c_void,
            nc,
            Self::count_star_of(a)? as usize as *mut sift_abi::PgNode,
        )
    }
    fn build_filter_to_case(&self, a: u64) -> Result<u64, SiftError> {
        let args = native_ast::agg_args(a as *const _) as usize as *mut PgList;
        let aggfilter = native_ast::agg_filter(a as *const _) as usize as *mut PgNode;
        let val = native_ast::target_expr((native_ast::nth(args.cast_const(), 0)) as *const _)
            as usize as *mut PgNode;
        let vcopy = native_ast::copy(val.cast_const())? as usize as *mut c_void;
        let fcopy = native_ast::copy(aggfilter.cast_const())? as usize as *mut c_void;
        let ct = native_ast::expr_type(val.cast_const())? as u32;
        let cm = native_ast::typmod(val.cast_const())? as i32;
        let cc = native_ast::collation(val.cast_const())? as u32;
        let w = case_when(fcopy.cast(), vcopy.cast())?;
        let wl = executor::list1(w)?;
        let def = pg_make_null_const(ct, cm, cc)? as usize as *mut c_void;
        let ce = case_expression(ct, cc, wl, def.cast())?;
        Ok(u64_p(copy_aggregate(
            (a as usize as *mut c_void).cast(),
            AggregateCopy {
                filter: Some(ptr::null_mut()),
                argument: AggregateArgument::Substitute(ce),
                ..AggregateCopy::default()
            },
        )?))
    }
}
pub fn expr_num_derive(
    rs: u64,
    e: u64,
    max_factors: usize,
) -> Result<Option<(Vec<NumFactor>, Vec<CSiftAggCol>, i32)>, SiftError> {
    let host = CNumHost::new(rs as usize as *mut c_void);
    match match_vn_derive(&host, e, max_factors)? {
        Some((facs, scale)) => Ok(Some((facs, host.cols.into_inner(), scale))),
        None => Ok(None),
    }
}
pub fn expr_filter_to_case(node: u64) -> Result<u64, SiftError> {
    run_filter_to_case(&CNumHost::new(ptr::null_mut()), node)
}
pub fn expr_bind_aggregate(node: u64, nonempty_groups: bool) -> Result<u64, SiftError> {
    run_bind_agg(&CNumHost::new(ptr::null_mut()), node, nonempty_groups)
}
pub fn expr_case_aggregate(node: u64) -> Result<u64, SiftError> {
    run_case_mut_aggref(&CNumHost::new(ptr::null_mut()), node)
}
pub fn expr_null_aggregate(node: u64) -> Result<u64, SiftError> {
    run_null_mut_aggref(&CNumHost::new(ptr::null_mut()), node)
}
