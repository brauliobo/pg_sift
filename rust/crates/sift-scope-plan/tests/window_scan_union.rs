//! Unit tests for `sift_scope_plan::{window_core, scan_core, union_probe_core}`.

use sift_scope_plan::scan_core::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_MAX, SAGG_MIN, SAGG_SUM, ScanGroupCell, ScanRunVerdict, ScanSerialReason, ScanWeightMode,
    build_extra_sel, decrement_weights, eval_scan_groups, fmix64, fold_agg_plan,
    member_pairs_count, scale_fsum_cols, scale_i64_to_i128, scan_begin_parallel_cfg,
    scan_run_verdict, scan_spec_scalable, scan_weight_mode, sorted_member_contains,
    source_scan_price, use_hash_filter, weigh_rows_sorted, weight_capacity,
    weight_table_lookup_byval,
};
use sift_scope_plan::union_probe_core::{
    FN_INT2EQ, FN_INT4EQ, FN_INT8EQ, JT_INNER, JT_SEMI, JT_UNIQUE_INNER, JT_UNIQUE_OUTER, OID_INT2,
    OID_INT4, OID_INT8, ScopeIndexOidCache, UnionProbeMemoCache, UnionProbeMemoEntry,
    check_union_probe_cost, estimate_union_probe_rows, find_index_attno, i64_eq_func,
    i64_fits_type, orient_union_semi_join, plan_pair_probe,
};
use sift_scope_plan::window_core::{
    BOUND_UTC_ONLY, BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL,
    FN_DATE_MI_INTERVAL, FN_DATE_PL_INTERVAL, FN_DATE_TIMESTAMP, FN_DATE_TIMESTAMPTZ,
    FN_INTERVAL_PL_TIMESTAMP, FN_TIMESTAMPTZ_PL_INTERVAL, GRAIN_DAY, GRAIN_MONTH, GRAIN_QUARTER,
    GRAIN_WEEK, GRAIN_YEAR, OID_DATE, OID_TIMESTAMP, OID_TIMESTAMPTZ, PG_DATEVAL_NOBEGIN,
    PG_DATEVAL_NOEND, PG_DT_NOBEGIN, PG_DT_NOEND, USECS_PER_DAY, WindowBoundItem,
    classify_month_group, classify_period_interval_op, date_plus_one, eval_range_bounds,
    normalize_interval, parse_time_grain, pg_days_to_ymd, pg_ymd_to_days, shift_ts_safe,
    time_type_ok, ts_is_month_start, ts_unit_bounds, unwrap_date_cast_bound,
    unwrap_date_trunc_bound, windows_whole_units,
};

