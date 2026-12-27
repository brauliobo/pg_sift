//! Safe Rust adapter for `sift-plan-ir::cte_barrier_driver`, backed by
//! `pl_cte_leaf`, `pl_cte_tree`, and direct Rust calls (zero C barrier dispatcher).

#![cfg(feature = "host-pg")]

use crate::plan::host::cte;
use crate::plan::host::pg;
use std::collections::BTreeSet;

use sift_host::SiftError;
use sift_plan_ir::cte::barrier_driver::BarrierOpInfo;
use sift_plan_ir::cte::barrier_driver::CteBarrierHost;
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pg_ast::pg_contain_volatile;
use crate::plan::cte::leaf::{
    FD_NTEST_ARG, FD_NTEST_ISROW, FD_OPER_ARGS, FD_OPER_NO, FD_SCALAR_ARR_ARGS, FD_SCALAR_ARR_OPNO,
    FD_SCALAR_ARR_USEOR, NK_CONST, NK_RELABEL, NK_SAOP, fd_get, node_tags, p_list_free, p_list_len,
    p_list_nth, p_list_vec, p_ptrs_to_list, pred,
};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::tree::{
    WalkCtrl, collect_and_clauses, planner_replaces, remap_reader_expr, unwrap_relabel, walk_expr,
};
use crate::plan::host::client::read;

