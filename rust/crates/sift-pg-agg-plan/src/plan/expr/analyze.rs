//! Decides how the planner may run an expression: by PostgreSQL, from a value cache, or in the leader alone.
use crate::pg::u64_ptr as nptr;
use crate::plan::s1::ast;
use sift_col_am::expr_plan::{
    ExprPlanHost, run_cache_ok, run_case_count_pred, run_coal_plan_init, run_collect_vars, run_leader_only,
    run_pgexpr_exec, run_plan_ok, run_strip_zero_interval,
};
use sift_host::SiftError;
use sift_pg_agg_abi::crt_expr_eval::{CSiftAggPgExpr, CSiftCoalesceArg};
use sift_pg_core::sys::crt::host_cb::{self as native_ast, pg_node_list, with_pg_children};
/// The type of a constant, whether it is NULL, and its value when it is an integer.
pub(crate) fn int_const(constant: u64) -> (u32, bool, i64) {
    let info = native_ast::const_info(constant as *const _);
    let (ty, isnull) = (info as u32, (info >> 32) & 1 != 0);
    let value =
        if !isnull && matches!(ty, 20 | 21 | 23) { native_ast::const_int(constant as *const _) as i64 } else { 0 };
    (ty, isnull, value)
}
struct PgExprPlanHost;
impl ExprPlanHost for PgExprPlanHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::tag(n as *const _))
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::strip(n as *const _))
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(native_ast::length(l as *const _) as usize)
    }
    fn list_nth(&self, l: u64, idx: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(l as *const _, idx as i64))
    }
    fn expr_type(&self, n: u64) -> Result<u32, SiftError> {
        Ok(native_ast::expr_type(n as *const _)? as u32)
    }
    fn base_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(native_ast::base_type(u32::from(t))? as u32)
    }
    fn children(&self, n: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        if n == 0 {
            return Ok(sift_host::StackVec::new());
        }
        if matches!(native_ast::tag(n as *const _), 1 | 2 | 3 | 15 | 35 | 36 | 37) {
            return Ok(sift_host::StackVec::new());
        }
        let mut out = sift_host::StackVec::new();
        if crate::plan::host::client::try_expr_children_fast(nptr(n), false, &mut out) {
            return Ok(out);
        }
        with_pg_children(n, 0, 0, false, |items| Ok(sift_host::StackVec::from_slice(items)))
    }
    fn var_info(&self, v: u64) -> Result<(u32, i16, u32), SiftError> {
        let p = native_ast::var_info(v as *const _);
        Ok(((p & 0xffff) as u32, ((p >> 16) & 0xffff) as i16, ((p >> 32) & 0xffff) as u32))
    }
    fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError> {
        Ok(int_const(c))
    }
    fn param_info(&self, p: u64) -> Result<(u32, i32), SiftError> {
        let x = native_ast::param(p as *const _);
        Ok(((x & 0xff) as u32, ((x >> 8) & 0xffff) as i32))
    }
    fn op_info(&self, o: u64) -> Result<(u32, u64), SiftError> {
        Ok((native_ast::opcode(o as *const _)? as u32, native_ast::op_args(o as *const _)))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError> {
        Ok((native_ast::function(f as *const _) as u32, native_ast::func_args(f as *const _)))
    }
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64), SiftError> {
        Ok((
            native_ast::case_arg(ce as *const _),
            native_ast::case_arms(ce as *const _),
            native_ast::case_default(ce as *const _),
        ))
    }
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError> {
        Ok((native_ast::when_expr(cw as *const _), native_ast::when_result(cw as *const _)))
    }
    fn coalesce_info(&self, ce: u64) -> Result<(u64, u32), SiftError> {
        Ok((native_ast::coalesce_args(ce as *const _), native_ast::coalesce_type(ce as *const _) as u32))
    }
    fn relabel_info(&self, rl: u64) -> Result<(u64, u32), SiftError> {
        Ok((
            ast::relabel_argument(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(rl)) })?,
            ast::relabel_type(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(rl)) })? as u32,
        ))
    }
    fn is_zero_interval(&self, c: u64) -> Result<bool, SiftError> {
        Ok(ast::interval_constant(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(c)) })? != 0)
    }
    fn volatile_or_srf(&self, n: u64) -> Result<bool, SiftError> {
        Ok(ast::volatile(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(n)) })? != 0)
    }
    fn initplan_ok(&self, root: u64, p: u64) -> Result<bool, SiftError> {
        Ok(ast::plan_init_is_simple(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(root)) }, unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(nptr(p))
        })? != 0)
    }
    fn lut_subplan_ok(&self, root: u64, sp: u64) -> Result<bool, SiftError> {
        Ok(ast::subplan_init_is_simple(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(root)) }, unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(nptr(sp))
        })? != 0)
    }
    fn subplan_param_ids(&self, sp: u64) -> Result<Vec<i32>, SiftError> {
        let n = ast::subplan_param_count(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(sp)) })? as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(
                ast::subplan_param(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(sp)) }, i as i64)? as i32
            );
        }
        Ok(out)
    }
    fn subplan_cache_ok(&self, ps: u64, sp: u64) -> Result<bool, SiftError> {
        Ok(ast::init_expression_state(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(ps)) }, unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(nptr(sp))
        })? != 0)
    }
    fn coal_const_val(&self, c: u64, detoast_text: bool) -> Result<u64, SiftError> {
        ast::constant_text(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nptr(c)) }, u64::from(detoast_text))
    }
    fn is_parallel_safe(&self, root: u64, n: u64) -> Result<bool, SiftError> {
        Ok(ast::is_parallel_safe(nptr(root), nptr(n))? != 0)
    }
}
pub fn expr_executable(expr: u64) -> Result<bool, SiftError> {
    run_pgexpr_exec(&PgExprPlanHost, expr)
}
pub fn expr_case_count_pred(expr: u64, nullable: bool) -> Result<Option<(u64, u64)>, SiftError> {
    run_case_count_pred(&PgExprPlanHost, expr, nullable)
}
pub fn expr_strip_zero_interval(expr: u64) -> Result<u64, SiftError> {
    run_strip_zero_interval(&PgExprPlanHost, expr)
}
pub fn expr_plan_ok(root: u64, expr: u64, quals: bool) -> Result<bool, SiftError> {
    run_plan_ok(&PgExprPlanHost, root, expr, quals)
}
pub fn expr_collect_vars(expr: u64, relid: u32, elem_relid: u32) -> Result<(u64, bool), SiftError> {
    let (vars, ok) = run_collect_vars(&PgExprPlanHost, expr, relid, elem_relid)?;
    let mut copied = Vec::with_capacity(vars.len());
    for v in vars {
        copied.push(native_ast::copy(v as *const _)?);
    }
    let list = if copied.is_empty() { 0 } else { pg_node_list(&copied, false)? };
    Ok((list, ok))
}
pub fn expr_leader_only(root: u64, node: u64) -> Result<bool, SiftError> {
    run_leader_only(&PgExprPlanHost, root, node)
}
pub fn expr_plan_coalesce(expr: u64, x: &mut CSiftAggPgExpr) -> Result<(), SiftError> {
    let nin = (x.nin.max(0) as usize).min(x.inputs.len());
    let in_types: Vec<(u32, i32)> = x.inputs[..nin].iter().map(|i| (i.typid, i.scale)).collect();
    let plan = run_coal_plan_init(&PgExprPlanHost, expr, &in_types, x.eval_byval)?;
    x.coal.active = plan.active;
    x.coal.all_simple = plan.all_simple;
    x.coal.nargs = plan.args.len() as i32;
    for (arg, ca) in x.coal.arg.iter_mut().zip(&plan.args) {
        *arg = CSiftCoalesceArg {
            is_const: ca.is_const,
            constisnull: ca.const_isnull,
            in_idx: ca.in_idx,
            constval: ca.const_val as usize,
        };
    }
    Ok(())
}
pub fn expr_cache_ok(plan_state: u64, expr: u64) -> Result<bool, SiftError> {
    run_cache_ok(&PgExprPlanHost, plan_state, expr)
}