#[test]
fn window_calendar_and_interval_math() {
    assert!(time_type_ok(OID_DATE) && time_type_ok(OID_TIMESTAMP) && time_type_ok(OID_TIMESTAMPTZ));
    assert!(!time_type_ok(OID_INT8));
    assert_eq!(parse_time_grain("MONTH"), Some(GRAIN_MONTH));
    assert_eq!(parse_time_grain("Quarter"), Some(GRAIN_QUARTER));
    assert_eq!(parse_time_grain("year"), Some(GRAIN_YEAR));
    assert_eq!(parse_time_grain("day"), Some(GRAIN_DAY));
    assert_eq!(parse_time_grain("week"), Some(GRAIN_WEEK));
    assert_eq!(parse_time_grain("hour"), None);

    assert_eq!(normalize_interval(2, 3, 4, false, true), Some((-2, -3, -4)));
    assert_eq!(normalize_interval(i32::MIN, 0, 0, false, true), None);
    assert_eq!(normalize_interval(0, 0, 0, true, false), None);

    assert_eq!(
        classify_period_interval_op(FN_DATE_TIMESTAMP, FN_DATE_MI_INTERVAL),
        Some((false, true))
    );
    assert_eq!(
        classify_period_interval_op(FN_DATE_TIMESTAMPTZ, FN_DATE_PL_INTERVAL),
        None
    );
    assert_eq!(
        classify_period_interval_op(FN_DATE_TIMESTAMPTZ, FN_TIMESTAMPTZ_PL_INTERVAL),
        Some((false, false))
    );
    assert_eq!(
        classify_period_interval_op(0, FN_INTERVAL_PL_TIMESTAMP),
        Some((true, false))
    );

    // Calendar roundtrips across key Gregorian dates including PG epoch (2000-01-01 = 0).
    for &(y, m, d, expected_days) in &[
        (2000, 1, 1, 0i64),
        (1999, 12, 31, -1),
        (1970, 1, 1, -10_957),
        (2024, 2, 29, 8_825),
        (2025, 3, 1, 9_191),
        (-4713, 11, 24, -2_451_545),
    ] {
        assert_eq!(pg_ymd_to_days(y, m, d), expected_days);
        assert_eq!(pg_days_to_ymd(expected_days), (y, m, d));
    }

    assert_eq!(date_plus_one(0), Some(1));
    assert_eq!(date_plus_one(PG_DATEVAL_NOEND), None);
    assert_eq!(date_plus_one(PG_DATEVAL_NOBEGIN), None);

    // ts_unit_bounds for day, week (Monday start; 2000-01-01 is Saturday => floor is -5 = 1999-12-27), month, quarter, year.
    let mid_day = USECS_PER_DAY / 2;
    assert_eq!(ts_unit_bounds(mid_day, GRAIN_DAY), Some((0, USECS_PER_DAY)));
    assert_eq!(
        ts_unit_bounds(0, GRAIN_WEEK),
        Some((-5 * USECS_PER_DAY, 2 * USECS_PER_DAY))
    );
    let feb15_2024 = pg_ymd_to_days(2024, 2, 15) * USECS_PER_DAY + 1234;
    let feb1_2024 = pg_ymd_to_days(2024, 2, 1) * USECS_PER_DAY;
    let mar1_2024 = pg_ymd_to_days(2024, 3, 1) * USECS_PER_DAY;
    let jan1_2024 = pg_ymd_to_days(2024, 1, 1) * USECS_PER_DAY;
    let apr1_2024 = pg_ymd_to_days(2024, 4, 1) * USECS_PER_DAY;
    let jan1_2025 = pg_ymd_to_days(2025, 1, 1) * USECS_PER_DAY;
    assert_eq!(
        ts_unit_bounds(feb15_2024, GRAIN_MONTH),
        Some((feb1_2024, mar1_2024))
    );
    assert_eq!(
        ts_unit_bounds(feb15_2024, GRAIN_QUARTER),
        Some((jan1_2024, apr1_2024))
    );
    assert_eq!(
        ts_unit_bounds(feb15_2024, GRAIN_YEAR),
        Some((jan1_2024, jan1_2025))
    );
    assert!(ts_is_month_start(feb1_2024));
    assert!(!ts_is_month_start(feb15_2024));

    // shift_ts_safe month-end clamping (Jan 31 + 1 month -> Feb 29 in leap year 2024, Feb 28 in 2025).
    let jan31_2024 = pg_ymd_to_days(2024, 1, 31) * USECS_PER_DAY;
    let feb29_2024 = pg_ymd_to_days(2024, 2, 29) * USECS_PER_DAY;
    let jan31_2025 = pg_ymd_to_days(2025, 1, 31) * USECS_PER_DAY;
    let feb28_2025 = pg_ymd_to_days(2025, 2, 28) * USECS_PER_DAY;
    assert_eq!(shift_ts_safe(jan31_2024, 1, 0, 0), Some(feb29_2024));
    assert_eq!(shift_ts_safe(jan31_2025, 1, 0, 0), Some(feb28_2025));
    assert_eq!(shift_ts_safe(PG_DT_NOEND, 1, 0, 0), None);
}

