use super::*;
use crate::pg::{borrow_node, node_ptr};
use crate::plan::fields::required;

use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pt::{PlanRestHost, plan_bridge_dispatch};
use sift_pg_base::pg::{borrow::PgRef, nodes::PgNodeType};
use sift_pg_sys::pg as sys;

use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use sift_planner::plan_rewrites::{ConstHead, JoinHead, NT_NOT, QueryHead, QueryTail, RteHead, TleHead, VarHead};
fn word(node: NodeOpt<'_>) -> u64 {
    u64_p(node.as_ptr())
}
fn tag_of_word<'pg>(node: u64) -> Result<NodeInfo<NodeOpt<'pg>>, SiftError> {
    // SAFETY: the rewrite engine passes back a node it read from this query, or null.
    rewrite_tag(pg_ptr(node), false)
}
impl PlanRestHost<'_> {
    fn owner<T: PgNodeType>(&self, handle: u64) -> Result<PgRef<'_, T>, SiftError> {
        required(pg_ptr(handle))
    }

    fn test_node(
        &self,
        handle: u64,
        test: impl FnOnce(NodeOpt<'_>) -> Result<u64, SiftError>,
    ) -> Result<bool, SiftError> {
        Ok(handle != 0 && test(pg_ptr(handle))? != 0)
    }

    fn read_node<'a, T>(&'a self, handle: u64, read: impl FnOnce(NodeOpt<'a>) -> T) -> T {
        read(pg_ptr(handle))
    }
}

