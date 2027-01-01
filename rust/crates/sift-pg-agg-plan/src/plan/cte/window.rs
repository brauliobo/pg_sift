#![cfg(feature = "host-pg")]
use crate::plan::bridge::query_tree::PlannerTree;
use crate::plan::cte::exports::{sift_cte_planner_replaces, sift_cte_quals_ec_safe};
use crate::plan::host::pg;
use crate::plan::pb::backend::run::path_properties;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_plan_ir::cte::window_driver::{CteWindowHost, WinTleInfo};
use sift_plan_ir::pg_ast::PgVarInfo;

impl CteWindowHost for PlannerTree<'_> {
    fn pull_vars(&mut self, n: Self::Node) -> Result<Vec<PgVarInfo>, SiftError> {
        let list =
            unsafe { PgListRef::<PgNode>::from_raw(path_properties::window_vars(PgRef::from_raw(n.as_ptr()))?.cast()) };
        Ok(list.iter().flatten().map(crate::plan::bridge::pg_ast::var_snapshot).collect())
    }
    fn and_clauses(&mut self, quals: Option<Self::Node>) -> Result<Self::List, SiftError> {
        let clauses = pg::ast_ands_implicit(quals.map_or(core::ptr::null_mut(), PgRef::as_ptr))?;
        Ok(unsafe { PgListRef::from_raw(clauses.cast()) })
    }
    fn tle_by_resno(&self, tlist: Self::List, resno: i16) -> Option<WinTleInfo<Self::Node>> {
        path_properties::window_target(tlist, resno)
    }
    fn has_outer_ref(&mut self, n: Self::Node) -> Result<bool, SiftError> {
        crate::ile::safety::outer_refs_node_impl(n.as_ptr(), 0)
    }
    fn planner_replaces(&mut self, n: Self::Node) -> Result<bool, SiftError> {
        sift_cte_planner_replaces(Some(n))
    }
    fn replaces_targets(&mut self, list: Self::List) -> Result<bool, SiftError> {
        sift_cte_planner_replaces(unsafe { PgRef::from_raw(list.as_ptr().cast()) })
    }
    fn sgc_expr(&mut self, sgc: Self::Node, tlist: Self::List) -> Result<Option<Self::Node>, SiftError> {
        let expr = pg::sort_expression(sgc.as_ptr(), tlist.as_ptr().cast())?;
        Ok(unsafe { PgRef::from_raw(expr) })
    }
    fn equal(&mut self, a: Self::Node, b: Self::Node) -> Result<bool, SiftError> {
        Ok(pg::ast_equal(a.as_ptr(), b.as_ptr())? != 0)
    }
    fn quals_ec_safe(&mut self, quals: Option<Self::Node>, flags: u8) -> Result<bool, SiftError> {
        sift_cte_quals_ec_safe(quals, flags)
    }
    fn contain_window_func(&mut self, n: Self::Node) -> Result<bool, SiftError> {
        Ok(pg::ast_window(n.as_ptr())? != 0)
    }
    fn cte_inlined(&mut self, cte: Self::Node) -> Result<bool, SiftError> {
        sift_plan_ir::cte::read_eval_driver::run_cte_inlined(
            &mut crate::plan::bridge::pg_ast::PgCteHost::default(),
            Some(cte),
        )
    }
    fn folded_query_cached(
        &mut self,
        cache: Option<Self::Node>,
        q: Self::Node,
    ) -> Result<Option<Self::Node>, SiftError> {
        self.cached_query(cache, Some(q))
    }
}