#[test]
fn window_unwrap_range_and_whole_units() {
    let dc_eq = unwrap_date_cast_bound(BT_EQUAL, true, false, 100);
    assert!(
        dc_eq.ok && dc_eq.new_strat == BT_GREATER_EQUAL && dc_eq.has_hi && dc_eq.hi_date == 101
    );
    let dc_le = unwrap_date_cast_bound(BT_LESS_EQUAL, true, false, 100);
    assert!(
        dc_le.ok
            && dc_le.new_strat == BT_LESS
            && dc_le.replace_rhs_with_date
            && dc_le.new_rhs_date == 101
    );

    let jan1 = pg_ymd_to_days(2024, 1, 1) * USECS_PER_DAY;
    let feb1 = pg_ymd_to_days(2024, 2, 1) * USECS_PER_DAY;
    let dt_eq = unwrap_date_trunc_bound(
        2,
        OID_TIMESTAMPTZ,
        OID_TIMESTAMPTZ,
        jan1,
        GRAIN_MONTH,
        BT_EQUAL,
        false,
    );
    assert!(
        dt_eq.ok && dt_eq.lo_val == jan1 && dt_eq.lo_strat == (BT_GREATER_EQUAL | BOUND_UTC_ONLY)
    );
    assert!(dt_eq.has_hi && dt_eq.hi_val == feb1 && dt_eq.hi_strat == (BT_LESS | BOUND_UTC_ONLY));

    let dt_utc = unwrap_date_trunc_bound(
        3,
        OID_TIMESTAMPTZ,
        OID_TIMESTAMPTZ,
        jan1,
        GRAIN_MONTH,
        BT_GREATER,
        true,
    );
    assert!(dt_utc.ok && dt_utc.lo_val == feb1 && dt_utc.lo_strat == BT_GREATER_EQUAL);

    let rng = eval_range_bounds(true, false, false, true, 10, false, true, 20);
    assert!(rng.ok && !rng.is_empty && rng.lo == 10 && rng.hi == 21 && rng.hi_strat == BT_LESS);
    let rng_inf = eval_range_bounds(false, false, true, false, 0, true, false, 0);
    assert!(
        rng_inf.ok
            && rng_inf.lo == PG_DT_NOBEGIN
            && rng_inf.hi == PG_DT_NOEND
            && rng_inf.hi_strat == BT_LESS_EQUAL
    );

    let lo_b = [WindowBoundItem {
        is_const: true,
        is_null: false,
        btype: OID_TIMESTAMP,
        val: jan1,
        strat: BT_GREATER_EQUAL,
    }];
    let hi_b = [WindowBoundItem {
        is_const: true,
        is_null: false,
        btype: OID_TIMESTAMP,
        val: feb1,
        strat: BT_LESS,
    }];
    assert!(windows_whole_units(
        true,
        GRAIN_MONTH,
        1,
        1,
        1,
        OID_TIMESTAMP,
        &lo_b,
        &hi_b
    ));
    let mid_hi = [WindowBoundItem {
        is_const: true,
        is_null: false,
        btype: OID_TIMESTAMP,
        val: jan1 + USECS_PER_DAY,
        strat: BT_LESS,
    }];
    assert!(!windows_whole_units(
        true,
        GRAIN_MONTH,
        1,
        1,
        1,
        OID_TIMESTAMP,
        &lo_b,
        &mid_hi
    ));

    assert_eq!(
        classify_month_group(
            3,
            false,
            false,
            OID_TIMESTAMPTZ,
            OID_TIMESTAMPTZ,
            false,
            false,
            false,
            GRAIN_MONTH
        ),
        Some((true, true))
    );
    assert_eq!(
        classify_month_group(
            2,
            false,
            false,
            OID_TIMESTAMP,
            OID_DATE,
            false,
            true,
            true,
            GRAIN_DAY
        ),
        None
    );
}

