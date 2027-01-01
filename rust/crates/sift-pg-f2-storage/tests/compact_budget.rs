#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use sift_f2_compact::hybrid_ops::merge_derived_dicts;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_f2_storage::storage::compact::runner::{lookup_dict_budget, output_row_cap};

#[test]
fn compact_reads_tracker_budget() {
    let tracker = CMemTracker { budget: 512 * 1024, ..Default::default() };
    assert_eq!(lookup_dict_budget(&tracker), 128 * 1024);
}

#[test]
fn compact_limits_follow_small_budgets() {
    let dicts = [vec![b"key".as_slice(); 512]];
    for (budget, rows, fits) in [(32_768, 1024, false), (131_072, 2048, true)] {
        let tracker = CMemTracker { budget, ..Default::default() };
        assert_eq!(output_row_cap(tracker.budget, 4096), rows);
        assert_eq!(output_row_cap(tracker.budget, 512), 512);
        assert_eq!(merge_derived_dicts(&dicts, lookup_dict_budget(&tracker)).is_some(), fits);
    }
}
