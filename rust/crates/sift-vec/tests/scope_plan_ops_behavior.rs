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
        ..Default::default()
    };
    let (st, cal_tot) = read_price_compute(base);
    assert_eq!(st, 0.0);
    assert!((cal_tot - 1.0).abs() < 1e-9);

    for (members, pages, periods, cold, expected) in [
        (5.0, 16_256.0, 1, 0.0, 31.0),
        (512.0, 16_256.0, 1, 0.0, 3_073.0),
        (513.0, 16_256.0, 1, 0.0, 3_079.0),
        (2_887.0, 6_353.0, 1, 0.0, 13_571.5),
        (4_800.0, 895.0, 1, 0.0, 12_896.0),
        (4_800.0, 895.0, 2, 0.0, 25_791.0),
        (4_800.0, 895.0, 1, 1.0, 15_588.0),
    ] {
        let (startup, total) = read_price_compute(ReadPriceIn {
            want_dist_days: true,
            dist_day_members: members,
            dist_day_periods: periods,
            sum_pages: pages,
            cold,
            ..base
        });
        assert_eq!((startup, total), (0.0, expected), "{members} members, {periods} periods, cold={cold}");
    }
}

#[test]
fn partial_month_map_distinct_prefers_the_cheaper_path() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};

    let price = |members, pages| {
        read_price_compute(ReadPriceIn {
            sum_pages: pages,
            nkeys: 1.0,
            nperiods: 1,
            cpu_operator_cost: 0.0025,
            random_page_cost: 4.0,
            want_dist_days: true,
            dist_day_members: members,
            dist_day_periods: 1,
            ..Default::default()
        })
        .1
    };
    let few_repeats = price(4_800.0, 895.0);
    let skew = price(2_887.0, 6_353.0);
    for (days, few_scan, skew_scan, use_summary) in [
        (1, 6_744.49, 16_332.89, false),
        (3, 8_449.99, 17_232.85, false),
        (7, 11_860.99, 19_032.79, false),
        (14, 16_977.49, 22_182.55, true),
        (21, 22_147.29, 26_078.35, true),
    ] {
        assert_eq!(few_repeats < few_scan, use_summary, "{days} days");
        assert!(skew < skew_scan, "{days} days");
    }
}

#[test]
fn member_masks_charge_granules_and_bins_once_across_periods() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};

    let input = ReadPriceIn {
        cpu_operator_cost: 0.0025,
        random_page_cost: 4.0,
        sum_pages: 4000.0,
        dist_day_members: 4.0,
        mask_granules: 5,
        map_slots: 77,
        dimension_bins: 300.0,
        nperiods: 2,
        ..Default::default()
    };
    let cost = |i| read_price_compute(i).1;
    let work = |i: ReadPriceIn| cost(i) - cost(ReadPriceIn { mask_granules: 0, ..i });
    for doubled in [
        ReadPriceIn { dist_day_members: 12.0, ..input },
        ReadPriceIn { mask_granules: 13, ..input },
        ReadPriceIn { dimension_bins: 600.0, ..input },
        ReadPriceIn { map_slots: 154, ..input },
    ] {
        assert_eq!(work(doubled), 2.0 * work(input));
    }
    assert_eq!(work(input), work(ReadPriceIn { nperiods: 1, ..input }));
    let whole = ReadPriceIn { section_pages: 128.0, whole_months: 2, ..input };
    let edge = ReadPriceIn { want_dist_days: true, dist_day_periods: 1, ..whole };
    assert!(cost(whole) > cost(input));
    assert!(cost(edge) > cost(whole));
    assert!(cost(edge) > cost(ReadPriceIn { section_pages: 32.0, ..edge }));
    assert!(cost(ReadPriceIn { dist_day_periods: 2, ..edge }) > cost(edge));
}

#[test]
fn a_member_day_mask_is_read_once_for_all_requested_slots() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};
    let one = ReadPriceIn {
        dist_day_members: 600.0,
        dist_day_periods: 2,
        want_dist_days: true,
        shared_day_mask: true,
        sum_pages: 4000.0,
        section_pages: 360.0,
        map_slots: 1,
        cpu_operator_cost: 0.0025,
        random_page_cost: 4.0,
        ..Default::default()
    };
    let cost = |i| read_price_compute(i).1;
    let twice = ReadPriceIn { dist_day_members: 1200.0, ..one };
    assert_eq!(cost(twice) - cost(one), 600.0 * 2.0 * one.cpu_operator_cost);
    for slots in [1, 3, 8, 77] {
        let shared = ReadPriceIn { map_slots: slots, ..one };
        assert_eq!(cost(shared), cost(one));
        assert!(cost(ReadPriceIn { shared_day_mask: false, ..shared }) > cost(shared));
    }
}

#[test]
fn a_scalar_projection_still_merges_the_stored_bucket_counts() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};
    let leaf = ReadPriceIn {
        dist_day_members: 4.0,
        mask_granules: 5,
        dimension_bins: 80.0,
        map_slots: 1,
        mask_measures: 79,
        bin_measures: 77,
        cpu_operator_cost: 0.0025,
        ..Default::default()
    };
    let price = |i| read_price_compute(i).1;
    assert_eq!(price(leaf), price(ReadPriceIn { map_slots: 77, ..leaf }));
    let plain = price(ReadPriceIn { bin_measures: 0, ..leaf });
    assert!((price(leaf) - plain - 8.0 * 80.0 * 77.0 * 5.0 * leaf.cpu_operator_cost).abs() < 1e-9);
}

#[test]
fn dimension_distinct_rebuilds_only_cut_months() {
    use sift_vec::scope_plan::path_engine::{ReadPriceIn, read_price_compute};
    let input = ReadPriceIn {
        slice_rows: 20_000,
        mask_granules: 5,
        want_dist_days: true,
        dist_day_periods: 4,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        section_pages: 200.0,
        map_slots: 70,
        dist_day_members: 15.0,
        ..Default::default()
    };
    let price = |i| read_price_compute(i).1;
    let edges = |i: ReadPriceIn| price(i) - price(ReadPriceIn { dist_day_periods: 0, ..i });
    assert_eq!(edges(input), 4.0 * (50.0 + 5.0 * 0.5));
    assert_eq!(edges(input), edges(ReadPriceIn { whole_months: 2, ..input }));
    assert_eq!(edges(input), 2.0 * edges(ReadPriceIn { dist_day_periods: 2, ..input }));
}
