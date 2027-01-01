#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_pg_base::zero::FromZeros;
use sift_pg_table::types::{CSiftF2Rel, RelationColumns};

#[test]
fn keys_use_relation_order_and_exact_path_lengths() {
    let mut kinds = [1, 2];
    let mut hints = [3, 4];
    let mut scales = [0, 1];
    let mut parent = [-1, 0];
    let mut key_leaf = [false, true];
    let mut key = [core::ptr::null(), c"path.more".as_ptr()];
    let mut key_len = [0, 4];
    let mut key_attno = [0, 7];
    let mut rel: CSiftF2Rel = FromZeros::new_zeroed();
    assert!(rel.key_cols().is_empty());
    rel.has_keys = true;
    rel.has_groups = true;
    let columns = RelationColumns {
        kinds: &mut kinds,
        hints: &mut hints,
        scales: &mut scales,
        parent: &mut parent,
        key_leaf: &mut key_leaf,
        key: &mut key,
        key_len: &mut key_len,
        key_attno: &mut key_attno,
    };
    // SAFETY: the arrays all have two columns and live longer than the unmoved relation.
    unsafe { rel.set_arrays(columns, &[1, 0]) };
    assert_eq!(rel.key_cols(), &[1, 0]);
    assert_eq!(rel.spec.sort_cols, rel.key_cols().as_ptr());
    assert_eq!(rel.spec.parent, rel.parent().as_ptr());
    assert_eq!(rel.key_leaf_entry(0), None);
    assert_eq!(rel.key_leaf_entry(1), Some((7, b"path".as_slice())));
    assert_eq!(rel.key_leaf_entry(2), None);
}
