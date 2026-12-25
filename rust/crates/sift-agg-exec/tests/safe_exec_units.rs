//! Unit tests for safe Rust modules drained into `sift-agg-exec`:
//! `win::frame_math`, `win::carry`, `unnest_plan`, `bounds`, `inset`, `filter_ops`,
//! `tseries_fast` packing, and `par::derive`.

use sift_agg_exec::bounds::{
    date_apply_strat, date_or_ts_safe, date_pli_window, extract_date_field, int_narrow_by,
    int_op_parse, int_op_range, int_type_range, interval_day_bounds, parse_iso_date,
    trunc_unit_back_days, ts_apply_strat,
};
use sift_agg_exec::filter_ops::{
    SPO_EQ, SPO_GE, SPO_GT, SPO_LE, SPO_LT, SPO_NE, eval_bool_cmp_mask, eval_dict32_lut_mask,
    eval_f64_cmp_mask, eval_i32_cmp_mask, eval_i64_cmp_mask, eval_null_pred_mask, init_active_mask,
    intersect_mask_live,
};
use sift_agg_exec::inset::{
    INSET_EMPTY, inset_filter_bitmap, inset_member, inset_populate, inset_sort_dedup,
    inset_table_dims, inset_types_ok, periodic_field_window, periodic_to_char_window,
    search_key_first, text_bridge_cost, text_union_pick_arms,
};
use sift_agg_exec::par::derive::{
    extract_active_ts, fill_active_int_extract, fill_active_int_plain, gather_active_i64,
    vx_extract_one,
};
use sift_agg_exec::tseries_fast::{
    TSERIES_NULL_WORD, TSERIES_SIGN_BIT, TSeriesPackErr, tseries_extract_sel,
    tseries_pack_key_nonnull, tseries_pack_null_aware, tseries_pack_sum_nonnull,
    tseries_valid_from_isnull, tseries_window_mask,
};
use sift_agg_exec::unnest_plan::{
    DATEBIN_DAY, DATEBIN_MONTH, DATEBIN_QUARTER, DATEBIN_WEEK, DATEBIN_YEAR, MUNIT_DAY,
    MUNIT_MONTH, MUNIT_QUARTER, MUNIT_WEEK, MUNIT_YEAR, WinOrdItem, month_unit_stride,
    par_distinct_direct_slots, pg_day_to_ymd, shift_date, shift_interval_ok, sort_win_ord,
    ymd_to_pg_day,
};
use sift_agg_exec::win::carry::{
    WinCarryTable, pg_varlena_header, win_carry_type_ok, win_dict_insert_slot, win_dict_probe,
    win_dict_rehash,
};
use sift_agg_exec::win::frame_math::{
    BND_CURRENT_ROW, BND_OFFSET_FOLLOWING, BND_OFFSET_PRECEDING, BND_UNBOUNDED_FOLLOWING,
    BND_UNBOUNDED_PRECEDING, EXCL_CURRENT_ROW, EXCL_GROUP, EXCL_NONE, EXCL_TIES, FRAME_GROUPS,
    FRAME_RANGE, FRAME_ROWS, FUNC_AVG, FUNC_COUNT, FUNC_COUNT_STAR, FUNC_LAST_VALUE, FUNC_MIN,
    FUNC_NTILE, FUNC_ROW_NUMBER, FUNC_SUM, FrameDesc, MODE_WINDOW, PeerRange, cume_dist,
    effective_frame, frame_bounds, is_full_partition_agg, kth_included, last_included,
    needs_frame_buf, ntile_bucket, percent_rank, rolling_ring_bytes, rolling_ring_cap,
    row_excluded, spill_compare_fixed_rows, spill_state_code, validate_rolling_frame,
    win_func_arg_type_ok, win_func_kind_by_name, win_func_result_oid, win_spec_order_free,
};
use sift_vec::VEC_WORDS;

