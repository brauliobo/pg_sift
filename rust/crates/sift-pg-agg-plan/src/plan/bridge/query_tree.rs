use super::pg_ast;
use crate::pg::NodeOpt;
use crate::plan::cte::leaf::{FD_SGC_REF, FD_WC_PART, fd_get, fd_ptr};
use crate::plan::host::client::read;
use crate::plan::host::pg;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_plan_ir::pg_ast::{PgCteInfo, PgJoinInfo, PgQueryInfo, PgRteInfo, QueryTree};

#[derive(Default)]
pub(crate) struct PlannerTree<'p>(core::marker::PhantomData<&'p PgNode>);

pub(crate) fn with_query<R>(
    q: NodeOpt<'_>,
    visit: impl for<'p> FnOnce(&mut PlannerTree<'p>, NodeOpt<'p>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    visit(&mut PlannerTree::default(), q)
}

impl<'p> QueryTree for PlannerTree<'p> {
    type Error = SiftError;
    type Node = PgRef<'p, PgNode>;
    type List = PgListRef<'p, PgNode>;
    type Cells = <Self::List as IntoIterator>::IntoIter;
    const NIL: Self::List = PgListRef::NIL;

    fn check_stack_and_int(&mut self) -> Result<(), Self::Error> {
        pg_ast::check_stack_and_int()
    }

    fn query_info(&self, q: Self::Node) -> PgQueryInfo<Option<Self::Node>, Self::List> {
        pg_ast::query_fields(Some(q), core::convert::identity)
    }

    fn rte_info(&self, rte: Self::Node) -> PgRteInfo<Option<Self::Node>, Self::List> {
        pg_ast::rte_fields(Some(rte), core::convert::identity)
    }

    fn cte_info(&self, cte: Self::Node) -> PgCteInfo<Option<Self::Node>> {
        pg_ast::cte_fields(Some(cte))
    }

    fn join_info(&self, n: Self::Node) -> PgJoinInfo<Option<Self::Node>> {
        pg_ast::join_fields(Some(n))
    }

    fn node_kind(&self, node: Self::Node) -> u8 {
        pg_ast::node_kind(Some(node))
    }

    fn sgc_ref(&self, node: Self::Node) -> u32 {
        fd_get(node.as_ptr(), FD_SGC_REF) as u32
    }
    fn wc_partition(&self, node: Self::Node) -> Self::List {
        unsafe { PgListRef::from_raw(fd_ptr(node.as_ptr(), FD_WC_PART).cast()) }
    }
    fn contain_volatile(&mut self, body: Self::Node) -> Result<bool, SiftError> {
        Ok(pg::ast_volatile(body.as_ptr())? != 0)
    }
    fn cells(&self, list: Self::List) -> Self::Cells {
        list.iter()
    }

    fn list_get(&self, list: Self::List, index: usize) -> Option<Self::Node> {
        list.get(index)
    }

    fn from_items(&self, from: Self::Node) -> Self::List {
        unsafe { PgListRef::from_raw(read::from_list(from.as_ptr().cast::<core::ffi::c_void>()).cast()) }
    }

    fn collect_sublink_queries(&mut self, q: Self::Node) -> Result<Vec<Self::Node>, Self::Error> {
        Ok(pg_ast::collect_sublink_queries(Some(q))?.into_iter().flatten().collect())
    }
}
