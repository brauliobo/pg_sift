use sift_scope_plan::join_graph::{KeyEdge, is_key_tree};

fn edge(a: i32, b: i32) -> [KeyEdge; 2] {
    [KeyEdge { rel: a, unique: true }, KeyEdge { rel: b, unique: true }]
}

#[test]
fn key_tables_form_a_tree_of_unique_joins() {
    let many = |rel| KeyEdge { rel, unique: false };
    let one = |rel| KeyEdge { rel, unique: true };
    for (name, rels, edges, want) in [
        ("the root alone", 1, vec![], true),
        ("a chain read from its end", 3, vec![edge(3, 2), edge(2, 1)], true),
        ("two branches", 3, vec![edge(1, 2), edge(3, 1)], true),
        ("many rows above a unique row", 2, vec![[many(1), one(2)]], true),
        ("many rows below", 2, vec![[one(1), many(2)]], false),
        ("a cycle", 3, vec![edge(1, 2), edge(2, 3), edge(3, 1)], false),
        ("two joins of the same tables", 2, vec![edge(1, 2), edge(2, 1)], false),
        ("a table without a join", 2, vec![], false),
        ("tables apart from the root", 3, vec![edge(2, 3)], false),
    ] {
        assert_eq!(is_key_tree(1, rels, edges), want, "{name}");
    }
}