#[test]
fn frame_math_bounds_exclusions_and_classification() {
    let peers = [
        PeerRange { start: 0, end: 1 },
        PeerRange { start: 2, end: 4 },
        PeerRange { start: 5, end: 5 },
    ];
    let fr_rows = FrameDesc {
        mode: FRAME_ROWS,
        start_kind: BND_OFFSET_PRECEDING,
        end_kind: BND_OFFSET_FOLLOWING,
        exclude: EXCL_CURRENT_ROW,
        start_off: 1,
        end_off: 2,
    };
    assert_eq!(frame_bounds(6, &peers, fr_rows, 2, 1), (1, 4));
    assert!(row_excluded(EXCL_CURRENT_ROW, peers[1], 2, 2));
    assert!(!row_excluded(EXCL_CURRENT_ROW, peers[1], 3, 2));
    assert!(row_excluded(EXCL_GROUP, peers[1], 3, 2));
    assert!(row_excluded(EXCL_TIES, peers[1], 3, 2));
    assert!(!row_excluded(EXCL_TIES, peers[1], 2, 2));

    assert_eq!(kth_included(EXCL_NONE, peers[1], 1, 4, 2, 0), 1);
    assert_eq!(kth_included(EXCL_CURRENT_ROW, peers[1], 1, 4, 2, 1), 3);
    assert_eq!(kth_included(EXCL_GROUP, peers[1], 0, 5, 2, 2), 5);
    assert_eq!(kth_included(EXCL_TIES, peers[1], 1, 5, 3, 1), 3);
    assert_eq!(last_included(EXCL_CURRENT_ROW, peers[1], 1, 2, 2), 1);
    assert_eq!(last_included(EXCL_GROUP, peers[1], 0, 4, 2), 1);
    assert_eq!(last_included(EXCL_TIES, peers[1], 1, 4, 3), 3);

    let fr_grp = FrameDesc {
        mode: FRAME_GROUPS,
        start_kind: BND_OFFSET_PRECEDING,
        end_kind: BND_CURRENT_ROW,
        exclude: EXCL_NONE,
        start_off: 1,
        end_off: 0,
    };
    assert_eq!(frame_bounds(6, &peers, fr_grp, 3, 1), (0, 4));

    assert_eq!(ntile_bucket(5, 2, 0), 1);
    assert_eq!(ntile_bucket(5, 2, 2), 1);
    assert_eq!(ntile_bucket(5, 2, 3), 2);
    assert_eq!(percent_rank(1, 0), 0.0);
    assert!((percent_rank(5, 2) - 0.5).abs() < 1e-12);
    assert!((cume_dist(5, 2) - 0.6).abs() < 1e-12);

    assert!(needs_frame_buf(
        MODE_WINDOW,
        false,
        &[FUNC_LAST_VALUE],
        &[true]
    ));
    assert!(!needs_frame_buf(
        MODE_WINDOW,
        false,
        &[FUNC_ROW_NUMBER],
        &[false]
    ));
    assert!(needs_frame_buf(MODE_WINDOW, false, &[FUNC_SUM], &[false]));

    let full = FrameDesc {
        mode: FRAME_RANGE,
        start_kind: BND_UNBOUNDED_PRECEDING,
        end_kind: BND_UNBOUNDED_FOLLOWING,
        exclude: EXCL_NONE,
        start_off: 0,
        end_off: 0,
    };
    assert!(is_full_partition_agg(full, FUNC_SUM));
    assert!(win_spec_order_free(
        true,
        full,
        &[FUNC_SUM, FUNC_COUNT_STAR],
        &[true, true]
    ));
    assert!(!win_spec_order_free(
        true,
        full,
        &[FUNC_ROW_NUMBER],
        &[false]
    ));

    let eff = effective_frame(false, FrameDesc::default(), true, false, -2, 3);
    assert_eq!(validate_rolling_frame(eff, 100), Some((-2, 3)));
    assert_eq!(rolling_ring_cap(-2, 3, i32::MIN), 16);
    assert!(rolling_ring_bytes(FUNC_MIN, -2, 3, i32::MIN, 16) > 0);

    assert_eq!(win_func_kind_by_name(b"dense_rank"), Some(2));
    assert_eq!(win_func_kind_by_name(b"unknown"), None);
    assert_eq!(win_func_result_oid(FUNC_SUM, 23), 20);
    assert_eq!(win_func_result_oid(FUNC_SUM, 20), 1700);
    assert_eq!(win_func_result_oid(FUNC_AVG, 701), 701);
    assert_eq!(win_func_result_oid(FUNC_NTILE, 23), 23);
    assert!(win_func_arg_type_ok(FUNC_COUNT, 25));
    assert!(!win_func_arg_type_ok(FUNC_SUM, 25));

    assert_eq!(spill_state_code(false, true, 0), -2);
    assert_eq!(spill_state_code(false, false, 0), 2);
    assert_eq!(spill_state_code(false, false, 2), 1);

    let mut a = [0u8; 16];
    let mut b = [0u8; 16];
    a[8..16].copy_from_slice(&10i64.to_ne_bytes());
    b[8..16].copy_from_slice(&20i64.to_ne_bytes());
    assert!(spill_compare_fixed_rows(&a, 1, &b, 2, &[false], &[false]) < 0);
    assert!(
        spill_compare_fixed_rows(&a, 1, &b, 2, &[false], &[true]) == 0
            || spill_compare_fixed_rows(&a, 1, &b, 2, &[false], &[true]) < 0
    );
}

