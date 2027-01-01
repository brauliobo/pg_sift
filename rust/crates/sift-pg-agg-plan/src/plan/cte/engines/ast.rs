use super::*;
use crate::pg::{opt_abi, planner_node, required_node};
use crate::plan::fields::{child, list_node, required};
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::shape::checks;
use sift_pg_sys::pg as sys;
use sift_plan_ir::query::records::{CteHead, FromHead, JoinAlias, SetHead};

impl<'pg> sift_plan_ir::query::reader::ExprReader for PgCteHost<'pg> {
    type Error = SiftError;
    type Node = NodeOpt<'pg>;
    fn node_info(&self, node: NodeOpt<'pg>, strip: bool) -> Result<NodeInfo<NodeOpt<'pg>>, SiftError> {
        rewrite_tag(node, strip)
    }
    fn len(&self, list: NodeOpt<'pg>) -> Result<i32, SiftError> {
        Ok(node_list(list).len() as i32)
    }
    fn nth(&self, list: NodeOpt<'pg>, index: i32) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(node_list(list).get(index as usize))
    }
    fn target_fields(&self, target: NodeOpt<'pg>) -> Result<TleHead<NodeOpt<'pg>>, SiftError> {
        Ok(target_head(target))
    }
    fn var_fields(&self, var: NodeOpt<'pg>) -> Result<VarHead<NodeOpt<'pg>>, SiftError> {
        Ok(var_head(var))
    }
    fn const_fields(&self, node: NodeOpt<'pg>) -> Result<ConstHead, SiftError> {
        Ok(rewrite_const(node))
    }
    fn operator_fields(&self, node: NodeOpt<'pg>) -> Result<OpHead<NodeOpt<'pg>>, SiftError> {
        rewrite_operator(node)
    }
    fn function_fields(&self, node: NodeOpt<'pg>) -> Result<FuncHead<NodeOpt<'pg>>, SiftError> {
        rewrite_function(node)
    }
}

impl<'pg> sift_plan_ir::query::reader::NodeReader for PgCteHost<'pg> {
    fn query_head(&self, q: NodeOpt<'pg>) -> Result<QueryHead<NodeOpt<'pg>>, SiftError> {
        Ok(query_head(q))
    }
    fn query_tail(&self, q: NodeOpt<'pg>) -> Result<QueryTail<NodeOpt<'pg>>, SiftError> {
        Ok(query_tail(q))
    }
    fn cte_fields(&self, cte: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<CteHead<NodeOpt<'pg>>, SiftError> {
        let pg_cte = required::<sys::CommonTableExpr>(cte)?;
        let query = opt_abi(pg_cte.ctequery());
        let name_eq = rte.is_some() && leaf::cstr_eq_ref(leaf::node_name(cte), leaf::node_name(rte));
        let flags = u64::from(!pg_cte.cterecursive())
            | (u64::from(node_tags(query.as_ptr()).1 == NK_QUERY) << 1)
            | (u64::from(name_eq) << 3);
        let refcount = pg_cte.cterefcount() as u64;
        Ok(CteHead { flags, query, refcount, name: crate::plan::fields::Child::node_opt(pg_cte.ctename()) })
    }
    fn from_fields(&self, from: NodeOpt<'pg>) -> Result<FromHead<NodeOpt<'pg>>, SiftError> {
        let from_expr = required::<sys::FromExpr>(from)?;
        Ok(FromHead { list: list_node(from_expr.fromlist()), quals: opt_abi(from_expr.quals()) })
    }
    fn fold_constants(&self, node: NodeOpt<'pg>, depth: i32) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let (ok, result) = fold_expression(node, 2, depth)?;
        Ok(ok.then_some(result))
    }
    fn append(&self, list: NodeOpt<'pg>, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::append(list, node)
    }
    fn bitmap_next(&self, set: NodeOpt<'pg>, member: i32) -> Result<i32, SiftError> {
        Ok(expressions::bitmap_next(set, member))
    }
    fn bitmap_has(&self, set: NodeOpt<'pg>, member: i32) -> Result<bool, SiftError> {
        Ok(p_bms_member(set.as_ptr(), member))
    }
    fn bitmap_overlap(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::bitmap_overlap(a, b)? != 0)
    }
    fn rte_fields(&self, rte: NodeOpt<'pg>) -> Result<RteHead<NodeOpt<'pg>>, SiftError> {
        Ok(rewrite_rte(rte))
    }
    fn range_ref(&self, node: NodeOpt<'pg>) -> Result<i32, SiftError> {
        Ok(read::range_index(crate::pg::tagged(node).and_then(|node| node.cast())) as i32)
    }
    fn join_fields(&self, join: NodeOpt<'pg>) -> Result<JoinHead<NodeOpt<'pg>>, SiftError> {
        Ok(rewrite_join(join))
    }
    fn set_fields(&self, setop: NodeOpt<'pg>) -> Result<SetHead<NodeOpt<'pg>>, SiftError> {
        let operation = required::<sys::SetOperationStmt>(setop)?;
        let union_all = operation.op().0 as u64 == PG_SET_COMBINE_UNION && operation.all();
        Ok(SetHead { union_all, larg: opt_abi(operation.larg()), rarg: opt_abi(operation.rarg()) })
    }
    fn join_alias(&self, join: NodeOpt<'pg>) -> Result<JoinAlias, SiftError> {
        let a = join.as_ptr();
        let join_expr = required_node::<sys::JoinExpr>(&a)?;
        let unaliased = join_expr.alias().is_none() && join_expr.using_clause().is_empty();
        Ok(JoinAlias { rtindex: read::join_index(planner_node(&a)) as u32, unaliased })
    }
    fn range_function(&self, function: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(child!(function, RangeTblFunction, funcexpr))
    }
    fn equal(&self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::equal(a, b)? != 0)
    }
    fn ands_implicit(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::implicit_and_list(node)
    }
    fn pull_vars(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::pull_vars(node)
    }
    fn pull_varnos(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::varnos(node)
    }
    fn relids_jt(&self, node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::jointree_relids(node, 1)
    }
    fn get_tle(&self, targets: NodeOpt<'pg>, resno: u64) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::target_by_resno(targets, resno)
    }
    fn volatile(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::volatile(node)? != 0)
    }
    fn replaces(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        planner_replaces(node.as_ptr())
    }
    fn outer_ref(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::outer_refs(node, 0)? != 0)
    }
    fn may_raise(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::may_raise(node)? != 0)
    }
    fn contain_var(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_vars(node)? != 0)
    }
    fn unnullable(&self, jointree: NodeOpt<'pg>, varno: u64) -> Result<bool, SiftError> {
        Ok(run_rel_unnullable_in_from(&PgCteHost::default(), jointree, varno as u32))
    }
    fn qual_raise(&self, node: NodeOpt<'pg>, query: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_qual_raises(query, node)? != 0)
    }
    fn expr_raise(&self, node: NodeOpt<'pg>, query: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_expr_raises(query, node)? != 0)
    }
    fn sorts_raise(&self, query: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::sorts_raise(query)? != 0)
    }
    fn cte_raise(&self, cte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::query_raises(cte)? != 0)
    }
    fn has_sublink(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(expressions::has_sublink(node)? != 0)
    }
    fn nonstrict(&self, node: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(checks::nonstrict(node)? != 0)
    }
    fn vars_lvl(&self, node: NodeOpt<'pg>, level: u64) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::vars_of_level(node, level)
    }
    fn cte_inlined(&self, cte: NodeOpt<'pg>) -> Result<bool, SiftError> {
        run_cte_inlined(&mut PgCteHost::default(), cte)
    }
    fn free_list(&self, list: NodeOpt<'pg>) -> Result<(), SiftError> {
        p_list_free(list.as_ptr());
        Ok(())
    }
    fn free_bitmap(&self, set: NodeOpt<'pg>) -> Result<(), SiftError> {
        p_bms_free(set.as_ptr());
        Ok(())
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
