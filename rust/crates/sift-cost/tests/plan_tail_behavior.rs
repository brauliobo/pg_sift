use sift_cost::plan_tail::adaptive_keys::{compute_adaptive_threshold, compute_forced_scan_work};
use sift_cost::plan_tail::order_plan::ordered_copy_costs;
use sift_cost::plan_tail::prednorm::escape_like_infix;
use sift_cost::plan_tail::rows_topn::{
    TopnRowsPathPricesArgs, topn_heap_cost, topn_incremental_sort_first_input,
    topn_rows_path_prices, topn_rows_sizing, window_is_whole_set,
};

#[test]
fn adaptive_threshold_and_forced_scan_work() {
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 50.0),
        None
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 110.0),
        Some(5)
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 10.0, 60.5),
        Some(1)
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 0.001, 5000.0),
        None
    );
    assert_eq!(
        compute_adaptive_threshold(100.0, 20.0, 2.0, 0.0, 500.0),
        None
    );

    let inside = compute_forced_scan_work(25.0, 15.0, 10.0, true);
    assert!((inside - (5.0 * 1e6 + 10.0)).abs() < 1e-6);
    let outside = compute_forced_scan_work(30.0, 5.0, 10.0, false);
    assert!((outside - (5.0 * 1e6 + 15.0)).abs() < 1e-6);
}

#[test]
fn like_escape_handles_wildcards_and_backslashes() {
    assert_eq!(escape_like_infix(b"abc"), b"%abc%");
    assert_eq!(escape_like_infix(b"a%b_c\\d"), b"%a\\%b\\_c\\\\d%");
    assert_eq!(escape_like_infix(b""), b"%%");
}

#[test]
fn ordered_copy_costs_respects_force_scale_and_floors_total() {
    let (st, tot) = ordered_copy_costs(100.0, 160.0, 170.0, 1000.0, 10.0, 0.01, 1.0);
    assert!((st - 150.0).abs() < 1e-9);
    assert!((tot - 150.0).abs() < 1e-9);

    let (st_f, tot_f) = ordered_copy_costs(100.0, 150.0, 200.0, 100.0, 0.0, 0.01, 1e-6);
    assert!((st_f - (100.0 + 50.0 * 1e-6)).abs() < 1e-12);
    assert!((tot_f - (100.0 + 99.0 * 1e-6)).abs() < 1e-12);
}

#[test]
fn topn_rows_cost_and_sizing_formulas() {
    assert!(window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x100
    ));
    assert!(window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x02 | 0x400
    ));
    assert!(!window_is_whole_set(
        true,
        false,
        false,
        false,
        0x20 | 0x100
    ));
    assert!(!window_is_whole_set(
        false,
        false,
        false,
        false,
        0x20 | 0x100 | 0x08000
    ));

    let normal = topn_heap_cost(false, 0.0025, 15.0, 1000.0);
    let worst = topn_heap_cost(true, 0.0025, 15.0, 1000.0);
    assert!(worst > normal * 2.0);

    let (b, k, p, t) = topn_rows_sizing(20, 1000.0, 5.0, false, 10.0);
    assert_eq!((b, k, p, t), (20.0, 20.0, 15.0, 0.0));
    let (bt, kt, pt, tt) = topn_rows_sizing(20, 1000.0, 5.0, true, 10.0);
    assert_eq!((bt, kt, pt, tt), (20.0, 120.0, 15.0, 100.0));

    let (scan, st, tot) = topn_rows_path_prices(TopnRowsPathPricesArgs {
        base_scan: 10.0,
        unnest_exists_cost: 4.0,
        key_share: 0.5,
        has_tests_no_dims: true,
        order_cost: 5.0,
        sort_exprs_cost: 3.0,
        fetch_unit: 0.1,
        bound: 20.0,
        kept: 30.0,
        target_startup: 1.0,
        target_per_tuple: 0.01,
        cpu_tuple_cost: 0.01,
        winner_fetch_cost: 2.0,
        dims_startup: 4.0,
        dims_total: 6.0,
    });
    assert!((scan - 22.0).abs() < 1e-9);
    assert!((st - 26.0).abs() < 1e-9);
    assert!((tot - (22.0 + 0.02 * 30.0 + 2.0 + 6.0)).abs() < 1e-9);

    let (fr, fi) = topn_incremental_sort_first_input(10.0, 110.0, 100.0, 25.0);
    assert!((fr - 25.0).abs() < 1e-9);
    assert!((fi - 35.0).abs() < 1e-9);
}
