use super::*;
use crate::plan::bridge::ir::{pg_ptr, ptr_u};
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::host::client;
use crate::plan::host::cte::expressions;
use crate::plan::host::fields;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use sift_abi::PgNode;
use sift_vec::cte_plan::pg;
impl pg::CteRead for PgCteHost {
    type Error = SiftError;
    fn query_head(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        let qp = q as usize as *mut c_void;
        Ok([
            pack_qflags_rs(qp.cast()),
            u64_p(read::query_rtable(qp)),
            u64_p(read::query_jointree(qp)),
            u64_p(read::query_target_list(qp)),
        ])
    }
    fn query_tail(&self, q: u64) -> Result<[u64; 4], Self::Error> {
        let qp = q as usize as *const c_void;
        Ok([
            u64_p(read::query_set_operations(qp)),
            u64_p(read::query_cte_list(qp)),
            u64_p(read::query_having_qual(qp)),
            u64_p(read::query_sort_clause(qp)),
        ])
    }
    fn cte_fields(&self, a: u64, b: u64) -> Result<[u64; 4], Self::Error> {
        let cq = fd_ptr(a as usize as *mut sift_abi::PgNode, FD_CTE_QUERY);
        let cname = fd_ptr(a as usize as *mut sift_abi::PgNode, FD_CTE_NAME);
        let name_eq = b != 0
            && crate::plan::cte::leaf::cstr_eq_u64(
                cname,
                fd_ptr(b as usize as *mut sift_abi::PgNode, FD_RTE_CTENAME),
            );
        let flags = u64::from(fd_get(a as usize as *mut sift_abi::PgNode, FD_CTE_REC) == 0)
            | (u64::from(node_tags(cq).1 == NK_QUERY) << 1)
            | (u64::from(name_eq) << 3);
        Ok([
            flags,
            u64_p(cq),
            fd_get(a as usize as *mut sift_abi::PgNode, FD_CTE_REFCOUNT),
            u64_p(cname),
        ])
    }
    fn from_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        let fp = a as usize as *const c_void;
        Ok([
            u64_p(read::from_list(fp)),
            u64_p(read::from_quals(fp)),
            0,
            0,
        ])
    }
    fn null_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        let nt = read::null_test(a as usize as *mut sift_abi::PgNode);
        Ok([
            client::fd_get(a as usize as *mut sift_abi::PgNode, fields::FD_NULLTEST_ARG),
            u64::from(nt == PG_NTEST_IS_NOT_NULL)
                | (u64::from(nt == PG_NTEST_IS_NULL) << 1)
                | (u64::from(read::null_row(a as usize as *mut sift_abi::PgNode) != 0) << 2),
            0,
            0,
        ])
    }
    fn fold_constants(&self, node: u64, depth: i32) -> Result<[u64; 4], Self::Error> {
        let (ok, result) = run_fold_consts(&mut PgCteHost, pg_ptr(node), 2, depth)?;
        Ok([u64::from(ok), u64_p(result.raw), 0, 0])
    }
    fn node_info(&self, node: u64, strip: bool) -> Result<[u64; 4], Self::Error> {
        rewrite_tag(node, u64::from(strip))
    }
    fn len(&self, list: u64) -> Result<i32, Self::Error> {
        Ok(p_list_len(list as usize as *mut sift_abi::PgNode) as i32)
    }
    fn nth(&self, list: u64, index: i32) -> Result<u64, Self::Error> {
        Ok((p_list_nth(list as usize as *mut sift_abi::PgNode, index as usize)) as usize as u64)
    }
    fn append(&self, list: u64, node: u64) -> Result<u64, Self::Error> {
        p_lappend(list, node)
    }
    fn bitmap_next(&self, set: u64, member: i32) -> Result<i32, Self::Error> {
        Ok(expressions::bitmap_next(pg_ptr(set), member))
    }
    fn bitmap_has(&self, set: u64, member: i32) -> Result<bool, Self::Error> {
        Ok(p_bms_member(set as usize as *mut PgNode, member))
    }
    fn bitmap_add(&self, set: u64, member: i32) -> Result<u64, Self::Error> {
        p_bms_add(set as usize as *mut PgNode, member)
    }
    fn bitmap_overlap(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(expressions::bitmap_overlap(pg_ptr(a), pg_ptr(b))? != 0)
    }
    fn rte_fields(&self, rte: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_rte(rte as usize as *mut sift_abi::PgNode)
    }
    fn range_ref(&self, a: u64) -> Result<i32, Self::Error> {
        Ok(read::range_index(a as usize as *mut sift_abi::PgNode) as i32)
    }
    fn join_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_join(a as usize as *mut sift_abi::PgNode)
    }
    fn set_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            u64::from(
                fd_get(a as usize as *mut sift_abi::PgNode, FD_SET_COMBINE_OP)
                    == PG_SET_COMBINE_UNION
                    && fd_get(a as usize as *mut sift_abi::PgNode, FD_SET_COMBINE_ALL) != 0,
            ),
            fd_get(a as usize as *mut sift_abi::PgNode, FD_SET_COMBINE_LARG),
            fd_get(a as usize as *mut sift_abi::PgNode, FD_SET_COMBINE_RARG),
            0,
        ])
    }
    fn target_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            client::fd_get(
                a as usize as *mut sift_abi::PgNode,
                fields::FD_TARGETENTRY_EXPR,
            ),
            read::tle_resno(a as usize as *mut sift_abi::PgNode),
            read::tle_resjunk(a as usize as *mut sift_abi::PgNode),
            read::tle_sortgroupref(a as usize as *mut sift_abi::PgNode),
        ])
    }
    fn var_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            read::var_no(a as usize as *mut sift_abi::PgNode),
            read::var_attno(a as usize as *mut sift_abi::PgNode),
            read::var_levelsup(a as usize as *mut sift_abi::PgNode),
            client::fd_get(
                a as usize as *mut sift_abi::PgNode,
                fields::FD_VAR_VARNULLINGRELS,
            ),
        ])
    }
    fn const_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_const(a as usize as *mut sift_abi::PgNode)
    }
    fn operator_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_operator(a as usize as *mut sift_abi::PgNode)
    }
    fn function_fields(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        rewrite_function(a as usize as *mut sift_abi::PgNode)
    }
    fn join_alias(&self, a: u64) -> Result<[u64; 4], Self::Error> {
        Ok([
            read::join_index(a as usize as *mut sift_abi::PgNode),
            u64::from(
                fd_get(a as usize as *mut sift_abi::PgNode, FD_JOIN_ALIAS) == 0
                    && fd_get(a as usize as *mut sift_abi::PgNode, FD_JOIN_USING) == 0,
            ),
            0,
            0,
        ])
    }
    fn range_function(&self, a: u64) -> Result<u64, Self::Error> {
        Ok(fd_get(a as usize as *mut sift_abi::PgNode, FD_RTF_EXPR))
    }
    fn equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(expressions::equal(pg_ptr(a), pg_ptr(b))? != 0)
    }
    fn ands_implicit(&self, a: u64) -> Result<u64, Self::Error> {
        expressions::implicit_ands(pg_ptr(a)).map(ptr_u)
    }
    fn pull_vars(&self, a: u64) -> Result<u64, Self::Error> {
        expressions::pull_vars(pg_ptr(a)).map(ptr_u)
    }
    fn pull_varnos(&self, a: u64) -> Result<u64, Self::Error> {
        expressions::varnos(pg_ptr(a)).map(ptr_u)
    }
    fn relids_jt(&self, a: u64) -> Result<u64, Self::Error> {
        expressions::jointree_relids(pg_ptr(a), 1).map(ptr_u)
    }
    fn get_tle(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        expressions::target_by_resno(pg_ptr(a), b).map(ptr_u)
    }
    fn volatile(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(expressions::volatile(pg_ptr(a))? != 0)
    }
    fn replaces(&self, a: u64) -> Result<bool, Self::Error> {
        planner_replaces(a as usize as *mut sift_abi::PgNode)
    }
    fn outer_ref(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(checks::outer_refs(pg_ptr(a), 0)? != 0)
    }
    fn may_raise(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(checks::may_raise(pg_ptr(a))? != 0)
    }
    fn contain_var(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(expressions::has_vars(pg_ptr(a))? != 0)
    }
    fn contain_lvl0(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(expressions::vars_at_level(pg_ptr(a), 0)? != 0)
    }
    fn unnullable(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(run_rel_unnullable_in_from(&PgCteHost, pg_ptr(a), b as u32))
    }
    fn qual_raise(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(checks::query_qual_raises(pg_ptr(b), pg_ptr(a))? != 0)
    }
    fn expr_raise(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        Ok(checks::query_expr_raises(pg_ptr(b), pg_ptr(a))? != 0)
    }
    fn sorts_raise(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(checks::sorts_raise(pg_ptr(a))? != 0)
    }
    fn cte_raise(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(checks::query_raises(a as usize as *mut sift_abi::PgNode)? != 0)
    }
    fn has_sublink(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(expressions::has_sublink(pg_ptr(a))? != 0)
    }
    fn nonstrict(&self, a: u64) -> Result<bool, Self::Error> {
        Ok(checks::nonstrict(pg_ptr(a))? != 0)
    }
    fn vars_lvl(&self, a: u64, b: u64) -> Result<u64, Self::Error> {
        expressions::vars_of_level(pg_ptr(a), b).map(ptr_u)
    }
    fn cte_inlined(&self, a: u64) -> Result<bool, Self::Error> {
        run_cte_inlined(&mut PgCteHost, pg_ptr(a))
    }
    fn free_list(&self, list: u64) -> Result<(), Self::Error> {
        {
            p_list_free(list as usize as *mut sift_abi::PgNode);
            Ok(())
        }
    }
    fn free_bitmap(&self, set: u64) -> Result<(), Self::Error> {
        {
            p_bms_free(set as usize as *mut sift_abi::PgNode);
            Ok(())
        }
    }
}
