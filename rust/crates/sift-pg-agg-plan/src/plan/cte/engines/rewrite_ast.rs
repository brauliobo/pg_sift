use super::*;
use crate::plan::bridge::pt_bridge::{PlanRestHost, plan_bridge_dispatch};
use sift_planner::plan_rewrites::{
    ConstHead, JoinHead, NT_NOT, QueryHead, QueryTail, RteHead, TleHead, VarHead,
};
impl<F> sift_planner::plan_rewrites::PlanHost for PlanRestHost<F>
where
    F: Fn(u32, u64, u64, i32, &[u64], &[i32], &mut [u8]) -> Result<[u64; 4], SiftError>,
{
    type Error = SiftError;

    fn node_tag(&self, ptr: u64) -> Result<u64, Self::Error> {
        Ok(rewrite_tag(ptr, 0)?[0])
    }
    fn not_arg(&self, ptr: u64) -> Result<Option<u64>, Self::Error> {
        let r = rewrite_tag(ptr, 0)?;
        Ok((r[0] == NT_NOT).then_some(r[1]))
    }
    fn len_of(&self, list: u64) -> Result<usize, Self::Error> {
        Ok(p_list_len(list))
    }
    fn nth_ptr(&self, list: u64, idx: usize) -> Result<u64, Self::Error> {
        Ok(p_list_nth(list, idx))
    }
    fn nth_oid(&self, list: u64, idx: usize) -> Result<u32, Self::Error> {
        Ok(p_list_nth_oid(list, idx))
    }
    fn push_ptr(&self, list: u64, elem: u64) -> Result<u64, Self::Error> {
        p_lappend(list, elem)
    }
    fn drop_list(&self, list: u64) -> Result<(), Self::Error> {
        p_list_free(list);
        Ok(())
    }
    fn bms_member(&self, bms: u64, member: i32) -> Result<bool, Self::Error> {
        Ok(p_bms_member(bms, member))
    }
    fn bms_count(&self, bms: u64) -> Result<usize, Self::Error> {
        Ok(pred(93, bms, 0, 0)? as usize)
    }
    fn drop_bms(&self, bms: u64) -> Result<(), Self::Error> {
        p_bms_free(bms);
        Ok(())
    }
    fn query_head(&self, q: u64) -> Result<QueryHead, Self::Error> {
        if q == 0 {
            return Ok(QueryHead::default());
        }
        Ok(QueryHead {
            flags: pack_qflags_rs(q),
            rtable: read::query_rtable(q),
            jointree: fd_get(q, FD_Q_JOINTREE),
            tlist: read::query_target_list(q),
        })
    }
    fn query_tail(&self, q: u64) -> Result<QueryTail, Self::Error> {
        Ok(QueryTail {
            setops: read::query_set_operations(q),
            ctes: read::query_cte_list(q),
            having: read::query_having_qual(q),
            sort: read::query_sort_clause(q),
        })
    }
    fn rte_head(&self, rte: u64) -> Result<RteHead, Self::Error> {
        let r = rewrite_rte(rte)?;
        Ok(RteHead {
            kind: (r[0] & 0xF) as u8,
            flags: r[0] as u16,
            payload: r[1],
            ctelevelsup: r[2] as u32,
        })
    }
    fn ref_rtindex(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(fd_get(node, FD_RTR_RTI) as u32)
    }
    fn jointree_from_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        Ok((fd_get(node, FD_FROM_LIST), fd_get(node, FD_FROM_QUALS)))
    }
    fn join_head(&self, node: u64) -> Result<JoinHead, Self::Error> {
        let r = rewrite_join(node)?;
        Ok(JoinHead {
            kind: r[0] as u8,
            larg: r[1],
            rarg: r[2],
            quals: r[3],
        })
    }
    fn tle_head(&self, node: u64) -> Result<TleHead, Self::Error> {
        Ok(TleHead {
            expr: read::tle_expr(node),
            resno: read::tle_resno(node) as i16,
            resjunk: read::tle_resjunk(node) != 0,
            sortgroupref: fd_get(node, FD_TE_SGREF) as u32,
        })
    }
    fn var_head(&self, node: u64) -> Result<VarHead, Self::Error> {
        Ok(VarHead {
            varno: read::var_no(node) as u32,
            attno: read::var_attno(node) as i16,
            levelsup: read::var_levelsup(node) as u32,
            nullingrels: read::var_nulling(node),
        })
    }
    fn const_head(&self, node: u64) -> Result<ConstHead, Self::Error> {
        let r = rewrite_const(node)?;
        Ok(ConstHead {
            is_null: r[0] != 0,
            typid: r[1] as u32,
            datum: r[2],
            is_true: r[3] != 0,
        })
    }
    fn op_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_operator(node)
    }
    fn nulltest_fields(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        let nt = fd_get(node, FD_NTEST_TYPE);
        Ok((
            fd_get(node, FD_NTEST_ARG),
            u64::from(nt == PG_NTEST_IS_NOT_NULL)
                | (u64::from(nt == PG_NTEST_IS_NULL) << 1)
                | (u64::from(fd_get(node, FD_NTEST_ISROW) != 0) << 2),
        ))
    }
    fn func_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_function(node)
    }
    fn nodes_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(pred(101, a, b, 0)? != 0)
    }
    fn is_volatile(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && pred(106, node, 0, 0)? != 0)
    }
    fn may_raise(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && pred(108, node, 0, 0)? != 0)
    }
    fn has_sublink(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && pred(111, node, 0, 0)? != 0)
    }
    fn is_nonstrict(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && pred(112, node, 0, 0)? != 0)
    }
    fn pull_varnos(&self, node: u64) -> Result<u64, Self::Error> {
        pred(104, node, 0, 0)
    }
    fn ands_implicit(&self, node: u64) -> Result<u64, Self::Error> {
        pred(102, node, 0, 0)
    }
    fn join_index(&self, node: u64) -> Result<u32, Self::Error> {
        Ok(fd_get(node, FD_JOIN_RTI) as u32)
    }
    fn cte_matches(&self, cte: u64, rte: u64) -> Result<bool, Self::Error> {
        Ok(cstr_u64(fd_get(cte, FD_CTE_NAME)) == cstr_u64(fd_get(rte, FD_RTE_CTENAME)))
    }
    fn cte_query(&self, cte: u64) -> Result<u64, Self::Error> {
        Ok(fd_get(cte, FD_CTE_QUERY))
    }
    fn set_children(&self, node: u64) -> Result<(u64, u64), Self::Error> {
        Ok((
            fd_get(node, FD_SET_COMBINE_LARG),
            fd_get(node, FD_SET_COMBINE_RARG),
        ))
    }
    fn contains_var(&self, node: u64) -> Result<bool, Self::Error> {
        Ok(node != 0 && pred(109, node, 0, 0)? != 0)
    }
    fn next_member(&self, bms: u64, member: i32) -> Result<i32, Self::Error> {
        Ok(pred(89, bms, member as u64, 0)? as i32)
    }
    fn target_entry(&self, list: u64, attno: i16) -> Result<u64, Self::Error> {
        pred(105, list, attno as u64, 0)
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
