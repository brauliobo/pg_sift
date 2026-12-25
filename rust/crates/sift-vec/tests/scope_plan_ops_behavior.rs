//! Unit tests for `sift_vec::scope_plan_ops` covering spec codec, input layout,
//! period interval math, CASE span splitting, path costing, cover selection,
//! key/bin-filter rules, route ranking/dedup, list-cube/dim-expr helpers,
//! key-side tree verification, and mock-host walkers.

use std::cell::RefCell;
use std::collections::HashMap;

use sift_vec::cte_plan_ops::pg_host::PgAstHost;
use sift_vec::scope_plan_ops::cover_engine::{
    cover_semi_cand_better, cover_semi_ec_better, run_outer_join, semi_ok_check,
};
use sift_vec::scope_plan_ops::cube_dim_engine::{
    DerivedDimState, lc_assign_group_slot, lc_finalize_flags_ok, lc_find_or_add_out_col,
    lc_path_matches_col, map_path_key_ok,
};
use sift_vec::scope_plan_ops::keys_engine::{bin_filter_op_mask, key_count_ok_pure};
use sift_vec::scope_plan_ops::path_engine::{
    ReadPriceIn, ScanPriceIn, can_use_month_asc_pathkeys, candidate_cost_total,
    find_index_col_attno, limit_cost, out_price_delta, read_price_compute, scan_price_compute,
};
use sift_vec::scope_plan_ops::periods_math::{
    PG_DATE_NOBEGIN, PG_DATE_NOEND, PG_END_TIMESTAMP, PG_MIN_TIMESTAMP, PG_TS_NOBEGIN, PG_TS_NOEND,
    PG_USECS_PER_DAY, SpanNorm, TimeBound, TimeSpan, bound_finite, const_hi_micros,
    date_to_ts_checked, guc_indep_io_or_uuid, guc_indep_jsonb_arg, is_valid_date,
    negate_interval_checked, norm_span, period_label_type_ok, refine_span_by_arms, span_before,
    span_contains, span_nonempty, spans_pairwise_disjoint, step_bound, text_is_safe_date_literal,
    tighten_hi, tighten_lo,
};
use sift_vec::scope_plan_ops::rewrite_keyrels_host::{
    run_stmt_has, side_keys_scope_ok, verify_key_side_tree,
};
use sift_vec::scope_plan_ops::route_engine::{
    ROUTE_CANDS_MAX, combine_route_chain_shares, route_cand_better, route_cand_insert_slot,
    route_price_join_share, route_why_str, route_why_to_code, routing_key_ok,
};
use sift_vec::scope_plan_ops::spec_codec::{
    InputLayoutError, InputLayoutParams, ScopeSpecExtra, ScopeSpecHeader, SpecAggWire,
    SpecCodecError, SpecIntervalWire, SpecKeyGroupWire, SpecLcFilterWire, SpecLookupGroupWire,
    SpecLookupJoinWire, SpecLookupKeyWire, SpecTopkDimWire, compute_input_layout, pack_spec_extra,
    pack_spec_ints, unpack_spec_extra, unpack_spec_ints,
};
use sift_vec::scope_plan_ops::{
    AGG_COUNT, AGG_COUNT_DISTINCT, BOUND_FLAG_UTC_ONLY, BT_EQUAL, BT_GREATER_EQUAL, BT_LESS,
    BT_LESS_EQUAL, COL_KEYS, FCLAUSE_DIST_NOTNULL, LC_FLT_EQ, LC_FLT_NE, OID_BOOL, OID_DATE,
    OID_FLOAT8, OID_INT2, OID_INT4, OID_INT8, OID_JSON, OID_JSONB, OID_TEXT, OID_TIMESTAMP,
    OID_TIMESTAMPTZ, OID_UNKNOWN, OID_UUID, OID_VARCHAR, OP_STRATEGY_NE, SP_LIST, SP_NODE,
};

