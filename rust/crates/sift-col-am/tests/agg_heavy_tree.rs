//! Expression and query tree walkers of `sift_col_am::agg_heavy::tree`.

use sift_col_am::agg_heavy::tree::{
    CteRef, OuterRefs, QueryWalk, RteSecurity, Seek, TAG_PARAM, TAG_QUERY, TAG_RTE, TAG_VAR,
    TreeHost, contains, query_has_rls,
};
use sift_host::SiftError;

const TAG_OTHER: u64 = 99;

#[derive(Default)]
struct Node {
    tag: u64,
    children: Vec<u64>,
    level: u32,
    param_kind: u32,
    cte: Option<CteRef>,
    secured: bool,
    rtes: Vec<u64>,
    subquery: u64,
}

/// Node ids are positions; id 0 is the null pointer. Root `n` has parent `n - 1` and parses node `n`.
struct Tree(Vec<Node>);

impl Tree {
    fn new(nodes: Vec<Node>) -> Self {
        Tree(std::iter::once(Node::default()).chain(nodes).collect())
    }
    fn node(&self, id: u64) -> &Node {
        &self.0[id as usize]
    }
}

fn expr(children: &[u64]) -> Node {
    Node {
        tag: TAG_OTHER,
        children: children.to_vec(),
        ..Node::default()
    }
}
fn var(level: u32) -> Node {
    Node {
        tag: TAG_VAR,
        level,
        ..Node::default()
    }
}
fn param(kind: u32) -> Node {
    Node {
        tag: TAG_PARAM,
        param_kind: kind,
        ..Node::default()
    }
}
fn query(children: &[u64]) -> Node {
    Node {
        tag: TAG_QUERY,
        ..expr(children)
    }
}

impl TreeHost for Tree {
    fn tag(&self, node: u64) -> Result<u64, SiftError> {
        Ok(self.node(node).tag)
    }
    fn children(&self, node: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError> {
        Ok(sift_host::StackVec::from_slice(&self.node(node).children))
    }
    fn query_children(&self, query: u64, _: QueryWalk) -> Result<Vec<u64>, SiftError> {
        Ok(self.node(query).children.clone())
    }
    fn param_kind(&self, param: u64) -> Result<u32, SiftError> {
        Ok(self.node(param).param_kind)
    }
    fn levels_up(&self, node: u64) -> Result<u32, SiftError> {
        Ok(self.node(node).level)
    }
    fn cte_ref(&self, rte: u64) -> Result<Option<CteRef>, SiftError> {
        Ok(self.node(rte).cte)
    }
    fn parent_root(&self, root: u64) -> Result<u64, SiftError> {
        Ok(root - 1)
    }
    fn root_parse(&self, root: u64) -> Result<u64, SiftError> {
        Ok(root)
    }
    fn has_row_security(&self, _: u64) -> Result<bool, SiftError> {
        Ok(false)
    }
    fn rte_security(&self, query: u64) -> Result<Vec<RteSecurity>, SiftError> {
        let rte = |&id: &u64| RteSecurity {
            secured: self.node(id).secured,
            subquery: self.node(id).subquery,
        };
        Ok(self.node(query).rtes.iter().map(rte).collect())
    }
    fn cte_queries(&self, _: u64) -> Result<Vec<u64>, SiftError> {
        Ok(Vec::new())
    }
    fn has_sublinks(&self, query: u64) -> Result<bool, SiftError> {
        Ok(!self.node(query).children.is_empty())
    }
}

#[test]
fn parameters_are_found_by_kind_and_in_sub_queries_only_on_request() {
    // 1: expr(2), 2: query(3), 3: param of kind 0
    let tree = Tree::new(vec![expr(&[2]), query(&[3]), param(0)]);
    let cases = [
        (
            Seek::ParamOfKind {
                kind: 0,
                into_queries: true,
            },
            true,
        ),
        (
            Seek::ParamOfKind {
                kind: 1,
                into_queries: true,
            },
            false,
        ),
        (Seek::AnyParam, true),
        (Seek::LocalVar, false),
    ];
    for (seek, found) in cases {
        assert_eq!(contains(&tree, 1, seek).unwrap(), found, "{seek:?}");
    }
}

#[test]
fn a_var_is_outer_only_above_the_sub_selects_walked_through() {
    for (level, outer) in [(0, false), (1, false), (2, true)] {
        let tree = Tree::new(vec![expr(&[2]), query(&[3]), var(level)]);
        let mut refs = OuterRefs { root: 0, depth: 0 };
        assert_eq!(refs.in_node(&tree, 1).unwrap(), outer, "level {level}");
        assert_eq!(refs.depth, 0);
    }
}

#[test]
fn a_cte_read_refers_outward_unless_its_owner_is_the_top_level() {
    let read = |levels_up| Node {
        tag: TAG_RTE,
        cte: Some(CteRef {
            levels_up,
            self_reference: false,
        }),
        ..Node::default()
    };
    // Roots are the ids themselves, so root 1 is the top level.
    for (root, levels_up, outer) in [(2, 0, false), (2, 1, false), (0, 1, true)] {
        let tree = Tree::new(vec![query(&[]), query(&[]), read(levels_up)]);
        let mut refs = OuterRefs { root, depth: 0 };
        assert_eq!(
            refs.in_node(&tree, 3).unwrap(),
            outer,
            "root {root}, levels up {levels_up}"
        );
    }
}

#[test]
fn row_security_is_found_in_sub_queries_and_sub_links() {
    let secured = |secured| Node {
        secured,
        ..Node::default()
    };
    let with_rtes = |rtes: &[u64], links: &[u64]| Node {
        rtes: rtes.to_vec(),
        ..query(links)
    };
    for policy in [false, true] {
        let sub_select = Node {
            subquery: 3,
            ..Node::default()
        };
        let from = Tree::new(vec![
            with_rtes(&[2], &[]),
            sub_select,
            with_rtes(&[4], &[]),
            secured(policy),
        ]);
        assert_eq!(query_has_rls(&from, 1).unwrap(), policy);
        let linked = Tree::new(vec![
            with_rtes(&[], &[2]),
            expr(&[3]),
            with_rtes(&[4], &[]),
            secured(policy),
        ]);
        assert_eq!(query_has_rls(&linked, 1).unwrap(), policy);
    }
}
