#![cfg(feature = "host-pg")]

#[test]
fn vacuum_adds_kept_and_removed_rows_to_separate_counters() {
    use sift_pg_bm25::liveness::VacuumCounts;
    let mut stats = sift_pg_sys::pg::IndexBulkDeleteResult {
        num_pages: 0,
        estimated_count: false,
        num_index_tuples: 5.0,
        tuples_removed: 1.0,
        pages_newly_deleted: 0,
        pages_deleted: 0,
        pages_free: 0,
    };
    VacuumCounts { kept: 17, removed: 3 }.add_to(&mut stats);
    assert_eq!((stats.num_index_tuples, stats.tuples_removed), (22.0, 4.0));
}
