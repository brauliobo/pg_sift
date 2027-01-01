#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::pg_list_from;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_contain_volatile};
use crate::plan::cte::fold::fold_expression;
use crate::plan::cte::leaf::{
    FD_NTEST_ARG, FD_NTEST_ISROW, FD_OPER_ARGS, FD_OPER_NO, FD_SCALAR_ARR_ARGS, FD_SCALAR_ARR_OPNO,
    FD_SCALAR_ARR_USEOR, NK_CONST, NK_RELABEL, NK_SAOP, fd_get, fd_ptr, node_tags, p_list_free, p_list_len, p_list_nth,
    p_list_vec,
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
use sift_host::SiftError;
use sift_plan_ir::cte::barrier_driver::{BarrierOpInfo, CteBarrierHost};

use sift_plan_ir::pg_ast::PgAstRead;
use std::collections::BTreeSet;
impl<'pg> CteBarrierHost for PgCteHost<'pg> {
    fn and_clauses(&mut self, quals: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let mut out = Vec::new();
        collect_and_clauses(quals, &mut out)?;
        Ok(out)
    }
    fn op_info(&mut self, expr: NodeOpt<'pg>) -> Result<BarrierOpInfo<NodeOpt<'pg>>, SiftError> {
        let p = expr.node();
        let is_sa = node_tags(p).1 == NK_SAOP;
        let opno = fd_get(p, if is_sa { FD_SCALAR_ARR_OPNO } else { FD_OPER_NO }) as u32;
        let args = fd_ptr(p, if is_sa { FD_SCALAR_ARR_ARGS } else { FD_OPER_ARGS });
        if p_list_len(args) != 2 {
            return Ok(BarrierOpInfo::default());
        }
        let a0 = p_list_nth(args, 0);
        let a1 = p_list_nth(args, 1);
        let u0 = unwrap_relabel(a0.cast());
        let u1 = unwrap_relabel(a1.cast());
        let t0 = expressions::expression_info(unsafe { borrow_node(a0) })?[0] as u32;
        let t1 = expressions::expression_info(unsafe { borrow_node(a1) })?[0] as u32;
        let op_fl = cte::operator_flags(u64::from(opno), u64::from(t0))?;
        let u0_const = node_tags(u0.cast()).1 == NK_CONST;
        let u1_const = node_tags(u1.cast()).1 == NK_CONST;
        let u0_null = u0_const && read::const_isnull(u0) != 0;
        let u1_null = u1_const && read::const_isnull(u1) != 0;
        let (mut rhs_elem_valid, mut same_elem_type, mut rhs_array_nonempty) = (false, false, false);
        if u1_const && !u1_null && is_sa {
            let ci = pg::constant_value(u1.cast(), 2)?;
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
            u0: unsafe { borrow_node(u0) },
            u1: unsafe { borrow_node(u1) },
            raw0: unsafe { borrow_node(a0) },
            raw1: unsafe { borrow_node(a1) },
        })
    }
    fn expr_flags(&mut self, expr: NodeOpt<'pg>) -> Result<u32, SiftError> {
        let p = expr.node();
        let has_const = walk_expr(p, false, &mut |n| {
            Ok(if node_tags(n).1 == NK_CONST { WalkCtrl::Stop } else { WalkCtrl::Recurse })
        })?;
        let mut f = 0u32;
        if pg_contain_volatile(expr)? {
            f |= 1 << 0;
        }
        if expressions::has_subplans(expr)? != 0 {
            f |= 1 << 1;
        }
        if checks::outer_refs(expr, 0)? != 0 {
            f |= 1 << 2;
        }
        if checks::has_param(expr)? != 0 {
            f |= 1 << 3;
        }
        if planner_replaces(p.cast())? {
            f |= 1 << 4;
        }
        if checks::may_raise(expr)? != 0 {
            f |= 1 << 5;
        }
        if has_const {
            f |= 1 << 6;
        }
        if expressions::aggs_at_level(expr, 0)? != 0 {
            f |= 1 << 7;
        }
        Ok(f)
    }
    fn quals_ec_safe_seen(
        &mut self,
        clause: NodeOpt<'pg>,
        flags: u8,
        seen: &mut Vec<NodeOpt<'pg>>,
    ) -> Result<bool, SiftError> {
        let in_l = pg_list_from(seen.iter().copied())?.node();
        let (ok, new_l) = run_quals_ec_safe_seen_rs(clause, flags, unsafe { borrow_node(in_l) })?;
        let new_ptr = crate::pg::node_ptr(new_l);
        *seen = p_list_vec(unsafe { borrow_node(new_ptr) });
        p_list_free(new_ptr);
        Ok(ok)
    }
    fn quals_ec_safe(&mut self, quals: NodeOpt<'pg>, flags: u8) -> Result<bool, SiftError> {
        let (ok, new_l) = run_quals_ec_safe_seen_rs(quals, flags, None)?;
        p_list_free(crate::pg::node_ptr(new_l));
        Ok(ok)
    }
    fn fold_consts(&mut self, n: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let (ok, res) = fold_expression(n, 0, 0)?;
        Ok(ok.then_some(res))
    }
    fn relids_in_jointree(&mut self, n: NodeOpt<'pg>, include_joins: bool) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::jointree_relids(n, u64::from(include_joins))?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }
    fn predicate_refuted(&mut self, mapped: NodeOpt<'pg>, filters: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let fl = pg_list_from(filters.iter().copied())?.node();
        let res = expressions::refuted(mapped, unsafe { borrow_node(fl) })? != 0;
        p_list_free(fl.cast());
        Ok(res)
    }
    fn pull_varnos(&mut self, quals: NodeOpt<'pg>) -> Result<BTreeSet<u32>, SiftError> {
        let bms_node = expressions::varnos(quals)?;

        Ok(self.bms_members(bms_node).into_iter().collect())
    }
    fn nulltest_info(&self, nt: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>) {
        (client::fd_get(nt.cast(), FD_NTEST_ISROW) != 0, super::leaf::child(nt, FD_NTEST_ARG))
    }
    fn unwrap_relabel(&self, n: NodeOpt<'pg>) -> NodeOpt<'pg> {
        unsafe { borrow_node(unwrap_relabel(n.cast())) }
    }
    fn remap_reader_expr(
        &mut self,
        clause: NodeOpt<'pg>,
        q: NodeOpt<'pg>,
        rti: u32,
    ) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        remap_reader_expr(clause, q, rti, 0, false)
    }
}
