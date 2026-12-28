//! Unit tests for `sift_scope_plan::{window_core, scan_core, union_probe_core}`.

use sift_scope_plan::scan::SAGG_AVG;
use sift_scope_plan::scan::SAGG_BOOL_AND;
use sift_scope_plan::scan::SAGG_COUNT;
use sift_scope_plan::scan::SAGG_COUNT_DISTINCT;
use sift_scope_plan::scan::SAGG_COUNT_STAR;
use sift_scope_plan::scan::SAGG_GROUPING;
use sift_scope_plan::scan::SAGG_MAX;
use sift_scope_plan::scan::SAGG_MIN;
use sift_scope_plan::scan::SAGG_SUM;
use sift_scope_plan::scan::ScanGroupCell;
use sift_scope_plan::scan::ScanRunVerdict;
use sift_scope_plan::scan::ScanSerialReason;
use sift_scope_plan::scan::ScanWeightMode;
use sift_scope_plan::scan::build_extra_sel;
use sift_scope_plan::scan::decrement_weights;
use sift_scope_plan::scan::fmix64;
use sift_scope_plan::scan::fold_agg_plan;
use sift_scope_plan::scan::member_pairs_count;
use sift_scope_plan::scan::scale_fsum_cols;
use sift_scope_plan::scan::scale_i64_to_i128;
use sift_scope_plan::scan::scan_begin_parallel_cfg;
use sift_scope_plan::scan::scan_spec_scalable;
use sift_scope_plan::scan::scan_weight_mode;
use sift_scope_plan::scan::sorted_member_contains;
use sift_scope_plan::scan::use_hash_filter;
use sift_scope_plan::scan::weight_capacity;
use sift_scope_plan::scan::{EvalScanGroupsArgs, eval_scan_groups};
use sift_scope_plan::scan::{ScanRunVerdictArgs, scan_run_verdict};
use sift_scope_plan::scan::{SourceScanPriceArgs, source_scan_price};
use sift_scope_plan::scan::{WeighRowsSortedArgs, weigh_rows_sorted};
use sift_scope_plan::union_probe::FN_INT2EQ;
use sift_scope_plan::union_probe::FN_INT4EQ;
use sift_scope_plan::union_probe::FN_INT8EQ;
use sift_scope_plan::union_probe::JT_INNER;
use sift_scope_plan::union_probe::JT_SEMI;
use sift_scope_plan::union_probe::JT_UNIQUE_INNER;
use sift_scope_plan::union_probe::JT_UNIQUE_OUTER;
use sift_scope_plan::union_probe::OID_INT2;
use sift_scope_plan::union_probe::OID_INT4;
use sift_scope_plan::union_probe::OID_INT8;
use sift_scope_plan::union_probe::ScopeIndexOidCache;
use sift_scope_plan::union_probe::UnionProbeMemoCache;
use sift_scope_plan::union_probe::UnionProbeMemoEntry;
use sift_scope_plan::union_probe::check_union_probe_cost;
use sift_scope_plan::union_probe::estimate_union_probe_rows;
use sift_scope_plan::union_probe::find_index_attno;
use sift_scope_plan::union_probe::i64_eq_func;
use sift_scope_plan::union_probe::i64_fits_type;
use sift_scope_plan::union_probe::orient_union_semi_join;
use sift_scope_plan::union_probe::plan_pair_probe;
use sift_scope_plan::window::BOUND_UTC_ONLY;
use sift_scope_plan::window::BT_EQUAL;
use sift_scope_plan::window::BT_GREATER;
use sift_scope_plan::window::BT_GREATER_EQUAL;
use sift_scope_plan::window::BT_LESS;
use sift_scope_plan::window::BT_LESS_EQUAL;
use sift_scope_plan::window::FN_DATE_MI_INTERVAL;
use sift_scope_plan::window::FN_DATE_PL_INTERVAL;
use sift_scope_plan::window::FN_DATE_TIMESTAMP;
use sift_scope_plan::window::FN_DATE_TIMESTAMPTZ;
use sift_scope_plan::window::FN_INTERVAL_PL_TIMESTAMP;
use sift_scope_plan::window::FN_TIMESTAMPTZ_PL_INTERVAL;
use sift_scope_plan::window::GRAIN_DAY;
use sift_scope_plan::window::GRAIN_MONTH;
use sift_scope_plan::window::GRAIN_QUARTER;
use sift_scope_plan::window::GRAIN_WEEK;
use sift_scope_plan::window::GRAIN_YEAR;
use sift_scope_plan::window::OID_DATE;
use sift_scope_plan::window::OID_TIMESTAMP;
use sift_scope_plan::window::OID_TIMESTAMPTZ;
use sift_scope_plan::window::PG_DATEVAL_NOBEGIN;
use sift_scope_plan::window::PG_DATEVAL_NOEND;
use sift_scope_plan::window::PG_DT_NOBEGIN;
use sift_scope_plan::window::PG_DT_NOEND;
use sift_scope_plan::window::USECS_PER_DAY;
use sift_scope_plan::window::WindowBoundItem;
use sift_scope_plan::window::classify_period_interval_op;
use sift_scope_plan::window::date_plus_one;
use sift_scope_plan::window::normalize_interval;
use sift_scope_plan::window::parse_time_grain;
use sift_scope_plan::window::pg_days_to_ymd;
use sift_scope_plan::window::pg_ymd_to_days;
use sift_scope_plan::window::shift_ts_safe;
use sift_scope_plan::window::time_type_ok;
use sift_scope_plan::window::ts_is_month_start;
use sift_scope_plan::window::ts_unit_bounds;
use sift_scope_plan::window::unwrap_date_cast_bound;
use sift_scope_plan::window::unwrap_date_trunc_bound;
use sift_scope_plan::window::{ClassifyMonthGroupArgs, classify_month_group};
use sift_scope_plan::window::{EvalRangeBoundsArgs, eval_range_bounds};
use sift_scope_plan::window::{WindowsWholeUnitsArgs, windows_whole_units};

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

    let rng = eval_range_bounds(EvalRangeBoundsArgs {
        is_date: true,
        empty: false,
        lo_inf: false,
        lo_inc: true,
        lo_val: 10,
        hi_inf: false,
        hi_inc: true,
        hi_val: 20,
    });
    assert!(rng.ok && !rng.is_empty && rng.lo == 10 && rng.hi == 21 && rng.hi_strat == BT_LESS);
    let rng_inf = eval_range_bounds(EvalRangeBoundsArgs {
        is_date: false,
        empty: false,
        lo_inf: true,
        lo_inc: false,
        lo_val: 0,
        hi_inf: true,
        hi_inc: false,
        hi_val: 0,
    });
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
    assert!(windows_whole_units(WindowsWholeUnitsArgs {
        ranged: true,
        grain: GRAIN_MONTH,
        nperiods: 1,
        nlo: 1,
        nhi: 1,
        time_type: OID_TIMESTAMP,
        lo_bounds: &lo_b,
        hi_bounds: &hi_b
    }));
    let mid_hi = [WindowBoundItem {
        is_const: true,
        is_null: false,
        btype: OID_TIMESTAMP,
        val: jan1 + USECS_PER_DAY,
        strat: BT_LESS,
    }];
    assert!(!windows_whole_units(WindowsWholeUnitsArgs {
        ranged: true,
        grain: GRAIN_MONTH,
        nperiods: 1,
        nlo: 1,
        nhi: 1,
        time_type: OID_TIMESTAMP,
        lo_bounds: &lo_b,
        hi_bounds: &mid_hi
    }));

    assert_eq!(
        classify_month_group(ClassifyMonthGroupArgs {
            nargs: 3,
            outer_is_date: false,
            shifted: false,
            func_res_type: OID_TIMESTAMPTZ,
            var_type: OID_TIMESTAMPTZ,
            cast_tz: false,
            has_iv_var: false,
            has_period_rel: false,
            grain: GRAIN_MONTH
        }),
        Some((true, true))
    );
    assert_eq!(
        classify_month_group(ClassifyMonthGroupArgs {
            nargs: 2,
            outer_is_date: false,
            shifted: false,
            func_res_type: OID_TIMESTAMP,
            var_type: OID_DATE,
            cast_tz: false,
            has_iv_var: true,
            has_period_rel: true,
            grain: GRAIN_DAY
        }),
        None
    );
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