#[test]
fn spec_codec_primary_and_full_extra_round_trip() {
    let hdr = ScopeSpecHeader {
        relid: 1001,
        ord: 2,
        by_key: true,
        key_type: OID_INT8,
        key_given: true,
        ranged: true,
        nlo: 1,
        nhi: 2,
        time_type: OID_TIMESTAMPTZ,
        grouped_const: true,
        by_month: true,
        month_type: OID_DATE,
        excl_col: 4,
        ncols: 3,
        naggs: 2,
        is_table: true,
        scan: false,
        member_col: 2,
        topk: true,
        ring_col: 3,
        nulls_first: true,
        leaf_not_null: true,
        limit: 25,
        key_array: true,
        tie_col: 5,
        tie_desc: true,
        once: true,
        month_utc: true,
        month_zoned: false,
        key_rel: true,
        nperiods: 2,
        nlabels: 1,
        fetch_index: 2002,
        fetch_col: 1,
        summary_oid: 3003,
        summary_gen: 0x0123_4567_89AB_CDEF,
        offset: -1,
    };
    let cols = vec![-1, -2, 0];
    let bstrat = vec![BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL];
    let aggs = vec![
        SpecAggWire {
            kind: AGG_COUNT,
            attno: 1,
            typid: OID_INT8,
            restype: OID_INT8,
            scale: 0,
            fclause: 0,
        },
        SpecAggWire {
            kind: AGG_COUNT_DISTINCT,
            attno: 2,
            typid: OID_INT4,
            restype: OID_INT8,
            scale: 2,
            fclause: FCLAUSE_DIST_NOTNULL,
        },
    ];
    let packed = pack_spec_ints(&hdr, &cols, &bstrat, &aggs);
    let (uh, ucols, ubstrat, uaggs) = unpack_spec_ints(&packed).expect("valid primary");
    assert_eq!(uh, hdr);
    assert_eq!(ucols, cols);
    assert_eq!(ubstrat, bstrat);
    assert_eq!(uaggs, aggs);

    let extra = ScopeSpecExtra {
        nkey_rel_key_groups: 1,
        key_rel_groups: vec![SpecKeyGroupWire {
            typid: OID_TEXT,
            coll: 100,
        }],
        topk_dims: vec![SpecTopkDimWire {
            left: true,
            pk_index: 444,
            fk_col: 2,
            fk_att: 3,
            fk_type: OID_INT4,
        }],
        month_shifted: true,
        shift_months: 1,
        shift_days: -2,
        shift_time: -3_600_000_000,
        by_member: true,
        member_rollup: true,
        map_each: true,
        map_distinct_id: true,
        nmap_groups: 2,
        nmap_active: 2,
        map_agg_mask: 0b101,
        map_slots: vec![1, 4],
        has_period_shift: true,
        period_shifts: vec![
            SpecIntervalWire {
                month: 0,
                day: 0,
                time: 0,
            },
            SpecIntervalWire {
                month: 12,
                day: 1,
                time: 5000,
            },
        ],
        has_member_cover: true,
        has_member_rel: true,
        has_member_subset: true,
        fallback_final: true,
        has_cover_probe: true,
        nlookup_key_groups: 1,
        lookups: vec![SpecLookupJoinWire {
            left: true,
            nout: 2,
            keys: vec![SpecLookupKeyWire {
                kind: 1,
                dim: 0,
                typid: OID_INT8,
                coll: 0,
            }],
        }],
        lookup_groups: vec![SpecLookupGroupWire {
            typid: OID_TEXT,
            coll: 100,
            lookup: 0,
            attr: 1,
            is_key: true,
            has_map_key: true,
        }],
        nbin_bands: 2,
        bin_band_meas: 1,
        bin_band_masks: vec![0x03, 0x1C],
        list_cube: true,
        lc_group_idx: 1,
        lc_group_str: vec![0, 2],
        lc_filters: vec![SpecLcFilterWire {
            str_idx: 0,
            op: LC_FLT_EQ,
            is_where: 1,
            val_idx: 0,
        }],
        cover_scope_ix: 5555,
        cover_scope_ord: 3,
        cover_key: -987_654_321_012,
    };
    assert!(!extra.is_empty());
    assert_eq!(extra.extra_list_arity(), 6);
    let ep = pack_spec_extra(&extra, 2);
    let ue = unpack_spec_extra(&ep, 1, 2).expect("valid extra");
    assert_eq!(ue, extra);
}

