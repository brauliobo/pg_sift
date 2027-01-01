use super::pg_ast::{self, from_ptr};
use crate::plan::cte::leaf::{FD_SGC_REF, FD_WC_PART, fd_get, fd_ptr};
use crate::plan::host::client::read;
use crate::plan::host::pg;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_plan_ir::pg_ast::{PgCteInfo, PgJoinInfo, PgQueryInfo, PgRteInfo, QueryTree};

#[derive(Default)]
pub(crate) struct PlannerTree<'p>(core::marker::PhantomData<&'p PgNode>);

pub(crate) unsafe fn with_query<R>(
    q: *mut PgNode,
    visit: impl for<'p> FnOnce(&mut PlannerTree<'p>, Option<PgRef<'p, PgNode>>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    visit(&mut PlannerTree::default(), unsafe { PgRef::from_raw(q) })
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
        let q = from_ptr(q.as_ptr());
        let p = pg_ast::query_ptrs(q);
        unsafe {
            PgQueryInfo {
                flags: pg_ast::query_flags(q),
                rtable: PgListRef::from_raw(p.rtable.cast()),
                jointree: PgRef::from_raw(p.jointree),
                setops: PgRef::from_raw(p.setops),
                tlist: PgListRef::from_raw(p.tlist.cast()),
                ctes: PgListRef::from_raw(p.ctes.cast()),
                gclause: PgListRef::from_raw(p.gclause.cast()),
                wclause: PgListRef::from_raw(p.wclause.cast()),
                having: PgRef::from_raw(p.having),
            }
        }
    }

    fn rte_info(&self, rte: Self::Node) -> PgRteInfo<Option<Self::Node>, Self::List> {
        let r = pg_ast::rte_fields(from_ptr(rte.as_ptr()));
        unsafe {
            PgRteInfo {
                kind: r.kind,
                jtype: r.jtype,
                flags: r.flags,
                relid: r.relid,
                ctelevelsup: r.ctelevelsup,
                subquery: PgRef::from_raw(r.subquery),
                aux: PgListRef::from_raw(r.aux.cast()),
                ctename: crate::plan::cte::leaf::small_cstr_ref(PgRef::from_raw(r.ctename)),
            }
        }
    }

    fn cte_info(&self, cte: Self::Node) -> PgCteInfo<Option<Self::Node>> {
        let c = pg_ast::cte_fields(from_ptr(cte.as_ptr()));
        unsafe {
            PgCteInfo {
                mat: c.mat,
                recursive: c.recursive,
                refcount: c.refcount,
                ctequery: PgRef::from_raw(c.ctequery),
                name: crate::plan::cte::leaf::small_cstr_ref(PgRef::from_raw(c.name)),
            }
        }
    }

    fn join_info(&self, n: Self::Node) -> PgJoinInfo<Option<Self::Node>> {
        let j = pg_ast::join_fields(from_ptr(n.as_ptr()));
        unsafe {
            PgJoinInfo {
                kind: j.kind,
                jtype: j.jtype,
                rti: j.rti,
                a: PgRef::from_raw(j.a),
                b: PgRef::from_raw(j.b),
                quals: PgRef::from_raw(j.quals.cast()),
            }
        }
    }

    fn node_kind(&self, node: Self::Node) -> u8 {
        pg_ast::node_kind(from_ptr(node.as_ptr()))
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
        Ok(pg_ast::collect_sublink_queries(from_ptr(q.as_ptr()))?
            .into_iter()
            .filter_map(|node| unsafe { PgRef::from_raw(node.cast()) })
            .collect())
    }
}