#[test]
fn scan_core_weights_batch_and_costing() {
    assert_eq!(
        scan_weight_mode(SAGG_MIN, false, true),
        ScanWeightMode::Idempotent
    );
    assert_eq!(
        scan_weight_mode(SAGG_MAX, true, true),
        ScanWeightMode::Idempotent
    );
    assert_eq!(
        scan_weight_mode(SAGG_COUNT_DISTINCT, false, false),
        ScanWeightMode::Idempotent
    );
    assert_eq!(
        scan_weight_mode(SAGG_GROUPING, false, false),
        ScanWeightMode::Idempotent
    );
    assert_eq!(
        scan_weight_mode(SAGG_BOOL_AND, false, false),
        ScanWeightMode::Idempotent
    );
    assert_eq!(
        scan_weight_mode(SAGG_COUNT_STAR, false, true),
        ScanWeightMode::Scalable
    );
    assert_eq!(
        scan_weight_mode(SAGG_SUM, false, true),
        ScanWeightMode::Scalable
    );
    assert_eq!(scan_weight_mode(SAGG_SUM, true, true), ScanWeightMode::Loop);
    assert_eq!(
        scan_weight_mode(SAGG_AVG, true, false),
        ScanWeightMode::Scalable
    );

    assert!(scan_spec_scalable(
        &[SAGG_COUNT, SAGG_SUM, SAGG_MIN],
        &[false, false, true],
        true
    ));
    assert!(!scan_spec_scalable(
        &[SAGG_COUNT, SAGG_SUM],
        &[false, true],
        true
    ));
    assert_eq!(
        fold_agg_plan(&[SAGG_MIN, SAGG_MAX], &[false, false], true, true),
        (false, true)
    );
    assert_eq!(
        fold_agg_plan(&[SAGG_COUNT, SAGG_SUM], &[false, true], true, true),
        (true, false)
    );

    // Contiguous & sparse sorted member lookups.
    assert!(sorted_member_contains(&[10, 11, 12, 13], 12));
    assert!(!sorted_member_contains(&[10, 11, 12, 13], 14));
    assert!(sorted_member_contains(&[5, 20, 100], 20));
    assert!(!sorted_member_contains(&[5, 20, 100], 21));

    // Open-addressed byval lookup table.
    let mask = 7u32;
    let mut mem = [0u64; 8];
    let mut cnt = [0u32; 8];
    let slot = (fmix64(42) as u32 & mask) as usize;
    mem[slot] = 42;
    cnt[slot] = 3;
    assert_eq!(weight_table_lookup_byval(&mem, &cnt, mask, 42), 3);
    assert_eq!(weight_table_lookup_byval(&mem, &cnt, mask, 99), 0);

    // Batch weigh + extra sel + decrement.
    let sorted = [10i64, 20, 30];
    let vals = [10i64, 15, 20, 30];
    let bs_mask = [0b1111u64];
    let valid = [0b1101u64]; // row 1 invalid, row 2 valid (20), row 3 valid (30)
    let mut w = [0u32; 4];
    let mut act = [0u64; 1];
    let (na, mw) = weigh_rows_sorted(
        &sorted,
        4,
        &bs_mask,
        false,
        &valid,
        &vals,
        &[],
        &mut w,
        &mut act,
    );
    assert_eq!((na, mw, act[0]), (3, 1, 0b1101));

    w[0] = 3;
    w[2] = 1;
    w[3] = 2;
    let mut extra = [0u64; 1];
    let (ena, last_r) = build_extra_sel(4, &act, &w, &mut extra);
    assert_eq!((ena, last_r, extra[0]), (2, 3, 0b1001));
    let mut na_mut = 3u16;
    decrement_weights(4, &mut w, &mut act, &mut na_mut);
    assert_eq!((na_mut, act[0], w[0], w[2], w[3]), (2, 0b1001, 2, 0, 1));

    assert_eq!(member_pairs_count(3, Some(&[2, 5, 1])), 8);
    assert_eq!(member_pairs_count(4, None), 4);
    assert!(use_hash_filter(false, false, true, 1000, 500));
    assert_eq!(weight_capacity(10, true, false, true, false, 10), 32);
    assert_eq!(weight_capacity(10, false, false, true, false, 10), 0);

    let p = source_scan_price(
        10, true, 20, 100, 2.0, 10.0, 1000.0, 1.0, 500.0, 0.5, 2.0, true, 0, false, false, false,
        0.0,
    );
    // ndv share = 10/1000 = 0.01 < 20/100 = 0.2 -> 1 + 0.01*500 + 2*0.5 + 2 = 9.0
    assert!((p - 9.0).abs() < 1e-9);

    assert_eq!(
        scan_run_verdict(true, 100, 64, false, 0, 1024, 1.0, 10.0, 10.0, 10),
        ScanRunVerdict::TooManyKeys
    );
    let cells = [ScanGroupCell {
        members_n: 5,
        pairs: 5,
        over_mem: false,
        bytes: 64,
        price: 5.0,
    }];
    assert_eq!(
        eval_scan_groups(false, 1, 64, 1024, 10.0, 5.0, 1.0, &cells),
        (5, ScanRunVerdict::RunScan)
    );
    assert_eq!(
        scan_begin_parallel_cfg(2, true, 4),
        (ScanSerialReason::MultiPartition, 0)
    );
    assert_eq!(scale_i64_to_i128(-3, 4), ((-12i128) as u64, -1));
    let mut cols = [2, -3, 5];
    scale_fsum_cols(&mut cols, 4);
    assert_eq!(cols, [8, -12, 20]);
}

