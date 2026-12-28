#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::leaf::{
    FD_NTEST_ARG, FD_NTEST_ISROW, FD_OPER_ARGS, FD_OPER_NO, FD_SCALAR_ARR_ARGS, FD_SCALAR_ARR_OPNO,
    FD_SCALAR_ARR_USEOR, NK_CONST, NK_RELABEL, NK_SAOP, fd_get, node_tags, p_list_free, p_list_len,
    p_list_nth, p_list_vec,
};
use crate::plan::cte::left::run_quals_ec_safe_seen_rs;
use crate::plan::cte::tree::{
    WalkCtrl, collect_and_clauses, planner_replaces, remap_reader_expr, unwrap_relabel, walk_expr,
};
use crate::plan::host::client;
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_plan_ir::cte::barrier_driver::{BarrierOpInfo, CteBarrierHost};
use sift_plan_ir::cte::fold_driver::run_fold_consts;
use sift_plan_ir::cte::read_eval_driver::run_cte_inlined;
use sift_plan_ir::pg_ast::{PgAstRead, PgPtr};
use std::collections::BTreeSet;
impl CteBarrierHost for PgCteHost {
    fn and_clauses(&mut self, quals: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let mut out = Vec::new();
        collect_and_clauses(quals.raw.cast(), &mut out)?;
        Ok(out.into_iter().map(pg_ptr).collect())
    }
    fn op_info(&mut self, expr: PgPtr) -> Result<BarrierOpInfo, SiftError> {
        let p = expr.raw.cast::<c_void>();
        let is_sa = node_tags(p.cast()).1 == NK_SAOP;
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
        ) as usize as *mut sift_abi::PgNode;
        if p_list_len(args) != 2 {
            return Ok(BarrierOpInfo::default());
        }
        let a0 = p_list_nth(args, 0);
        let a1 = p_list_nth(args, 1);
        let u0 = unwrap_relabel(a0.cast());
        let u1 = unwrap_relabel(a1.cast());
        let t0 = expressions::expression_info(PgPtr::new(a0))?[0] as u32;
        let t1 = expressions::expression_info(PgPtr::new(a1))?[0] as u32;
        let op_fl = cte::operator_flags(u64::from(opno), u64::from(t0))?;
        let u0_const = node_tags(u0.cast()).1 == NK_CONST;
        let u1_const = node_tags(u1.cast()).1 == NK_CONST;
        let u0_null = u0_const && read::const_isnull(u0) != 0;
        let u1_null = u1_const && read::const_isnull(u1) != 0;
        let (mut rhs_elem_valid, mut same_elem_type, mut rhs_array_nonempty) =
            (false, false, false);
        if u1_const && !u1_null && is_sa {
            let ci = pg::constant_value(u1.cast::<c_void>().cast(), 2)?;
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
            a0_relabel_const: node_tags(a0.cast()).1 == NK_RELABEL && u0_const,
            a1_relabel_const: node_tags(a1.cast()).1 == NK_RELABEL && u1_const,
            u0_is_const: u0_const,
            u1_is_const: u1_const,
            u0_const_isnull: u0_null,
            u1_const_isnull: u1_null,
            u0: PgPtr::new(u0),
            u1: PgPtr::new(u1),
            raw0: PgPtr::new(a0),
            raw1: PgPtr::new(a1),
        })
    }
    fn expr_flags(&mut self, expr: PgPtr) -> Result<u32, SiftError> {
        let p = expr.raw;
        let has_const = walk_expr((p) as usize as u64, false, &mut |n| {
            Ok(
                if node_tags(n as usize as *mut sift_abi::PgNode).1 == NK_CONST {
                    WalkCtrl::Stop
                } else {
                    WalkCtrl::Recurse
                },
            )
        })?;
        let mut f = 0u32;
        if pg_contain_volatile(expr)? {
            f |= 1 << 0;
        }
        if expressions::has_subplans(PgPtr::new(p))? != 0 {
            f |= 1 << 1;
        }
        if checks::outer_refs(PgPtr::new(p), 0)? != 0 {
            f |= 1 << 2;
        }
        if checks::has_param(PgPtr::new(p))? != 0 {
            f |= 1 << 3;
        }
        if planner_replaces(p.cast())? {
            f |= 1 << 4;
        }
        if checks::may_raise(PgPtr::new(p))? != 0 {
            f |= 1 << 5;
        }
        if has_const {
            f |= 1 << 6;
        }
        if expressions::aggs_at_level(PgPtr::new(p), 0)? != 0 {
            f |= 1 << 7;
        }
        Ok(f)
    }
    fn pull_vars(&mut self, expr: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let lp = expressions::pull_vars(expr)?.raw.cast::<c_void>();
        Ok(p_list_vec(lp.cast()).into_iter().map(pg_ptr).collect())
    }
    fn quals_ec_safe_seen(
        &mut self,
        clause: PgPtr,
        flags: u8,
        seen: &mut Vec<PgPtr>,
    ) -> Result<bool, SiftError> {
        let in_l = pg_list_from(seen.iter().copied())?.raw.cast::<c_void>();
        let (ok, new_l) = run_quals_ec_safe_seen_rs(clause.raw.cast(), flags, in_l.cast())?;
        *seen = p_list_vec(new_l as usize as *mut sift_abi::PgNode)
            .into_iter()
            .map(pg_ptr)
            .collect();
        p_list_free(new_l as usize as *mut sift_abi::PgNode);
        Ok(ok)
    }
    fn quals_ec_safe(&mut self, quals: PgPtr, flags: u8) -> Result<bool, SiftError> {
        let (ok, new_l) = run_quals_ec_safe_seen_rs(quals.raw.cast(), flags, ptr::null_mut())?;
        p_list_free(new_l as usize as *mut sift_abi::PgNode);
        Ok(ok)
    }
    fn nulltest_info(&self, nt: PgPtr) -> (bool, PgPtr) {
        (
            client::fd_get(nt.raw.cast(), FD_NTEST_ISROW) != 0,
            super::leaf::child(nt, FD_NTEST_ARG),
        )
    }
    fn unwrap_relabel(&self, n: PgPtr) -> PgPtr {
        PgPtr::new(unwrap_relabel(n.raw.cast()))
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
        let bms = expressions::jointree_relids(n, u64::from(include_joins))?.raw;
        Ok(self.bms_members(PgPtr::new(bms)).into_iter().collect())
    }
    fn remap_reader_expr(
        &mut self,
        clause: PgPtr,
        q: PgPtr,
        rti: u32,
    ) -> Result<Option<PgPtr>, SiftError> {
        Ok(
            remap_reader_expr(clause.raw.cast(), q.raw.cast(), rti, 0, false)?
                .map(|p| PgPtr::new(p.cast())),
        )
    }
    fn predicate_refuted(&mut self, mapped: PgPtr, filters: &[PgPtr]) -> Result<bool, SiftError> {
        let fl = pg_list_from(filters.iter().copied())?.raw;
        let res = expressions::refuted(mapped, PgPtr::new(fl))? != 0;
        p_list_free(fl.cast());
        Ok(res)
    }
    fn pull_varnos(&mut self, quals: PgPtr) -> Result<BTreeSet<u32>, SiftError> {
        let bms = expressions::varnos(quals)?.raw;
        Ok(self.bms_members(PgPtr::new(bms)).into_iter().collect())
    }
}
