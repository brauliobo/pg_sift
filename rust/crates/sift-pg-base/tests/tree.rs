#![cfg(feature = "host-pg")]
//! The walks over expressions and queries.
#[path = "common/no_server.rs"]
mod no_server;
mod nodes;

use core::ptr;
use nodes::{borrow, cell, cells, node};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::nodes::PgNodeType;
use sift_pg_base::pg::tree::{OuterRefs, QueryWalk, any_query_child, finds, reads_secured};
use sift_pg_base::sys::pg::{self, NodeTag, ParamKind};

/// The walks read these nodes themselves: a call of the server fails the test.
macro_rules! not_called {
    ($($name:ident)*) => { $(
        #[unsafe(no_mangle)]
        extern "C" fn $name() {
            std::process::abort();
        }
    )* };
}
not_called! { expression_tree_walker_impl query_tree_walker_impl range_table_entry_walker_impl sift_guard }

#[unsafe(no_mangle)]
static mut sift_in_destructor: bool = false;

fn link<T, U>(value: &T) -> *mut U {
    ptr::from_ref(value).cast_mut().cast()
}
fn blank<T: PgNodeType>(tag: NodeTag) -> T {
    *node(tag, |_| ())
}
fn select() -> pg::Query {
    pg::Query { commandType: pg::CmdType::CMD_SELECT, ..blank(NodeTag::T_Query) }
}
fn query(value: &pg::Query) -> PgRef<'_, pg::Query> {
    borrow(value).cast().unwrap()
}
fn sublink(value: &pg::Query) -> pg::SubLink {
    pg::SubLink { subselect: link(value), ..blank(NodeTag::T_SubLink) }
}
fn relation(relid: u32) -> pg::RangeTblEntry {
    pg::RangeTblEntry { rtekind: pg::RTEKind::RTE_RELATION, relid, ..blank(NodeTag::T_RangeTblEntry) }
}

#[test]
fn parameters_are_found_in_sub_queries_only_on_request() {
    let param = pg::Param { paramkind: ParamKind::PARAM_EXTERN, ..blank(NodeTag::T_Param) };
    let select = pg::Query { limitCount: link(&param), ..select() };
    let test = sublink(&select);
    for (kind, nested, found) in [
        (ParamKind::PARAM_EXTERN, true, true),
        (ParamKind::PARAM_EXEC, true, false),
        (ParamKind::PARAM_EXTERN, false, false),
    ] {
        let mut look = |part: PgRef<'_, _>| Ok(part.cast::<pg::Param>().map(|param| param.paramkind() == kind));
        assert_eq!(finds(Some(borrow(&test)), nested, &mut look).unwrap(), found, "{kind:?} nested {nested}");
    }
}

#[test]
fn a_column_is_outer_only_above_the_queries_walked_through() {
    for (level, outer) in [(0, false), (1, false), (2, true)] {
        let column = pg::Var { varlevelsup: level, ..blank(NodeTag::T_Var) };
        let select = pg::Query { havingQual: link(&column), ..select() };
        let test = sublink(&select);
        let found = OuterRefs { root: None, depth: 0 }.in_node(borrow(&test));
        assert_eq!(found.unwrap(), outer, "level {level}");
    }
}

#[test]
fn a_cte_reads_outward_unless_the_top_level_owns_it() {
    let select = select();
    let top = pg::PlannerInfo { parse: link(&select), ..blank(NodeTag::T_PlannerInfo) };
    let below = pg::PlannerInfo { parse: link(&select), parent_root: link(&top), ..blank(NodeTag::T_PlannerInfo) };
    for (root, ctelevelsup, outer) in [(Some(&below), 0, false), (Some(&below), 1, false), (None, 1, true)] {
        let entry = pg::RangeTblEntry { rtekind: pg::RTEKind::RTE_CTE, ctelevelsup, ..relation(0) };
        let root = root.and_then(|root| borrow(root).cast());
        let found = OuterRefs { root, depth: 0 }.in_node(borrow(&entry));
        assert_eq!(found.unwrap(), outer, "levels up {ctelevelsup}");
    }
}

#[test]
fn security_is_found_in_sub_queries_and_sub_links() {
    let entry = relation(7);
    let mut entries = [cell(&entry)];
    let entries = cells(NodeTag::T_List, &mut entries);
    let inner = pg::Query { rtable: link(&*entries), ..select() };
    let nested = pg::RangeTblEntry { rtekind: pg::RTEKind::RTE_SUBQUERY, subquery: link(&inner), ..relation(0) };
    let mut nested = [cell(&nested)];
    let nested = cells(NodeTag::T_List, &mut nested);
    let test = sublink(&inner);
    let from = pg::Query { rtable: link(&*nested), ..select() };
    let linked = pg::Query { hasSubLinks: true, havingQual: link(&test), ..select() };
    for policy in [false, true] {
        for outer in [&from, &linked] {
            let found = reads_secured(query(outer), &mut |_, entry| Ok(policy && entry.relid() == 7));
            assert_eq!(found.unwrap(), policy);
        }
    }
}

#[test]
fn entries_are_visited_before_their_parts() {
    let inner = select();
    let entry = pg::RangeTblEntry { rtekind: pg::RTEKind::RTE_SUBQUERY, subquery: link(&inner), ..relation(0) };
    let mut entries = [cell(&entry)];
    let entries = cells(NodeTag::T_List, &mut entries);
    let outer = pg::Query { rtable: link(&*entries), ..select() };
    for (walk, parts) in [
        (QueryWalk::All, vec![NodeTag::T_Query]),
        (QueryWalk::EntriesFirst, vec![NodeTag::T_RangeTblEntry, NodeTag::T_Query]),
        (QueryWalk::Expressions, vec![]),
    ] {
        let mut seen = Vec::new();
        let found = any_query_child(query(&outer), walk, |part| {
            seen.push(part.tag());
            Ok(false)
        });
        assert!(!found.unwrap());
        assert_eq!(seen, parts, "{walk:?}");
    }
}