#[test]
fn union_probe_core_caches_and_costing() {
    assert_eq!(i64_eq_func(OID_INT2), FN_INT2EQ);
    assert_eq!(i64_eq_func(OID_INT4), FN_INT4EQ);
    assert_eq!(i64_eq_func(OID_INT8), FN_INT8EQ);
    assert!(i64_fits_type(32767, OID_INT2) && !i64_fits_type(40000, OID_INT2));
    assert_eq!(find_index_attno(&[3, 1], 1), 2);

    let pp = plan_pair_probe(&[3, 1], 1, 99, OID_INT8, 3, 7, OID_INT4);
    assert!(pp.ok && pp.att0 == 1 && pp.val0 == 7 && pp.att1 == 2 && pp.val1 == 99);
    assert!(!plan_pair_probe(&[3, 1], 1, 40000, OID_INT2, 3, 7, OID_INT4).ok);

    let o1 = orient_union_semi_join(JT_UNIQUE_INNER, true, false, true, false);
    assert!(o1.ok && o1.swap_sides && o1.need_unique_outer);
    let o19 = orient_union_semi_join(JT_UNIQUE_OUTER, false, true, true, true);
    assert!(o19.ok && !o19.swap_sides && !o19.need_unique_outer);
    let o2 = orient_union_semi_join(JT_SEMI, false, true, false, true);
    assert!(o2.ok && !o2.swap_sides && !o2.need_unique_outer);
    assert!(!orient_union_semi_join(JT_INNER, false, false, false, false).ok);

    assert!(check_union_probe_cost(50.0, 10000.0, 5000.0, 1.0, 0.005, 0.0025).is_some());
    assert!(check_union_probe_cost(2500.0, 10000.0, 5000.0, 1.0, 0.005, 0.0025).is_none());
    assert_eq!(estimate_union_probe_rows(100.0, 1000.0, 5.0, true), 100.0);
    assert_eq!(estimate_union_probe_rows(100.0, 1000.0, 5.0, false), 50.0);

    let mut ixc = ScopeIndexOidCache::new();
    assert_eq!(ixc.get(999), None);
    ixc.set(999, &[10, 20]);
    assert_eq!(ixc.get(999), Some(&[10u32, 20][..]));
    assert_eq!(ixc.get(888), None);
    ixc.invalidate();
    assert_eq!(ixc.get(999), None);

    let mut memo = UnionProbeMemoCache::new();
    let e = UnionProbeMemoEntry {
        inval: 7,
        cid: 2,
        matched: true,
        scope_ix: 100,
        scope_ord: 1,
        target_key: 42,
        key_type: OID_INT8,
        via_rel: 200,
    };
    memo.put(1, 0x1000, e);
    assert_eq!(memo.get(1, 0x1000, 7, 2), Some(e));
    assert_eq!(memo.get(1, 0x1000, 8, 2), None);
    assert_eq!(memo.get(2, 0x1000, 7, 2), None);
}
