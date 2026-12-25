//! Unit tests for `sift-keystore::run_ops` host helpers.

use sift_keystore::run_ops::{
    is_keystore_rel, run_cache_estimate_bytes, store_name_already_matches,
};

#[test]
fn keystore_run_cache_and_catalog_predicates() {
    assert_eq!(run_cache_estimate_bytes(64, 100, 4096), 64 + 201 * 4 + 4096);
    assert!(is_keystore_rel(b'm', 42, 42));
    assert!(!is_keystore_rel(b'r', 42, 42));
    assert!(!is_keystore_rel(b'm', 0, 0));
    assert!(store_name_already_matches(
        2200,
        2200,
        "t_c_sift_values",
        "t_c_sift_values"
    ));
    assert!(!store_name_already_matches(
        2200,
        2201,
        "t_c_sift_values",
        "t_c_sift_values"
    ));
}