#[test]
fn spec_codec_rejects_corrupt_inputs() {
    assert_eq!(
        unpack_spec_ints(&[0; 10]).unwrap_err(),
        SpecCodecError::HeaderTooShort
    );
    let mut bad_body = vec![0; 38];
    bad_body[13] = 5; // ncols = 5 without payload
    assert_eq!(
        unpack_spec_ints(&bad_body).unwrap_err(),
        SpecCodecError::BodyTooShort
    );
    assert_eq!(
        unpack_spec_extra(&[0, 0], 0, 0).unwrap_err(),
        SpecCodecError::ExtraCorrupt
    );
    // map_each active > 128
    let bad_map = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 200, 0];
    assert_eq!(
        unpack_spec_extra(&bad_map, 0, 0).unwrap_err(),
        SpecCodecError::MapEachCorrupt
    );
    // period_shift count mismatch
    let bad_ps = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3];
    assert_eq!(
        unpack_spec_extra(&bad_ps, 0, 2).unwrap_err(),
        SpecCodecError::PeriodShiftCorrupt
    );
    // lookups invalid nlookup_key_groups > nlookup_groups
    let bad_lk = vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2];
    assert_eq!(
        unpack_spec_extra(&bad_lk, 0, 0).unwrap_err(),
        SpecCodecError::LookupsCorrupt
    );
}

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
        InputLayoutError::PsMismatch {
            actual: 5,
            expected: 6
        }
    );
    assert_eq!(
        compute_input_layout(InputLayoutParams { n_exprs: 12, ..p }).unwrap_err(),
        InputLayoutError::ExprMismatch {
            actual: 12,
            expected: 13
        }
    );
    let scan_ok = compute_input_layout(InputLayoutParams {
        scan: true,
        n_exprs: 10,
        ..p
    })
    .expect("scan tail");
    assert_eq!(scan_ok.expr_scan_params, (7, 3));
    assert_eq!(
        compute_input_layout(InputLayoutParams {
            scan: true,
            n_exprs: 3,
            ..p
        })
        .unwrap_err(),
        InputLayoutError::ScanExprTooSmall {
            actual: 3,
            prefix: 7
        }
    );
}

#[test]
fn periods_math_interval_and_case_refinement() {
    assert!(is_valid_date(0));
    assert!(bound_finite(OID_DATE, 100));
    assert!(!bound_finite(OID_DATE, i64::from(PG_DATE_NOBEGIN)));
    assert!(!bound_finite(OID_DATE, i64::from(PG_DATE_NOEND)));
    assert!(!bound_finite(OID_TIMESTAMP, PG_TS_NOBEGIN));
    assert!(!bound_finite(OID_TIMESTAMPTZ, PG_TS_NOEND));
    assert_eq!(step_bound(OID_DATE, 10, 1), Some(11));
    assert_eq!(step_bound(OID_DATE, 10, -1), Some(9));
    assert_eq!(step_bound(OID_TIMESTAMP, PG_MIN_TIMESTAMP, -1), None);
    assert_eq!(step_bound(OID_TIMESTAMP, PG_END_TIMESTAMP - 1, 1), None);

    // (10, 12) on DATE normalizes to [11, 11]
    let open = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: true,
            val: 10,
        },
        hi: TimeBound {
            has: true,
            strict: true,
            val: 12,
        },
        empty: false,
    };
    let (rc, nrm) = norm_span(open, OID_DATE);
    assert_eq!(rc, SpanNorm::Ok);
    assert_eq!(nrm.lo.val, 11);
    assert_eq!(nrm.hi.val, 11);
    assert!(!nrm.lo.strict && !nrm.hi.strict);

    // (10, 11) on DATE is empty
    let empty_in = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: true,
            val: 10,
        },
        hi: TimeBound {
            has: true,
            strict: true,
            val: 11,
        },
        empty: false,
    };
    assert_eq!(norm_span(empty_in, OID_DATE).0, SpanNorm::Empty);

    // Multi-arm CASE splitting over [1, 10]:
    // WHEN t >= 3 AND t <= 6 THEN arm0
    // WHEN t >= 5 AND t <= 8 THEN arm1  (first-match wins: arm1 gets [7, 8])
    // ELSE default -> [1, 2] and [9, 10]
    let base = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 1,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 10,
        },
        empty: false,
    };
    let arm0 = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 3,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 6,
        },
        empty: false,
    };
    let arm1 = TimeSpan {
        lo: TimeBound {
            has: true,
            strict: false,
            val: 5,
        },
        hi: TimeBound {
            has: true,
            strict: false,
            val: 8,
        },
        empty: false,
    };
    let pieces = refine_span_by_arms(
        base,
        &[(SpanNorm::Ok, arm0), (SpanNorm::Ok, arm1)],
        OID_DATE,
    )
    .expect("refined");
    assert_eq!(pieces.len(), 4);
    assert_eq!(
        (pieces[0].0.lo.val, pieces[0].0.hi.val, pieces[0].1),
        (3, 6, 0)
    );
    assert_eq!(
        (pieces[1].0.lo.val, pieces[1].0.hi.val, pieces[1].1),
        (7, 8, 1)
    );
    assert_eq!(
        (pieces[2].0.lo.val, pieces[2].0.hi.val, pieces[2].1),
        (1, 2, -1)
    );
    assert_eq!(
        (pieces[3].0.lo.val, pieces[3].0.hi.val, pieces[3].1),
        (9, 10, -1)
    );

    assert!(span_nonempty(base, OID_DATE));
    assert!(span_contains(base, arm0, OID_DATE));
    assert!(span_before(pieces[2].0, pieces[0].0, OID_DATE));
    assert!(spans_pairwise_disjoint(
        &[pieces[0].0, pieces[1].0, pieces[2].0, pieces[3].0],
        OID_DATE
    ));

    let mut t = TimeSpan::default();
    tighten_lo(&mut t, 5, false, OID_DATE);
    tighten_lo(&mut t, 5, true, OID_DATE);
    tighten_hi(&mut t, 9, false, OID_DATE);
    assert!(t.lo.strict && t.lo.val == 5 && t.hi.val == 9);
}

