//! Unit tests for `sift_shred::suggest`.

use sift_shred::suggest::{SUGGEST_MAX_SPEC_BYTES, SuggestTree, append_key};

#[test]
fn suggest_tree_scalars_arrays_maps_and_quoting() {
    let mut t = SuggestTree::new(0, 0);
    for i in 0..10 {
        let root = t.begin_doc(true);
        let k_id = t.kid_find(root, "id", false);
        t.record_hit(k_id, 3, 0, if i == 0 { "5000000000" } else { "42" });

        let k_price = t.kid_find(root, "price", false);
        t.record_hit(k_price, 3, 0, "19.99");

        let k_flag = t.kid_find(root, "active", false);
        t.record_hit(k_flag, 1, 0, "");

        let k_mixed = t.kid_find(root, "mixed key", false);
        t.record_hit(k_mixed, if i % 2 == 0 { 2 } else { 3 }, 5, "123");

        // Array of scalars
        let k_tags = t.kid_find(root, "tags", false);
        t.record_hit(k_tags, 5, 0, "");
        let elem = t.elem_node(k_tags, false);
        t.record_hit(elem, 2, 4, "");

        // Array of objects
        let k_items = t.kid_find(root, "items", false);
        t.record_hit(k_items, 5, 0, "");
        let ielem = t.elem_node(k_items, false);
        t.record_hit(ielem, 4, 0, "");
        let sku = t.kid_find(ielem, "sku", false);
        t.record_hit(sku, 2, 6, "");

        // Wildcard map (> 4 uniform scalar keys)
        let k_attrs = t.kid_find(root, "attrs", false);
        t.record_hit(k_attrs, 4, 0, "");
        for m in 0..5 {
            let mk = t.kid_find(k_attrs, &format!("k{m}"), false);
            t.record_hit(mk, 3, 0, "7");
        }
    }
    assert_eq!(t.docs(), 10);
    let spec = t.emit_spec("doc", SUGGEST_MAX_SPEC_BYTES);
    assert!(spec.contains("doc.id int8"));
    assert!(spec.contains("doc.price float8"));
    assert!(spec.contains("doc.active bool"));
    assert!(spec.contains("doc.\"mixed key\" astext"));
    assert!(spec.contains("doc.tags[] text"));
    assert!(spec.contains("doc.items[]{sku text}"));
    assert!(spec.contains("doc.attrs.* int4"));
    assert!(t.ncols() >= 7);
    assert_eq!(t.ngroups(), 1);

    let mut q = String::new();
    append_key(&mut q, "a\"b");
    assert_eq!(q, "\"a\"\"b\"");
}
