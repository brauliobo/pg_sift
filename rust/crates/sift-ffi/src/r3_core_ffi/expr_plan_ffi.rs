//! Rust planning-check driver for `src/agg/expr/pg.h`, backed by `#![forbid(unsafe_code)]`
//! `sift_col_am::expr_plan`.

use core::ffi::c_int;

use sift_col_am::expr_plan::{
    ExprPlanHost, run_cache_ok, run_case_count_pred, run_coal_plan_init, run_collect_vars,
    run_leader_only, run_pgexpr_exec, run_plan_ok, run_strip_zero_interval,
};
use sift_host::SiftError;

use super::expr_eval_ffi::{CSiftAggPgExpr, CSiftCoalesceArg};
use super::host_cb::{pg_children, pg_op, pg_slice};
use crate::r3_apv_ffi::s1_host::{S1Io, s1_ast};

struct PgExprPlanHost;

impl PgExprPlanHost {
    fn leaf(sub: u32, a: u64, b: u64, c: i64) -> Result<u64, SiftError> {
        let mut io = S1Io {
            a: [a, b, 0, 0, 0, 0],
            i: [i64::from(sub), c, 0, 0],
            f: [0.0; 4],
            out: [0; 4],
        };
        s1_ast(16, &mut io)
    }
}

impl ExprPlanHost for PgExprPlanHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(9, n, 0, 0)
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        pg_op(5, n, 0, 0)
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_op(1, l, 0, 0)? as usize)
    }
    fn list_nth(&self, l: u64, idx: usize) -> Result<u64, SiftError> {
        pg_op(2, l, 0, idx as i64)
    }
    fn expr_type(&self, n: u64) -> Result<u32, SiftError> {
        Ok(pg_op(6, n, 0, 0)? as u32)
    }
    fn base_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(pg_op(6, u64::from(t), 0, 3)? as u32)
    }
    fn children(&self, n: u64) -> Result<Vec<u64>, SiftError> {
        pg_children(n, 0, 0, false)
    }
    fn var_info(&self, v: u64) -> Result<(u32, i16, u32), SiftError> {
        let p = pg_op(10, v, 0, 0)?;
        Ok((
            (p & 0xffff) as u32,
            ((p >> 16) & 0xffff) as i16,
            ((p >> 32) & 0xffff) as u32,
        ))
    }
    fn const_info(&self, c: u64) -> Result<(u32, bool, i64), SiftError> {
        let p = pg_op(11, c, 0, 0)?;
        let ty = p as u32;
        let isnull = ((p >> 32) & 1) != 0;
        let val = if !isnull && (ty == 21 || ty == 23 || ty == 20) {
            pg_op(11, c, 0, 1)? as i64
        } else {
            0
        };
        Ok((ty, isnull, val))
    }
    fn param_info(&self, p: u64) -> Result<(u32, i32), SiftError> {
        let x = pg_op(19, p, 0, 0)?;
        Ok(((x & 0xff) as u32, ((x >> 8) & 0xffff) as i32))
    }
    fn op_info(&self, o: u64) -> Result<(u32, u64), SiftError> {
        Ok((pg_op(12, o, 0, 3)? as u32, pg_op(12, o, 0, 1)?))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64), SiftError> {
        Ok((pg_op(13, f, 0, 0)? as u32, pg_op(13, f, 0, 1)?))
    }
    fn case_info(&self, ce: u64) -> Result<(u64, u64, u64), SiftError> {
        Ok((
            pg_op(17, ce, 0, 0)?,
            pg_op(17, ce, 0, 1)?,
            pg_op(17, ce, 0, 2)?,
        ))
    }
    fn casewhen_info(&self, cw: u64) -> Result<(u64, u64), SiftError> {
        Ok((pg_op(17, cw, 0, 4)?, pg_op(17, cw, 0, 5)?))
    }
    fn coalesce_info(&self, ce: u64) -> Result<(u64, u32), SiftError> {
        Ok((pg_op(26, ce, 0, 0)?, pg_op(26, ce, 0, 1)? as u32))
    }
    fn relabel_info(&self, rl: u64) -> Result<(u64, u32), SiftError> {
        Ok((Self::leaf(1, rl, 0, 0)?, Self::leaf(1, rl, 0, 1)? as u32))
    }
    fn is_zero_interval(&self, c: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(2, c, 0, 0)? != 0)
    }
    fn volatile_or_srf(&self, n: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(3, n, 0, 0)? != 0)
    }
    fn initplan_ok(&self, root: u64, p: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(4, root, p, 0)? != 0)
    }
    fn lut_subplan_ok(&self, root: u64, sp: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(4, root, sp, 1)? != 0)
    }
    fn subplan_param_ids(&self, sp: u64) -> Result<Vec<i32>, SiftError> {
        let n = Self::leaf(5, sp, 0, -1)? as usize;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(Self::leaf(5, sp, 0, i as i64)? as i32);
        }
        Ok(out)
    }
    fn subplan_cache_ok(&self, ps: u64, sp: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(6, ps, sp, 0)? != 0)
    }
    fn coal_const_val(&self, c: u64, detoast_text: bool) -> Result<u64, SiftError> {
        Self::leaf(7, c, u64::from(detoast_text), 0)
    }
    fn is_parallel_safe(&self, root: u64, n: u64) -> Result<bool, SiftError> {
        Ok(Self::leaf(8, root, n, 0)? != 0)
    }
}

