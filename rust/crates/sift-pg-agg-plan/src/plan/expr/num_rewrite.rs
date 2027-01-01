//! Rewrites aggregates over numeric products, CASE and null tests into forms the scan can fold.
use crate::pg::u64_ptr as nptr;
use crate::plan::expr::analyze::int_const;
use crate::plan::expr::numeric::sift_rs_vn_parse_scaled;
use crate::plan::join::pg::u64_p;
use crate::plan::s1::aggregate_nodes::{
    AggregateArgument, AggregateCopy, boolean_test, case_expression, case_when, coalesce, copy_aggregate,
};
use crate::plan::s1::ast;
use crate::plan::s1::exec::executor;
use crate::plan::s1::host::{pg_make_i64_const, pg_make_null_const, pg_make_op, pg_make_zero_const};
use core::cell::RefCell;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::pg::{BOOLOID, INT8OID, NUMERICOID};
use sift_abi::{PgList, PgNode};
use sift_col_am::expr_num::{
    ExprNumHost, NumFactor, match_vn_derive, run_bind_agg, run_case_mut_aggref, run_filter_to_case, run_null_mut_aggref,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_core::sys::crt::host_cb::{self as native_ast, pg_node_list};
use sift_pg_sys::pg::{BoolTestType, F_COUNT_, F_COUNT_ANY};
const SIFT_VN_MAX_FACTORS: usize = 3;
use crate::pg::NodeOpt;
use sift_pg_base::pg::{McxtRef, borrow::PgRef};
type Expr<'pg> = PgRef<'pg, PgNode>;
struct CNumHost<'pg> {
    memory: McxtRef<'pg>,
    rs: *mut u8,
    cols: RefCell<Vec<CSiftAggCol>>,
}
impl<'pg> CNumHost<'pg> {
    fn new(memory: McxtRef<'pg>, rs: *mut u8) -> Self {
        Self { memory, rs, cols: RefCell::new(Vec::new()) }
    }
    fn copy_expression(&self, node: u64) -> Result<Expr<'pg>, SiftError> {
        unsafe { sift_pg_base::pg::planner::live(crate::pg::node_ptr(native_ast::copy(nptr(node))?)) }
    }
    fn copy(&self, aggregate: u64, change: AggregateCopy<'pg>) -> Result<Expr<'pg>, SiftError> {
        let original = unsafe { PgRef::from_raw(nptr(aggregate)) };
        copy_aggregate(self.memory, original, change)
    }
    fn count_star_of(&self, a: u64, filter: Option<NodeOpt<'pg>>) -> Result<Expr<'pg>, SiftError> {
        self.copy(
            a,
            AggregateCopy {
                function: F_COUNT_,
                star: true,
                argument: AggregateArgument::Star,
                returns_count: true,
                filter,
            },
        )
    }
    fn filtered_of(&self, a: u64, cond: u64, val: u64, star: bool) -> Result<Expr<'pg>, SiftError> {
        let filter = Some(Some(self.copy_expression(cond)?));
        if star {
            return self.count_star_of(a, filter);
        }
        self.copy(
            a,
            AggregateCopy {
                filter,
                argument: AggregateArgument::Retype(self.copy_expression(val)?),
                ..Default::default()
            },
        )
    }
    fn count_arg_of(&self, a: u64, arg: u64, filter: NodeOpt<'pg>) -> Result<Expr<'pg>, SiftError> {
        let argument = AggregateArgument::Replace(self.copy_expression(arg)?);
        self.copy(
            a,
            AggregateCopy {
                function: F_COUNT_ANY,
                filter: Some(filter),
                argument,
                returns_count: true,
                ..Default::default()
            },
        )
    }
    fn case(
        &self,
        condition: NodeOpt<'pg>,
        then: NodeOpt<'pg>,
        otherwise: NodeOpt<'pg>,
        ty: u32,
        coll: u32,
    ) -> Result<Expr<'pg>, SiftError> {
        let when = case_when(self.memory, condition, then)?;
        let branches = unsafe { PgRef::from_raw(executor::list1(when.as_ptr())?) };
        case_expression(self.memory, ty, coll, branches, otherwise)
    }
    fn unless_none(&self, count: Expr<'pg>, when: NodeOpt<'pg>, inner: Expr<'pg>) -> Result<u64, SiftError> {
        let test = pg_make_op(crate::plan::s1::host::PgMakeOpArgs {
            opno: 0,
            restype: BOOLOID,
            l: count.as_ptr(),
            r: pg_make_i64_const(0)?,
            collid: 0,
            name: Some(c"="),
            lt: INT8OID,
            rt: INT8OID,
        })?;
        let ty = native_ast::expr_type(inner.as_ptr())? as u32;
        let condition = unsafe { PgRef::from_raw(nptr(test)) };
        Ok(u64_p(self.case(condition, when, Some(inner), ty, 0)?.as_ptr()))
    }
    fn coalesce_zero(&self, ty: u32, expr: Expr<'pg>) -> Result<Expr<'pg>, SiftError> {
        let args = executor::list2(expr.as_ptr(), nptr(pg_make_zero_const(ty)?))?;
        coalesce(self.memory, ty, unsafe { PgRef::from_raw(args) })
    }
    fn null(&self, ty: u32, typmod: i32, coll: u32) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(unsafe { PgRef::from_raw(nptr(pg_make_null_const(ty, typmod, coll)?)) })
    }
}
impl ExprNumHost for CNumHost<'_> {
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
        Ok(!(native_ast::raises(e as *const _)? != 0) && !(native_ast::volatile(e as *const _)? != 0))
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
        Ok(((native_ast::operator(op as *const _) & 0xffff_ffff) as u32, native_ast::op_args(op as *const _)))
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
        Ok(((native_ast::function(f as *const _) & 0xffff_ffff) as u32, native_ast::func_args(f as *const _)))
    }
    fn bool_info(&self, b: u64) -> Result<(u64, u64), SiftError> {
        Ok((native_ast::bool_kind(b as *const _), native_ast::bool_args(b as *const _)))
    }
    fn nulltest_info(&self, nt: u64) -> Result<(u8, bool, u64), SiftError> {
        let f = native_ast::null_test(nt as *const _);
        Ok(((f & 0xff) as u8, ((f >> 8) & 1) != 0, native_ast::null_arg(nt as *const _)))
    }
    fn aggref_info(&self, a: u64) -> Result<(u32, u32, u64, u64, u8, bool, bool, bool, bool), SiftError> {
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
        Ok((native_ast::when_expr(cw as *const _), native_ast::when_result(cw as *const _)))
    }
    fn coalesce_info(&self, c: u64) -> Result<(u64, u32), SiftError> {
        Ok((native_ast::coalesce_args(c as *const _), native_ast::coalesce_type(c as *const _) as u32))
    }
    fn const_info(&self, k: u64) -> Result<(u32, bool, i64), SiftError> {
        Ok(int_const(k))
    }
    fn const_scaled_numeric(&self, k: u64) -> Result<Option<(i64, i32)>, SiftError> {
        let cstr = ast::numeric_out(self.memory, unsafe { PgRef::from_raw(nptr(k)) })?.as_ptr().cast::<c_char>();
        let mut v = 0i64;
        let mut sc: c_int = 0;
        if unsafe { sift_rs_vn_parse_scaled(cstr, &mut v, &mut sc) } { Ok(Some((v, sc))) } else { Ok(None) }
    }
    fn resolve_num_col(&self, var_node: u64) -> Result<Option<(usize, i32)>, SiftError> {
        let mut cols = self.cols.borrow_mut();
        if cols.len() >= SIFT_VN_MAX_FACTORS {
            return Ok(None);
        }
        let mut col = CSiftAggCol::default();
        let res = ast::aggregate_final_info(
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(self.rs.cast()) },
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(var_node)) },
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw((&raw mut col).cast()) },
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
        native_ast::conjunction(nptr(a), nptr(b))
    }
    fn make_and_list(&self, nodes: &[u64]) -> Result<u64, SiftError> {
        if nodes.is_empty() {
            return Ok(0);
        }
        if nodes.len() == 1 {
            return native_ast::copy(nptr(nodes[0]));
        }
        let list: *mut PgNode = nptr(pg_node_list(nodes, false)?);
        let cp: *mut PgList = nptr(native_ast::copy(list.cast_const())?);
        native_ast::explicit(cp.cast_const())
    }
    fn build_filtered_agg(&self, a: u64, cond: u64, val: u64, count_star: bool) -> Result<u64, SiftError> {
        Ok(u64_p(self.filtered_of(a, cond, val, count_star)?.as_ptr()))
    }
    fn build_count_star(&self, a: u64) -> Result<u64, SiftError> {
        Ok(u64_p(self.count_star_of(a, None)?.as_ptr()))
    }
    fn build_count_arg(&self, a: u64, arg: u64, filter: u64) -> Result<u64, SiftError> {
        Ok(u64_p(self.count_arg_of(a, arg, unsafe { PgRef::from_raw(nptr(filter)) })?.as_ptr()))
    }
    fn build_copy_with_filter(&self, a: u64, filter: u64) -> Result<u64, SiftError> {
        let star = (native_ast::agg_flags(nptr(a)) >> 8) & 1 != 0;
        let filter = Some(unsafe { PgRef::from_raw(nptr(filter)) });
        Ok(u64_p(self.copy(a, AggregateCopy { star, filter, ..Default::default() })?.as_ptr()))
    }
    fn build_case_sum1_else0(&self, a: u64, cond: u64) -> Result<u64, SiftError> {
        self.unless_none(self.count_star_of(a, None)?, self.null(INT8OID, -1, 0)?, self.filtered_of(a, cond, 0, true)?)
    }
    fn build_case_sum_else0(&self, a: u64, cond: u64, val: u64) -> Result<u64, SiftError> {
        let ty = (native_ast::agg_info(nptr(a)) >> 32) as u32;
        let test =
            boolean_test(self.memory, Some(self.copy_expression(cond)?), u64::from(BoolTestType::IS_NOT_TRUE.0))?;
        let count = self.count_star_of(a, Some(Some(test)))?;
        let zero = self.coalesce_zero(ty, self.filtered_of(a, cond, val, false)?)?;
        self.unless_none(count, Some(self.filtered_of(a, cond, val, false)?), zero)
    }
    fn build_count_null_diff(&self, a: u64, v: u64, rest: u64) -> Result<u64, SiftError> {
        let filter = unsafe { PgRef::from_raw(nptr(rest)) };
        let count = self.count_star_of(a, Some(filter))?;
        let values = self.count_arg_of(a, v, filter.map(|_| self.copy_expression(rest)).transpose()?)?;
        pg_make_op(crate::plan::s1::host::PgMakeOpArgs {
            opno: 0,
            restype: INT8OID,
            l: count.as_ptr(),
            r: u64_p(values.as_ptr()),
            collid: 0,
            name: Some(c"-"),
            lt: INT8OID,
            rt: INT8OID,
        })
    }
    fn build_sum_coalesce0(&self, a: u64, sum_fn: u32, cv: u64) -> Result<u64, SiftError> {
        let ty = (native_ast::agg_info(nptr(a)) >> 32) as u32;
        let argument = AggregateArgument::Replace(self.copy_expression(cv)?);
        let sum = self.copy(a, AggregateCopy { function: sum_fn, argument, ..Default::default() })?;
        self.unless_none(self.count_star_of(a, None)?, self.null(ty, -1, 0)?, self.coalesce_zero(ty, sum)?)
    }
    fn build_sum1_unless_none(&self, a: u64) -> Result<u64, SiftError> {
        self.unless_none(self.count_star_of(a, None)?, self.null(INT8OID, -1, 0)?, self.count_star_of(a, None)?)
    }
    fn build_filter_to_case(&self, a: u64) -> Result<u64, SiftError> {
        let args: *mut PgList = nptr(native_ast::agg_args(nptr(a)));
        let val = native_ast::target_expr(nptr(native_ast::nth(args.cast_const(), 0)));
        let ty = native_ast::expr_type(nptr(val))? as u32;
        let tm = native_ast::typmod(nptr(val))? as i32;
        let coll = native_ast::collation(nptr(val))? as u32;
        let filter = self.copy_expression(native_ast::agg_filter(nptr(a)))?;
        let case = self.case(Some(filter), Some(self.copy_expression(val)?), self.null(ty, tm, coll)?, ty, coll)?;
        let change =
            AggregateCopy { filter: Some(None), argument: AggregateArgument::Substitute(case), ..Default::default() };
        Ok(u64_p(self.copy(a, change)?.as_ptr()))
    }
}
pub fn expr_num_derive(
    rs: u64,
    e: u64,
    max_factors: usize,
) -> Result<Option<(Vec<NumFactor>, Vec<CSiftAggCol>, i32)>, SiftError> {
    with_current(|memory| {
        let host = CNumHost::new(memory, nptr(rs));
        match match_vn_derive(&host, e, max_factors)? {
            Some((facs, scale)) => Ok(Some((facs, host.cols.into_inner(), scale))),
            None => Ok(None),
        }
    })
}
pub fn expr_filter_to_case(node: u64) -> Result<u64, SiftError> {
    with_current(|memory| run_filter_to_case(&CNumHost::new(memory, ptr::null_mut()), node))
}
pub fn expr_bind_aggregate(node: u64, nonempty_groups: bool) -> Result<u64, SiftError> {
    with_current(|memory| run_bind_agg(&CNumHost::new(memory, ptr::null_mut()), node, nonempty_groups))
}
pub fn expr_case_aggregate(node: u64) -> Result<u64, SiftError> {
    with_current(|memory| run_case_mut_aggref(&CNumHost::new(memory, ptr::null_mut()), node))
}
pub fn expr_null_aggregate(node: u64) -> Result<u64, SiftError> {
    with_current(|memory| run_null_mut_aggref(&CNumHost::new(memory, ptr::null_mut()), node))
}
