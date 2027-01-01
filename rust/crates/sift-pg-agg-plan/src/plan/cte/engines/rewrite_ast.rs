use super::*;
use crate::pg::borrow_node;
use crate::pg::planner_node;
use crate::plan::bridge::ir::{pg_ptr, ptr_u};
use crate::plan::bridge::pt::{PlanRestHost, plan_bridge_dispatch};
use crate::plan::cte::leaf::{FD_TE_SGREF, fd_ptr};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{client, fields};
use crate::plan::join::pg::u64_p;
use sift_planner::plan_rewrites::{ConstHead, JoinHead, NT_NOT, QueryHead, QueryTail, RteHead, TleHead, VarHead};
fn word(node: NodeOpt<'_>) -> u64 {
    u64_p(node.as_ptr())
}
fn tag_of_word<'pg>(node: u64) -> Result<NodeInfo<NodeOpt<'pg>>, SiftError> {
    // SAFETY: the rewrite engine passes back a node it read from this query, or null.
    rewrite_tag(unsafe { borrow_node(crate::pg::node_ptr(node)) }, false)
}
impl sift_planner::plan_rewrites::PlanHost for PlanRestHost<'_> {
    type Error = SiftError;
    fn not_arg(&self, ptr: u64) -> Result<Option<u64>, Self::Error> {
        let r = tag_of_word(ptr)?.map(word);
        Ok((r.tag == NT_NOT).then_some(r.node))
    }
    fn query_head(&self, q: u64) -> Result<QueryHead, Self::Error> {
        if q == 0 {
            return Ok(QueryHead::default());
        }
        let qp = crate::pg::u64_ptr::<c_void>(q);
        Ok(QueryHead {
            flags: pack_qflags_rs(unsafe { borrow_node(qp) }),
            rtable: u64_p(read::query_rtable(planner_node(&qp.cast()))),
            jointree: u64_p(read::query_jointree(planner_node(&qp.cast()))),
            tlist: u64_p(read::query_target_list(planner_node(&qp.cast()))),
        })
    }
    fn query_tail(&self, q: u64) -> Result<QueryTail, Self::Error> {
        let qp = crate::pg::u64_const::<c_void>(q);
        Ok(QueryTail {
            setops: u64_p(read::query_set_operations(planner_node(&qp.cast_mut().cast()))),
            ctes: u64_p(read::query_cte_list(planner_node(&qp.cast_mut().cast()))),
            having: u64_p(read::query_having_qual(planner_node(&qp.cast_mut().cast()))),
            sort: u64_p(read::query_sort_clause(planner_node(&qp.cast_mut().cast()))),
        })
    }
    fn rte_head(&self, rte: u64) -> Result<RteHead, Self::Error> {
        Ok(rewrite_rte(unsafe { borrow_node(crate::pg::node_ptr(rte)) }).map(word))
    }
    fn jointree_from_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let fp = crate::pg::u64_const::<c_void>(node);
        Ok((
            u64_p(read::from_list(planner_node(&fp.cast_mut().cast()))),
            u64_p(read::from_quals(planner_node(&fp.cast_mut().cast()))),
        ))
    }
    fn join_head(&self, node: u64) -> Result<JoinHead, Self::Error> {
        Ok(rewrite_join(unsafe { borrow_node(crate::pg::node_ptr(node)) }).map(word))
    }
    fn const_head(&self, node: u64) -> Result<ConstHead, Self::Error> {
        Ok(rewrite_const(unsafe { borrow_node(crate::pg::node_ptr(node)) }))
    }
    fn nulltest_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let nt = fd_get(crate::pg::node_ptr(node), FD_NTEST_TYPE);
        Ok((
            fd_get(crate::pg::node_ptr(node), FD_NTEST_ARG),
            u64::from(nt == PG_NTEST_IS_NOT_NULL)
                | (u64::from(nt == PG_NTEST_IS_NULL) << 1)
                | (u64::from(fd_get(crate::pg::node_ptr(node), FD_NTEST_ISROW) != 0) << 2),
        ))
    }
    fn node_tag(&self, ptr: u64) -> Result<u64, Self::Error> {
        Ok(tag_of_word(ptr)?.tag)
    }
    fn len_of(&self, list: u64) -> Result<usize, Self::Error> {
        Ok(p_list_len(crate::pg::node_ptr(list)))
    }
    fn nth_ptr(&self, list: u64, idx: usize) -> Result<u64, Self::Error> {
        Ok(u64_p(p_list_nth(crate::pg::node_ptr(list), idx)))
    }
    fn nth_oid(&self, list: u64, idx: usize) -> Result<u32, Self::Error> {
        Ok(p_list_nth_oid(crate::pg::node_ptr(list), idx))
    }
    fn push_ptr(&self, list: u64, elem: u64) -> Result<u64, Self::Error> {
        p_lappend(crate::pg::node_ptr(list), crate::pg::node_ptr(elem)).map(|p| u64_p(p))
    }
    fn bms_member(&self, bms: u64, member: i32) -> Result<bool, Self::Error> {
        Ok(p_bms_member(crate::pg::node_ptr(bms), member))
    }
    fn bms_count(&self, bms: u64) -> Result<usize, Self::Error> {
        Ok(expressions::bitmap_count(pg_ptr(bms))? as usize)
    }
    fn ref_rtindex(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(read::range_index(planner_node(&crate::pg::u64_const::<c_void>(node).cast_mut().cast())) as u32)
    }
    fn tle_head(&self, node: u64) -> Result<TleHead, Self::Error> {
        Ok(TleHead {
            expr: client::fd_get(crate::pg::node_ptr(node), fields::FD_TARGETENTRY_EXPR),
            resno: read::tle_resno(planner_node(&crate::pg::node_ptr(node))) as i16,
            resjunk: read::tle_resjunk(planner_node(&crate::pg::node_ptr(node))) != 0,
            sortgroupref: fd_get(crate::pg::node_ptr(node), FD_TE_SGREF) as u32,
        })
    }
    fn var_head(&self, node: u64) -> Result<VarHead, Self::Error> {
        Ok(VarHead {
            varno: read::var_no(crate::pg::node_ptr(node)) as u32,
            attno: read::var_attno(crate::pg::node_ptr(node)) as i16,
            levelsup: read::var_levelsup(crate::pg::node_ptr(node)) as u32,
            nullingrels: client::fd_get(crate::pg::node_ptr(node), fields::FD_VAR_VARNULLINGRELS),
        })
    }
    fn op_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        let r = rewrite_operator(unsafe { borrow_node(crate::pg::node_ptr(node)) })?.map(word);
        Ok([r.args, u64::from(r.opno), u64::from(r.builtin), u64::from(r.hashjoin)])
    }
    fn func_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        let r = rewrite_function(unsafe { borrow_node(crate::pg::node_ptr(node)) })?.map(word);
        Ok([r.args, u64::from(r.funcid), u64::from(r.retset), u64::from(r.jsonb_srf)])
    }
    fn nodes_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(expressions::equal(pg_ptr(a), pg_ptr(b))? != 0)
    }
    fn is_volatile(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && expressions::volatile(pg_ptr(node))? != 0)
    }
    fn may_raise(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && checks::may_raise(pg_ptr(node))? != 0)
    }
    fn has_sublink(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && expressions::has_sublink(pg_ptr(node))? != 0)
    }
    fn is_nonstrict(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && checks::nonstrict(pg_ptr(node))? != 0)
    }
    fn pull_varnos(&self, node: u64) -> Result<u64, Self::Error> {
        expressions::varnos(pg_ptr(node)).map(ptr_u)
    }
    fn ands_implicit(&self, node: u64) -> Result<u64, Self::Error> {
        expressions::implicit_ands(pg_ptr(node)).map(|list| crate::pg::p2u(list.as_ptr()))
    }
    fn join_index(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(fd_get(crate::pg::node_ptr(node), FD_JOIN_RTI) as u32)
    }
    fn cte_matches(&self, cte: u64, rte: u64) -> Result<bool, Self::Error> {
        // SAFETY: `FD_CTE_NAME` and `FD_RTE_CTENAME` are null or live NUL-terminated CTE names.
        let (a_r, b_r) = unsafe {
            (
                sift_pg_base::pg::borrow::PgRef::from_raw(fd_ptr(crate::pg::node_ptr(cte), FD_CTE_NAME).cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(fd_ptr(crate::pg::node_ptr(rte), FD_RTE_CTENAME).cast()),
            )
        };
        Ok(crate::plan::cte::leaf::cstr_eq_ref(a_r, b_r))
    }
    fn cte_query(&self, cte: u64) -> Result<u64, Self::Error> {
        Ok(fd_get(crate::pg::node_ptr(cte), FD_CTE_QUERY))
    }
    fn set_children(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        Ok((
            fd_get(crate::pg::node_ptr(node), FD_SET_COMBINE_LARG),
            fd_get(crate::pg::node_ptr(node), FD_SET_COMBINE_RARG),
        ))
    }
    fn contains_var(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && expressions::has_vars(pg_ptr(node))? != 0)
    }
    fn next_member(&self, bms: u64, member: i32) -> Result<i32, Self::Error> {
        Ok(expressions::bitmap_next(pg_ptr(bms), member))
    }
    fn target_entry(&self, list: u64, attno: i16) -> Result<u64, Self::Error> {
        expressions::target_by_resno(pg_ptr(list), attno as u64).map(ptr_u)
    }
    fn drop_list(&self, list: u64) -> Result<(), Self::Error> {
        {
            p_list_free(crate::pg::node_ptr(list));
            Ok(())
        }
    }
    fn drop_bms(&self, bms: u64) -> Result<(), Self::Error> {
        {
            p_bms_free(crate::pg::node_ptr(bms));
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
