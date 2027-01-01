#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_pg_f2_storage::storage::{abi::consts::SIFT_PAR_VIEW_MAGIC, root::entry::staged_tids};

#[test]
fn staged_view_excludes_column_delta_data() {
    assert_eq!(staged_tids(&[10, 11]).unwrap(), &[10, 11]);
    assert_eq!(staged_tids(&[SIFT_PAR_VIEW_MAGIC, 2, 10, 11, 12]).unwrap(), &[10, 11]);
    assert!(staged_tids(&[SIFT_PAR_VIEW_MAGIC, 0, 12]).unwrap().is_empty());
    assert!(staged_tids(&[SIFT_PAR_VIEW_MAGIC, 2, 10]).is_err());
}