#[test]
fn periods_math_literals_types_and_const_hi_micros() {
    assert!(text_is_safe_date_literal(b"  2026-12-24 \t"));
    assert!(text_is_safe_date_literal(b"INFINITY"));
    assert!(text_is_safe_date_literal(b"-infinity"));
    assert!(text_is_safe_date_literal(b"+Infinity"));
    assert!(text_is_safe_date_literal(b"epoch"));
    assert!(!text_is_safe_date_literal(b"tomorrow"));
    assert!(!text_is_safe_date_literal(b"2026/12/24"));

    assert!(period_label_type_ok(OID_INT4, false));
    assert!(period_label_type_ok(OID_JSONB, false));
    assert!(period_label_type_ok(OID_TEXT, true));
    assert!(!period_label_type_ok(OID_TEXT, false));
    assert!(!period_label_type_ok(OID_FLOAT8, true));
    assert!(guc_indep_io_or_uuid(false, OID_UUID));
    assert!(guc_indep_jsonb_arg(false, OID_JSON));
    assert!(guc_indep_jsonb_arg(false, OID_UNKNOWN));
    assert!(period_label_type_ok(OID_BOOL, false));
    assert!(period_label_type_ok(OID_VARCHAR, true));

    assert_eq!(negate_interval_checked(1, -2, 3), Some((-1, 2, -3)));
    assert_eq!(negate_interval_checked(i32::MIN, 0, 0), None);
    assert_eq!(date_to_ts_checked(2), Some(2 * PG_USECS_PER_DAY));
    assert_eq!(date_to_ts_checked(PG_DATE_NOEND), None);

    // DATE <= 10 -> (11 * USECS_PER_DAY) - 1
    assert_eq!(
        const_hi_micros(
            OID_DATE,
            OID_DATE,
            false,
            10,
            BT_LESS_EQUAL | BOUND_FLAG_UTC_ONLY
        ),
        Some(11 * PG_USECS_PER_DAY - 1)
    );
    // DATE < 10 -> (10 * USECS_PER_DAY) - 1
    assert_eq!(
        const_hi_micros(OID_DATE, OID_DATE, false, 10, BT_LESS),
        Some(10 * PG_USECS_PER_DAY - 1)
    );
    // TIMESTAMP <= 500 -> 500
    assert_eq!(
        const_hi_micros(OID_TIMESTAMP, OID_TIMESTAMP, false, 500, BT_LESS_EQUAL),
        Some(500)
    );
    assert_eq!(
        const_hi_micros(OID_TIMESTAMP, OID_TIMESTAMP, true, 500, BT_LESS_EQUAL),
        None
    );
}