/// Dispatches `expr_plan` AST planning checks and walkers directly from Rust.
///
/// # Safety
/// `pgx` must be valid for `mode == 7`.
pub(crate) unsafe fn expr_plan_run(
    mode: c_int,
    a: u64,
    b: u64,
    c: u64,
    flag: bool,
    pgx: *mut CSiftAggPgExpr,
) -> Result<(u64, u64, bool), SiftError> {
    let host = PgExprPlanHost;
    let mut r_u64 = 0u64;
    let mut r_u64_b = 0u64;
    let mut r_bool = false;
    match mode {
        1 => r_bool = run_pgexpr_exec(&host, a)?,
        2 => {
            if let Some((pred, res)) = run_case_count_pred(&host, a, flag)? {
                r_u64 = pred;
                r_u64_b = res;
            }
        }
        3 => r_u64 = run_strip_zero_interval(&host, a)?,
        4 => r_bool = run_plan_ok(&host, a, b, flag)?,
        5 => {
            let (vars, ok) = run_collect_vars(&host, a, b as u32, c as u32)?;
            let mut copied = Vec::with_capacity(vars.len());
            for v in vars {
                copied.push(pg_op(4, v, 0, 0)?);
            }
            r_u64 = if copied.is_empty() {
                0
            } else {
                pg_slice(1, 0, 0, 0, &copied, &[])?
            };
            r_bool = ok;
        }
        6 => r_bool = run_leader_only(&host, a, b)?,
        7 => {
            // SAFETY: caller passes valid `SiftAggPgExpr *` for mode 7.
            let x = unsafe { &mut *pgx };
            let nin = (x.nin.max(0) as usize).min(x.inputs.len());
            let in_types: Vec<(u32, i32)> =
                x.inputs[..nin].iter().map(|i| (i.typid, i.scale)).collect();
            let plan = run_coal_plan_init(&host, a, &in_types, x.eval_byval)?;
            x.coal.active = plan.active;
            x.coal.all_simple = plan.all_simple;
            x.coal.nargs = plan.args.len() as c_int;
            for (idx, ca) in plan.args.iter().enumerate() {
                x.coal.arg[idx] = CSiftCoalesceArg {
                    is_const: ca.is_const,
                    constisnull: ca.const_isnull,
                    in_idx: ca.in_idx,
                    constval: ca.const_val as usize,
                };
            }
        }
        8 => r_bool = run_cache_ok(&host, a, b)?,
        _ => {}
    }
    Ok((r_u64, r_u64_b, r_bool))
}