impl CteBarrierHost for PgCteHost {
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let mut out = Vec::new();
        collect_and_clauses(quals.0, &mut out)?;
        Ok(out.into_iter().map(PgPtr).collect())
    }

    fn op_info(&mut self, expr: PgPtr) -> Result<BarrierOpInfo, SiftError> {
        let p = expr.0;
        let is_sa = node_tags(p).1 == NK_SAOP;
        let opno = fd_get(
            p,
            if is_sa {
                FD_SCALAR_ARR_OPNO
            } else {
                FD_OPER_NO
            },
        ) as u32;
        let args = fd_get(
            p,
            if is_sa {
                FD_SCALAR_ARR_ARGS
            } else {
                FD_OPER_ARGS
            },
        );
        if p_list_len(args) != 2 {
            return Ok(BarrierOpInfo::default());
        }
        let a0 = p_list_nth(args, 0);
        let a1 = p_list_nth(args, 1);
        let u0 = unwrap_relabel(a0);
        let u1 = unwrap_relabel(a1);
        let t0 = pred(71, a0, 0, 0)? as u32;
        let t1 = pred(71, a1, 0, 0)? as u32;
        let op_fl = cte::operator_flags(u64::from(opno), u64::from(t0))?;
        let u0_const = node_tags(u0).1 == NK_CONST;
        let u1_const = node_tags(u1).1 == NK_CONST;
        let u0_null = u0_const && read::const_isnull(u0) != 0;
        let u1_null = u1_const && read::const_isnull(u1) != 0;
        let (mut rhs_elem_valid, mut same_elem_type, mut rhs_array_nonempty) =
            (false, false, false);
        if u1_const && !u1_null && is_sa {
            let ci = pg::constant_value(u1 as *mut _, 2)?;
            let et = ci.value as u32;
            if et != 0 {
                rhs_elem_valid = true;
                same_elem_type = t0 == et;
                rhs_array_nonempty = ci.finite != 0;
            }
        }
        Ok(BarrierOpInfo {
            has_two_args: true,
            builtin_immutable: (op_fl & 1) != 0,
            hashjoinable: (op_fl & 2) != 0,
            mergejoinable: (op_fl & 4) != 0,
            use_or: is_sa && fd_get(p, FD_SCALAR_ARR_USEOR) != 0,
            same_arg_types: t0 == t1,
            same_elem_type,
            rhs_elem_valid,
            rhs_array_nonempty,
            a0_relabel_const: node_tags(a0).1 == NK_RELABEL && u0_const,
            a1_relabel_const: node_tags(a1).1 == NK_RELABEL && u1_const,
            u0_is_const: u0_const,
            u1_is_const: u1_const,
            u0_const_isnull: u0_null,
            u1_const_isnull: u1_null,
            u0: PgPtr(u0),
            u1: PgPtr(u1),
            raw0: PgPtr(a0),
            raw1: PgPtr(a1),
        })
    }

    fn expr_flags(&mut self, expr: PgPtr) -> Result<u32, SiftError> {
        let p = expr.0;
        let has_const = walk_expr(p, false, &mut |n| {
            Ok(if node_tags(n).1 == NK_CONST {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Recurse
            })
        })?;
        let mut f = 0u32;
        if pg_contain_volatile(expr)? {
            f |= 1 << 0;
        }
        if pred(0, p, 0, 0)? != 0 {
            f |= 1 << 1;
        }
        if pred(107, p, 0, 0)? != 0 {
            f |= 1 << 2;
        }
        if pred(23, p, 0, 0)? != 0 {
            f |= 1 << 3;
        }
        if planner_replaces(p)? {
            f |= 1 << 4;
        }
        if pred(108, p, 0, 0)? != 0 {
            f |= 1 << 5;
        }
        if has_const {
            f |= 1 << 6;
        }
        if pred(2, p, 0, 0)? != 0 {
            f |= 1 << 7;
        }
        Ok(f)
    }

    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = pred(103, expr.0, 0, 0)?;
        Ok(p_list_vec(lp).into_iter().map(PgPtr).collect())
    }

    fn quals_ec_safe_seen(
        &mut self,
        clause: PgPtr,
        flags: u8,
        seen: &mut Vec<PgPtr>,
    ) -> Result<bool, SiftError> {
        let raw: Vec<u64> = seen.iter().map(|p| p.0).collect();
        let in_l = p_ptrs_to_list(&raw)?;
        let (ok, new_l) = run_quals_ec_safe_seen_rs(clause.0, flags, in_l)?;
        *seen = p_list_vec(new_l).into_iter().map(PgPtr).collect();
        p_list_free(new_l);
        Ok(ok)
    }

    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, SiftError> {
        let (ok, new_l) = run_quals_ec_safe_seen_rs(quals.0, flags, 0)?;
        p_list_free(new_l);
        Ok(ok)
    }

    fn nulltest_info(&self, nt: PgPtr) -> (bool, PgPtr) {
        (
            fd_get(nt.0, FD_NTEST_ISROW) != 0,
            PgPtr(fd_get(nt.0, FD_NTEST_ARG)),
        )
    }

    fn unwrap_relabel(&self, n: PgPtr) -> PgPtr {
        PgPtr(unwrap_relabel(n.0))
    }

    fn cte_inlined(&mut self, cte: PgPtr) -> Result<bool, SiftError> {
        run_cte_inlined(self, cte)
    }

    fn fold_consts(&mut self, n: PgPtr) -> Result<Option<PgPtr>, SiftError> {
        let (ok, res) = run_fold_consts(self, n, 0, 0)?;
        Ok(ok.then_some(res))
    }

    fn relids_in_jointree(
        &mut self,
        n: PgPtr,
        include_joins: bool,
    ) -> Result<BTreeSet<u32>, SiftError> {
        let bms = pred(46, n.0, u64::from(include_joins), 0)?;
        Ok(self.bms_members(PgPtr(bms)).into_iter().collect())
    }

    fn remap_reader_expr(
        &mut self,
        clause: PgPtr,
        q: PgPtr,
        rti: u32,
    ) -> Result<Option<PgPtr>, SiftError> {
        Ok(remap_reader_expr(clause.0, q.0, rti, 0, false)?.map(PgPtr))
    }

    fn predicate_refuted(&mut self, mapped: PgPtr, filters: &[PgPtr]) -> Result<bool, SiftError> {
        let raw: Vec<u64> = filters.iter().map(|p| p.0).collect();
        let fl = p_ptrs_to_list(&raw)?;
        let res = pred(41, mapped.0, fl, 0)? != 0;
        p_list_free(fl);
        Ok(res)
    }

    fn pull_varnos(&mut self, quals: PgPtr) -> Result<BTreeSet<u32>, SiftError> {
        let bms = pred(104, quals.0, 0, 0)?;
        Ok(self.bms_members(PgPtr(bms)).into_iter().collect())
    }
}