#[test]
fn unnest_month_shift_topn_win_ord_and_par_distinct() {
    assert_eq!(month_unit_stride(MUNIT_DAY), DATEBIN_DAY);
    assert_eq!(month_unit_stride(MUNIT_WEEK), DATEBIN_WEEK);
    assert_eq!(month_unit_stride(MUNIT_MONTH), DATEBIN_MONTH);
    assert_eq!(month_unit_stride(MUNIT_QUARTER), DATEBIN_QUARTER);
    assert_eq!(month_unit_stride(MUNIT_YEAR), DATEBIN_YEAR);

    assert!(shift_interval_ok(true, 0, 10, 2));
    assert!(!shift_interval_ok(false, 0, 10, 2));
    assert!(!shift_interval_ok(true, 1, 10, 2));

    // 2024-01-31 + 1 month -> 2024-02-29 (leap year clamping)
    let jan31_2024 = ymd_to_pg_day(2024, 1, 31) as i32;
    assert_eq!(pg_day_to_ymd(jan31_2024), (2024, 1, 31));
    let shifted = shift_date(jan31_2024, true, 0, 0, 1).unwrap();
    assert_eq!(pg_day_to_ymd(shifted), (2024, 2, 29));

    // 2023-01-31 + 1 month -> 2023-02-28 (non-leap year clamping)
    let jan31_2023 = ymd_to_pg_day(2023, 1, 31) as i32;
    let shifted2 = shift_date(jan31_2023, true, 0, 0, 1).unwrap();
    assert_eq!(pg_day_to_ymd(shifted2), (2023, 2, 28));

    let mut items = [
        WinOrdItem {
            src: 1,
            tid: 50,
            pos: 2,
        },
        WinOrdItem {
            src: 0,
            tid: 90,
            pos: 1,
        },
        WinOrdItem {
            src: 0,
            tid: 20,
            pos: 0,
        },
        WinOrdItem {
            src: 0,
            tid: 20,
            pos: 3,
        },
    ];
    sort_win_ord(&mut items);
    assert_eq!(items[0].pos, 0);
    assert_eq!(items[1].pos, 3);
    assert_eq!(items[2].pos, 1);
    assert_eq!(items[3].pos, 2);

    assert_eq!(
        par_distinct_direct_slots(10, 109, false, 1 << 20, 3, 1, 0),
        Some(100)
    );
    assert_eq!(
        par_distinct_direct_slots(10, 109, true, 1 << 20, 3, 1, 0),
        None
    );
}