impl sift_planner::plan_rewrites::PlanHost for PlanRestHost<'_> {
    type Error = SiftError;
    fn not_arg(&self, ptr: u64) -> Result<Option<u64>, Self::Error> {
        let r = tag_of_word(ptr)?.map(word);
        Ok((r.tag == NT_NOT).then_some(r.node))
    }
    fn query_head(&self, q: u64) -> Result<QueryHead, Self::Error> {
        let h = self.read_node(q, super::query_head);
        Ok(QueryHead { flags: h.flags, rtable: word(h.rtable), jointree: word(h.jointree), tlist: word(h.tlist) })
    }
    fn query_tail(&self, q: u64) -> Result<QueryTail, Self::Error> {
        let h = self.read_node(q, super::query_tail);
        Ok(QueryTail { setops: word(h.setops), ctes: word(h.ctes), having: word(h.having), sort: word(h.sort) })
    }
    fn rte_head(&self, rte: u64) -> Result<RteHead, Self::Error> {
        Ok(self.read_node(rte, rewrite_rte).map(word))
    }
    fn jointree_from_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let from = self.owner::<sys::FromExpr>(node)?;
        Ok((word(list_node(from.fromlist())), word(opt_abi(from.quals()))))
    }
    fn join_head(&self, node: u64) -> Result<JoinHead, Self::Error> {
        Ok(self.read_node(node, rewrite_join).map(word))
    }
    fn const_head(&self, node: u64) -> Result<ConstHead, Self::Error> {
        Ok(self.read_node(node, rewrite_const))
    }
    fn nulltest_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let test = self.owner::<sys::NullTest>(node)?;
        let nt = u64::from(test.nulltesttype().0);
        Ok((
            word(opt_abi(test.arg())),
            u64::from(nt == PG_NTEST_IS_NOT_NULL)
                | (u64::from(nt == PG_NTEST_IS_NULL) << 1)
                | (u64::from(test.argisrow()) << 2),
        ))
    }
    fn node_tag(&self, ptr: u64) -> Result<u64, Self::Error> {
        Ok(tag_of_word(ptr)?.tag)
    }
    fn len_of(&self, list: u64) -> Result<usize, Self::Error> {
        Ok(p_list_len(unsafe { borrow_node(node_ptr(list)) }))
    }
    fn nth_ptr(&self, list: u64, idx: usize) -> Result<u64, Self::Error> {
        Ok(u64_p(p_list_nth(unsafe { borrow_node(node_ptr(list)) }, idx).as_ptr()))
    }
    fn nth_oid(&self, list: u64, idx: usize) -> Result<u32, Self::Error> {
        Ok(p_list_nth_oid(unsafe { borrow_node(node_ptr(list)) }, idx))
    }
    fn push_ptr(&self, list: u64, elem: u64) -> Result<u64, Self::Error> {
        p_lappend(unsafe { borrow_node(node_ptr(list)) }, unsafe { borrow_node(node_ptr(elem)) })
            .map(PgRefOpt::as_ptr)
            .map(|p| u64_p(p))
    }
    fn bms_member(&self, bms: u64, member: i32) -> Result<bool, Self::Error> {
        Ok(p_bms_member(unsafe { borrow_node(node_ptr(bms)) }, member))
    }
    fn bms_count(&self, bms: u64) -> Result<usize, Self::Error> {
        Ok(expressions::bitmap_count(pg_ptr(bms))? as usize)
    }
    fn ref_rtindex(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(self.owner::<sys::RangeTblRef>(node)?.rtindex() as u32)
    }
    fn tle_head(&self, node: u64) -> Result<TleHead, Self::Error> {
        let t = self.owner::<sys::TargetEntry>(node)?;
        Ok(TleHead {
            expr: word(opt_abi(t.expr())),
            resno: t.resno(),
            resjunk: t.resjunk(),
            sortgroupref: t.ressortgroupref(),
        })
    }
    fn var_head(&self, node: u64) -> Result<VarHead, Self::Error> {
        let v = self.owner::<sys::Var>(node)?;
        Ok(VarHead {
            varno: v.varno() as u32,
            attno: v.varattno(),
            levelsup: v.varlevelsup(),
            nullingrels: word(set_node(v.varnullingrels())),
        })
    }
    fn op_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        let r = self.read_node(node, rewrite_operator)?.map(word);
        Ok([r.args, u64::from(r.opno), u64::from(r.builtin), u64::from(r.hashjoin)])
    }
    fn func_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        let r = self.read_node(node, rewrite_function)?.map(word);
        Ok([r.args, u64::from(r.funcid), u64::from(r.retset), u64::from(r.jsonb_srf)])
    }
    fn nodes_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(expressions::equal(pg_ptr(a), pg_ptr(b))? != 0)
    }
    fn is_volatile(&self, node: u64) -> Result<bool, Self::Error> {
        self.test_node(node, expressions::volatile)
    }
    fn may_raise(&self, node: u64) -> Result<bool, Self::Error> {
        self.test_node(node, checks::may_raise)
    }
    fn has_sublink(&self, node: u64) -> Result<bool, Self::Error> {
        self.test_node(node, expressions::has_sublink)
    }
    fn is_nonstrict(&self, node: u64) -> Result<bool, Self::Error> {
        self.test_node(node, checks::nonstrict)
    }
    fn pull_varnos(&self, node: u64) -> Result<u64, Self::Error> {
        expressions::varnos(pg_ptr(node)).map(word)
    }
    fn ands_implicit(&self, node: u64) -> Result<u64, Self::Error> {
        expressions::implicit_ands(pg_ptr(node)).map(|list| word(list_node(list)))
    }
    fn join_index(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(self.owner::<sys::JoinExpr>(node)?.rtindex() as u32)
    }
    fn cte_matches(&self, cte: u64, rte: u64) -> Result<bool, Self::Error> {
        let cte = self.owner::<sys::CommonTableExpr>(cte)?;
        let rte = self.owner::<sys::RangeTblEntry>(rte)?;
        Ok(cte.ctename() == rte.ctename())
    }
    fn cte_query(&self, cte: u64) -> Result<u64, Self::Error> {
        Ok(word(opt_abi(self.owner::<sys::CommonTableExpr>(cte)?.ctequery())))
    }
    fn set_children(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let op = self.owner::<sys::SetOperationStmt>(node)?;
        Ok((word(opt_abi(op.larg())), word(opt_abi(op.rarg()))))
    }
    fn contains_var(&self, node: u64) -> Result<bool, Self::Error> {
        self.test_node(node, expressions::has_vars)
    }
    fn next_member(&self, bms: u64, member: i32) -> Result<i32, Self::Error> {
        Ok(expressions::bitmap_next(pg_ptr(bms), member))
    }
    fn target_entry(&self, list: u64, attno: i16) -> Result<u64, Self::Error> {
        expressions::target_by_resno(pg_ptr(list), attno as u64).map(word)
    }
    fn drop_list(&self, list: u64) -> Result<(), Self::Error> {
        {
            p_list_free(unsafe { borrow_node(node_ptr(list)) });
            Ok(())
        }
    }
    fn drop_bms(&self, bms: u64) -> Result<(), Self::Error> {
        {
            p_bms_free(unsafe { borrow_node(node_ptr(bms)) });
            Ok(())
        }
    }
    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        plan_bridge_dispatch(op, a, b, c, in_u64, in_i32, io_u8)
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        (self.ext_fn)(op, a, b, c, in_u64, in_i32, io_u8)
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