#[test]
fn path_costing_keys_route_cube_dim_and_key_tree_rules() {
    let sc = scan_price_compute(ScanPriceIn {
        has_index: true,
        has_leaf: false,
        cached: true,
        by_key: true,
        key_array_exec_param: false,
        first: true,
        kept: 0.25,
        parts: 4.0,
        parts_open_cost: 20.0,
        cold_share: 0.5,
        rel_rows: 1000.0,
        base_open: 10.0,
        base_scan: 100.0,
        groups: 10.0,
        fold_cost: 5.0,
        key_array_len: 3,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        random_page_cost: 4.0,
    });
    assert!(sc.total_cost > sc.startup_cost && sc.startup_cost > 0.0);

    let (rs, rt) = read_price_compute(ReadPriceIn {
        cold: 0.2,
        parts: 2.0,
        sum_pages: 50.0,
        fact_pages: 500.0,
        nkeys: 10.0,
        nperiods: 2,
        cpu_operator_cost: 0.0025,
        cpu_tuple_cost: 0.01,
        random_page_cost: 4.0,
        has_key_state: true,
        published: true,
        dirty_members: 5,
        dirty_lookup_pages: 3.0,
        member_ndv: 100.0,
        topk: true,
    });
    assert!(rt > rs);
    assert!((limit_cost(10.0, 110.0, 100.0, 25.0) - 35.0).abs() < 1e-9);
    let (ds, dt) = out_price_delta(
        10.0, 0.01, 5.0, 2.0, 1.0, 0.0, true, 4.0, 1.0, 0.005, 0.0025,
    );
    assert!(dt > ds);
    assert!(candidate_cost_total(10.0, 100.0, true, 50) > 10.0);
    assert_eq!(find_index_col_attno(&[3, 7, 11], 7), 2);
    assert_eq!(find_index_col_attno(&[3, 7, 11], 9), -1);
    assert!(can_use_month_asc_pathkeys(
        false, false, 0, true, false, 0, 0, true, false, 1
    ));

    // Cover & semi checks
    assert!(cover_semi_cand_better(false, 10.0, 2, 1, true, 100.0));
    assert!(cover_semi_ec_better(false, 10.0, 1, true, 100.0));
    assert!(semi_ok_check(true, false, true, false, false, false, false));
    assert!(!semi_ok_check(true, false, true, true, false, false, false));

    // Bin filter masks
    assert_eq!(bin_filter_op_mask(0, BT_EQUAL, false), Some(0x02));
    assert_eq!(bin_filter_op_mask(1, OP_STRATEGY_NE, true), Some(0x17));
    assert_eq!(bin_filter_op_mask(0, BT_LESS, true), Some(0x1C));
    assert_eq!(bin_filter_op_mask(1, BT_GREATER_EQUAL, false), Some(0x18));
    assert_eq!(bin_filter_op_mask(2, BT_EQUAL, false), None);

    // Key count ok
    assert!(key_count_ok_pure(
        &[COL_KEYS],
        &[AGG_COUNT_DISTINCT],
        &[FCLAUSE_DIST_NOTNULL],
        &[false],
        false,
        false,
        false,
        0,
        true,
        false,
        false,
        2
    ));
    assert!(!key_count_ok_pure(
        &[],
        &[AGG_COUNT_DISTINCT],
        &[0],
        &[true],
        false,
        false,
        false,
        0,
        false,
        false,
        false,
        2
    ));

    // Route helpers
    for code in 1..=6u8 {
        assert_eq!(route_why_to_code(route_why_str(code)), code);
    }
    assert!(routing_key_ok(true, true, 0, 0, false, false));
    assert!(route_cand_better(0.2, false, 0.5, true));
    assert_eq!(combine_route_chain_shares(0.5, 0, &[0.4, 1.0]), (0.2, 0));
    assert!((route_price_join_share(50.0, 100.0, Some(2.0)) - 0.25).abs() < 1e-9);
    let shares = [0.5; ROUTE_CANDS_MAX];
    let onces = [false; ROUTE_CANDS_MAX];
    let (act, slot, nlen) = route_cand_insert_slot(&shares, &onces, -1, 0.1, true);
    assert_eq!((act, slot, nlen), (1, 0, ROUTE_CANDS_MAX));

    // List cube & dim_expr helpers
    assert!(map_path_key_ok(b"foo_bar", true));
    assert!(!map_path_key_ok(b" 123", true));
    assert!(map_path_key_ok(b" 123", false));
    assert!(!map_path_key_ok(b"a.b", false));
    assert!(lc_path_matches_col(
        b"doc.items[].tag",
        b"doc.items[]",
        b"tag"
    ));
    assert!(!lc_path_matches_col(
        b"doc.items[].tags",
        b"doc.items[]",
        b"tag"
    ));
    let mut gs = [0u8; 3];
    let mut ng = 0u8;
    assert_eq!(lc_assign_group_slot(&mut gs, &mut ng, 2), Some(0));
    assert_eq!(lc_assign_group_slot(&mut gs, &mut ng, 2), Some(0));
    assert_eq!(
        lc_find_or_add_out_col(&mut gs, &mut ng, &[(1, LC_FLT_EQ, 1), (0, LC_FLT_NE, 1)], 1),
        1
    );
    assert_eq!(
        lc_find_or_add_out_col(&mut gs, &mut ng, &[(0, LC_FLT_NE, 1)], 0),
        -1
    );
    assert!(lc_finalize_flags_ok(
        false, false, false, 0, 0, 0, 0, false, false, true
    ));
    let mut dds = DerivedDimState::default();
    assert!(dds.record_ref(2, OID_INT4, -1, 0));
    assert!(dds.record_ref(2, OID_INT4, -1, 0));
    assert!(!dds.record_ref(2, OID_INT8, -1, 0));
    assert!(dds.finish().is_none());

    // Key side tree verification
    assert!(verify_key_side_tree(
        3,
        true,
        &[3, 4, 5],
        &[
            (3, 0, true, true, false),
            (3, 4, false, true, true),
            (4, 5, false, true, true),
        ]
    ));
    // Cycle must be rejected
    assert!(!verify_key_side_tree(
        3,
        true,
        &[3, 4],
        &[(3, 4, false, true, true), (4, 3, false, true, true)]
    ));
    assert!(side_keys_scope_ok(
        true, OID_INT4, OID_INT8, false, false, false, false, 0, true, true
    ));
    assert!(!side_keys_scope_ok(
        true, OID_TEXT, OID_INT8, false, false, false, false, 0, true, true
    ));
    assert!(side_keys_scope_ok(
        true, OID_INT2, OID_INT8, false, false, true, false, 1, true, true
    ));
}