#[test]
fn bounds_inset_filter_ops_carry_tseries_and_derive() {
    assert_eq!(int_op_parse(b"int48pl"), (i64::MAX, 1));
    assert_eq!(int_op_parse(b"int2mi"), (i64::from(i16::MAX), 2));
    assert_eq!(int_op_range(1, 10, 20, 1, 5, false), Some((11, 25)));
    assert_eq!(int_op_range(2, 10, 20, 10, 20, true), Some((0, 0)));
    assert_eq!(int_op_range(4, 10, 20, -1, 1, false), None);
    assert_eq!(
        int_type_range(21),
        Some((i64::from(i16::MIN), i64::from(i16::MAX)))
    );

    let (mut lo, mut hi) = (0i64, 100i64);
    int_narrow_by(8, false, 50, 60, &mut lo, &mut hi);
    assert_eq!((lo, hi), (0, 49));
    assert_eq!(parse_iso_date(b"2000-01-01"), Some(0));
    assert_eq!(
        parse_iso_date(b"2024-02-29"),
        Some(ymd_to_pg_day(2024, 2, 29) as i32)
    );
    assert_eq!(parse_iso_date(b"2023-02-29"), None);
    assert_eq!(extract_date_field("MONTH"), Some((1, 12, true)));
    assert_eq!(trunc_unit_back_days("Quarter"), 92);
    assert!(interval_day_bounds(1, 2, 0).is_some());
    assert!(date_or_ts_safe(1082, 0, true));
    assert!(!date_or_ts_safe(1082, i64::from(i32::MIN), true));
    let (mut nl, mut nh, mut dlo, mut dhi) = (false, false, -100, 100);
    date_apply_strat(
        3, 10, 20, false, false, &mut nl, &mut nh, &mut dlo, &mut dhi,
    );
    assert_eq!((nl, nh, dlo, dhi), (true, true, 10, 20));
    let (mut tlo, mut thi) = (-1000i64, 1000i64);
    ts_apply_strat(5, 50, &mut nl, &mut nh, &mut tlo, &mut thi);
    assert_eq!(tlo, 51);
    assert!(date_pli_window(false, 10).is_some());

    // InSet bloom + hash + filter
    let mut vals = vec![
        50i64,
        10,
        30,
        10,
        INSET_EMPTY,
        20,
        40,
        60,
        70,
        80,
        90,
        100,
        110,
        120,
        130,
        140,
        150,
        160,
    ];
    let n = inset_sort_dedup(&mut vals);
    vals.truncate(n);
    let (bw, tc) = inset_table_dims(n as u32);
    let mut bloom = vec![0u64; bw as usize];
    let mut table = vec![0i64; tc as usize];
    let has_empty = inset_populate(&vals, &mut bloom, &mut table);
    assert!(has_empty);
    assert!(inset_member(
        vals[0],
        vals[n - 1],
        has_empty,
        &vals,
        Some(&bloom),
        Some(&table),
        INSET_EMPTY
    ));
    assert!(inset_member(
        vals[0],
        vals[n - 1],
        has_empty,
        &vals,
        Some(&bloom),
        Some(&table),
        120
    ));
    assert!(!inset_member(
        vals[0],
        vals[n - 1],
        has_empty,
        &vals,
        Some(&bloom),
        Some(&table),
        55
    ));
    let mut out_mask = [0b1111u64];
    let data = [10i64, 55, 120, 999];
    let left = inset_filter_bitmap(
        vals[0],
        vals[n - 1],
        has_empty,
        &vals,
        Some(&bloom),
        Some(&table),
        None,
        None,
        Some(&data),
        &mut out_mask,
        4,
    );
    assert_eq!(left, 2);
    assert_eq!(out_mask[0], 0b0101);
    assert!(inset_types_ok(21, 20));
    assert!(!inset_types_ok(1082, 20));

    let (cost, touch) = text_bridge_cost(1000.0, 100.0, 0.1, 5.0, 0.01);
    assert!(cost > 5.0 && touch > 0.0 && touch <= 1.0);
    assert!(search_key_first(100.0, 0.01, 1000.0));
    let mut out_om = [0u64; 8];
    let mut idx = [0i32; 3];
    let picked = text_union_pick_arms(
        &[true, true, false],
        &[10, 5, 1],
        &[[1; 8], [2; 8], [4; 8]],
        &mut out_om,
        &mut idx,
    );
    assert_eq!(picked, Some((5, 1)));
    assert_eq!(idx[0], 1);
    assert_eq!(periodic_to_char_window(b"YYYY-MM"), (0, true));
    assert_eq!(periodic_to_char_window(b"MM-DD"), (1, false));
    assert_eq!(periodic_field_window("HOUR"), 3);

    // filter_ops
    let mut res = [0u64; VEC_WORDS];
    let words = init_active_mask(4, None, &mut res);
    let mut any = [0u64; VEC_WORDS];
    eval_i32_cmp_mask(
        words,
        true,
        None,
        &[5, 10, 15, 20],
        SPO_GE,
        15,
        &res,
        &mut any,
    );
    assert!(intersect_mask_live(words, &mut res, &any));
    assert_eq!(res[0], 0b1100);
    let mut any2 = [0u64; VEC_WORDS];
    eval_f64_cmp_mask(
        words,
        true,
        None,
        &[1.0, 2.0, 3.0, 4.0],
        SPO_LT,
        4.0,
        &res,
        &mut any2,
    );
    assert_eq!(any2[0], 0b0100);
    eval_i64_cmp_mask(words, true, None, &[1, 2, 3, 4], SPO_EQ, 3, &res, &mut any2);
    eval_bool_cmp_mask(words, true, None, &[0, 1, 1, 0], SPO_NE, 0, &res, &mut any2);
    eval_null_pred_mask(words, false, Some(&[0b0101]), None, true, &res, &mut any2);
    eval_dict32_lut_mask(
        words,
        true,
        None,
        &[0, 1, 2, 1],
        &[0, 1, 0],
        false,
        &res,
        &mut any2,
    );
    let _ = (SPO_LE, SPO_GT);

    // WinCarryTable + dict helpers
    assert!(win_carry_type_ok(23, 1));
    assert!(!win_carry_type_ok(25, 1));
    let mut carry = WinCarryTable::new(vec![0, 1], vec![23, 20], 64 * 1024);
    assert!(carry.ensure_room());
    carry.insert_slot(42, &[100, 200], &[false, true]);
    carry.insert_slot(43, &[300, 400], &[false, false]);
    let mut ov = [0usize; 2];
    let mut on = [false; 2];
    assert!(carry.take(42, &mut ov, &mut on));
    assert_eq!((ov, on), ([100, 200], [false, true]));
    assert!(!carry.take(42, &mut ov, &mut on));
    assert_eq!(carry.live(), 1);
    assert_eq!(pg_varlena_header([((5u8) << 1) | 1, 0, 0, 0]), (1, 5));
    let mut ht = [0u32; 8];
    win_dict_rehash(&[10, 20], &mut ht);
    win_dict_insert_slot(&mut ht, 30, 2);
    assert_eq!(
        win_dict_probe(&ht, &[10, 20, 30], &[3, 4, 5], 20, 4, |c| c == 1),
        Some(1)
    );

    // tseries_fast packing + par::derive
    let mut dmask = [0u64; 2];
    assert_eq!(tseries_window_mask(&[0b1011], 4, &mut dmask), 3);
    let mut vmask = [0u64; 1];
    tseries_valid_from_isnull(&[false, true, false, false], &mut vmask);
    assert_eq!(vmask[0], 0b1101);
    let mut sel = [0u32; 3];
    tseries_extract_sel(&[0b1011], &mut sel);
    assert_eq!(sel, [0, 1, 3]);
    let mut dst_s = [0u64; 3];
    tseries_pack_sum_nonnull(&[10, 20, 30, 40], Some(&sel), &mut dst_s);
    assert_eq!(dst_s, [10, 20, 40]);
    let mut dst_k = [0u64; 3];
    assert!(tseries_pack_key_nonnull(
        &[1, 2, 3, 4],
        Some(&sel),
        &mut dst_k
    ));
    assert_eq!(dst_k[0], 1 ^ TSERIES_SIGN_BIT);
    assert!(!tseries_pack_key_nonnull(
        &[(TSERIES_NULL_WORD ^ TSERIES_SIGN_BIT) as i64],
        None,
        &mut dst_k[..1]
    ));

    let mut s_out = [0u64; 2];
    let mut k_out = [0u64; 2];
    let err = tseries_pack_null_aware(
        &[0b11],
        &[&[false, true]],
        &[&[1, 2]],
        &[&[false, false]],
        &[&[5, 6]],
        &[&[false, false]],
        &mut [&mut s_out[..]],
        &mut [&mut k_out[..]],
    );
    assert_eq!(err, Err(TSeriesPackErr::NullInCountedCol));

    assert_eq!(vx_extract_one(i64::MIN, 60_000_000), None);
    assert_eq!(vx_extract_one(120_000_000, 60_000_000), Some(2));
    let mut gout = [0u64; 2];
    gather_active_i64(&[0b101], &[10, 20, 30], 0, &mut gout);
    assert_eq!(gout, [10, 30]);
    assert!(extract_active_ts(
        &[0b11],
        &[0, 60_000_000],
        60_000_000,
        0,
        &mut gout
    ));
    assert_eq!(gout, [0, 1]);
    let mut kn = [0u64; 2];
    let mut nc = [0u64; 2];
    assert!(fill_active_int_plain(
        &[0b11],
        &[7, 8],
        &[0, 1],
        0,
        &mut gout,
        Some(&mut kn),
        0,
        Some(&mut nc)
    ));
    assert_eq!((gout, kn, nc), ([7, u64::MAX], [0, 1], [1, 0]));
    assert_eq!(
        fill_active_int_extract(
            &[0b11],
            &[60_000_000, 0],
            &[0, 1],
            60_000_000,
            0,
            &mut gout,
            None,
            0,
            None
        ),
        (true, true)
    );
}
