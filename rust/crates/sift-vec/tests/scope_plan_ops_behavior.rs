//! Unit tests for `sift_vec::scope_plan` covering spec codec, input layout, and path costing.

use sift_vec::scope_plan::spec_codec::{InputLayoutError, InputLayoutParams, compute_input_layout};

#[test]
fn input_layout_computes_and_validates_slices() {
    let p = InputLayoutParams {
        nperiods: 2,
        ndim_joins: 1,
        key_rel: true,
        has_member_rel: true,
        nlookups: 2,
        key_given: true,
        nlo: 1,
        nhi: 1,
        n_sets: 1,
        n_dim_nulls: 2,
        n_dim_flt_nulls: 1,
        n_lookup_nulls: 3,
        topk: false,
        limit: 0,
        offset: 0,
        has_member_cover: true,
        scan: false,
        n_ps: 6,
        n_exprs: 13,
    };
    let l = compute_input_layout(p).expect("valid layout");
    assert_eq!(l.ps_dim_joins, (1, 1));
    assert_eq!(l.ps_key_rel, 2);
    assert_eq!(l.ps_member_rel, 3);
    assert_eq!(l.ps_lookups, (4, 2));
    assert_eq!(l.expr_key, 0);
    assert_eq!(l.expr_lo, (1, 2));
    assert_eq!(l.expr_hi, (3, 2));
    assert_eq!(l.expr_dim_sets, (5, 1));
    assert_eq!(l.expr_dim_nulls, (6, 2));
    assert_eq!(l.expr_dim_flt_nulls, (8, 1));
    assert_eq!(l.expr_lookup_nulls, (9, 3));
    assert_eq!(l.expr_member_cover, 12);
    assert_eq!(l.n_exprs, 13);

    assert_eq!(
        compute_input_layout(InputLayoutParams { n_ps: 5, ..p }).unwrap_err(),
        InputLayoutError::PsMismatch { actual: 5, expected: 6 }
    );
    assert_eq!(
        compute_input_layout(InputLayoutParams { n_exprs: 12, ..p }).unwrap_err(),
        InputLayoutError::ExprMismatch { actual: 12, expected: 13 }
    );
    let scan_ok = compute_input_layout(InputLayoutParams { scan: true, n_exprs: 10, ..p }).expect("scan tail");
    assert_eq!(scan_ok.expr_scan_params, (7, 3));
    assert_eq!(
        compute_input_layout(InputLayoutParams { scan: true, n_exprs: 3, ..p }).unwrap_err(),
        InputLayoutError::ScanExprTooSmall { actual: 3, prefix: 7 }
    );
}

#[test]
fn read_price_partial_month_distinct_costing() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};

    let base = ReadPriceIn {
        cold: 0.0,
        parts: 0.0,
        sum_pages: 16_256.0,
        fact_pages: 25_000.0,
        nkeys: 1.0,
        nperiods: 0,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        random_page_cost: 4.0,
        has_key_state: true,
        published: true,
        dirty_members: 0,
        dirty_lookup_pages: 0.0,
        member_ndv: 200.0,
        topk: false,
        want_dist_days: false,
        dist_day_members: 0.0,
        dist_day_periods: 0,
    };
    let (st, cal_tot) = read_price_compute(base);
    assert_eq!(st, 0.0);
    assert!((cal_tot - 1.0).abs() < 1e-9);

    let mut large = base;
    large.want_dist_days = true;
    large.dist_day_members = 19_141.0;
    let (_, warm_tot) = read_price_compute(large);
    assert!(warm_tot > 2_000.0 && warm_tot < 10_000.0, "warm_tot={warm_tot}");

    large.cold = 1.0;
    let (_, cold_tot) = read_price_compute(large);
    assert!(cold_tot > warm_tot && cold_tot < 10_000.0, "cold_tot={cold_tot}");

    let mut small = base;
    small.want_dist_days = true;
    small.dist_day_members = 5.0;
    let (_, small_tot) = read_price_compute(small);
    assert!(small_tot < 100.0, "small_tot={small_tot}");

    let mut tiny_sum = base;
    tiny_sum.sum_pages = 8.0;
    tiny_sum.want_dist_days = true;
    tiny_sum.dist_day_members = 500.0;
    let (_, tiny_tot) = read_price_compute(tiny_sum);
    assert!(tiny_tot < 1_300.0, "tiny_tot={tiny_tot}");
}