struct MockHost {
    lists: RefCell<HashMap<u64, Vec<u64>>>,
    sjs: HashMap<u64, u64>,
    plans: HashMap<u64, [u64; 4]>,
}

impl PgAstHost for MockHost {
    type Error = ();

    fn pg(&self, op: u32, a: u64, _b: u64, c: i32) -> Result<[u64; 4], ()> {
        if op == SP_LIST {
            let m = self.lists.borrow();
            let v = m.get(&a).map(Vec::as_slice).unwrap_or(&[]);
            if c == -1 {
                return Ok([v.len() as u64, 0, 0, 0]);
            }
            if c >= 0 {
                return Ok([v.get(c as usize).copied().unwrap_or(0), 0, 0, 0]);
            }
        }
        if op == SP_NODE && c == 21 {
            return Ok([self.sjs.get(&a).copied().unwrap_or(0), 0, 0, 0]);
        }
        Ok([0; 4])
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        _b: u64,
        c: i32,
        _: &[u64],
        _: &[i32],
        _: &mut [u8],
    ) -> Result<[u64; 4], ()> {
        if op == 300 {
            if c == 0 {
                return Ok([100, 0, 0, 0]);
            }
            return Ok(self.plans.get(&a).copied().unwrap_or([0; 4]));
        }
        Ok([0; 4])
    }
}

#[test]
fn mock_host_outer_join_and_stmt_has() {
    let mut lists = HashMap::new();
    lists.insert(1, vec![10, 11]);
    lists.insert(2, vec![10, 12]);
    let mut sjs = HashMap::new();
    sjs.insert(10, 0); // JOIN_INNER
    sjs.insert(11, 4); // JOIN_SEMI
    sjs.insert(12, 99); // JOIN_LEFT (outer)
    let mut plans = HashMap::new();
    plans.insert(100, [0, 101, 0, 0]);
    plans.insert(101, [1, 0, 0, 0]);
    let host = MockHost {
        lists: RefCell::new(lists),
        sjs,
        plans,
    };
    assert!(!run_outer_join(&host, 1).unwrap());
    assert!(run_outer_join(&host, 2).unwrap());
    assert!(run_stmt_has(&host, 999, 0).unwrap());
}
