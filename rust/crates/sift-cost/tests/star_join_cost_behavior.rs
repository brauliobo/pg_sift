//! Behavioral unit tests for the safe Rust planner/cost modules in
//! `sift-cost`: `dim_guard`, `star_plan`, `join_plan`, `star_lazy`,
//! `join_push`, and `star_leaves`.

use sift_abi::agg::SAGG_C_I32;
use sift_abi::agg::SAGG_C_I64;
use sift_abi::agg::SVEC_BOOL;
use sift_abi::agg::SVEC_DATUM;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::NUMERICOID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::TIMESTAMPOID;
use sift_cost::dim_guard::{
    BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL, ConstRangeNonEmptyArgs,
    GF_BLOCK_IF_FALSE, GF_BLOCK_IF_TRUE, GF_GUARD_NON_EMPTY, GF_HASH_OUTER_FIRST, GF_KEEPS_INNER,
    GF_KEEPS_OUTER, GF_KIND_HASH, GF_KIND_MERGE, GF_KIND_NEST, GF_KIND_SCAN, GF_MERGE_HAS_CLAUSES,
    GF_MERGE_INNERSORT_NIL, GF_MERGE_SORTS_OUTER, GF_SCAN_SUBQ_BLOCK, GF_SCAN_TARGET,
    GF_STRICT_COVERED, GuardPathNode, MODE_ANTI_EQUI, MODE_FULL_EQUI, MODE_INNER_EQUI,
    MODE_LEFT_EQUI, MODE_RANGE_SMALL, MODE_RIGHT_EQUI, PG_DATERANGEOID, PG_F_DATE_TIMESTAMP,
    PG_F_JSONB_BUILD_ARRAY_ANY, PG_FIRST_NORMAL_OID, PG_INT4RANGEOID, PG_TSRANGEOID,
    bounds_row_non_empty, classify_bound_strat, const_range_non_empty, dim_expr_func_non_null_kind,
    eq_builtin_oids_ok, eval_dim_guards, guard_effective_fraction, guard_keep_sorted,
    is_date_ts_cast_func, nest_bounds_non_empty, range_ctor_of, strict_clauses_cover,
    values_query_header_ok,
};
use sift_cost::join_plan::{
    EcMemberIr, JDF_CLOSING, JDF_HAS_ON, JDF_IS_BASEREL, JDF_KEY_NEEDS_LOOKUP, JDF_REL_OK,
    JSF_ELEM_NEST_OK, JSF_HAS_AGGS, JSF_HAS_RESID, JSF_OUTER_COVERED_OK, JSF_SEMI,
    JoinCanPlaceKeyArgs, JoinDimIr, JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask,
    classify_other_clause, eval_equivalence_class, join_add_total_cost, join_can_place_key,
    join_int_key, join_key_prune_eligible, join_subqual_cost_ok, jsonb_array_key_types_ok,
    validate_join_shape,
};
use sift_cost::join_push::{
    PG_END_TIMESTAMP, PG_F_INTERVAL_PL_TIMESTAMPTZ, PG_F_NOW, PG_F_TIMESTAMPTZ_MI_INTERVAL,
    PG_F_TIMESTAMPTZ_PL_INTERVAL, PG_MIN_TIMESTAMP, PUSH_SORTED_MIN_VALS, PushChargeProbeCostArgs,
    PushKeyCollector, PushPathCostsArgs, PushProbeStep, PushQueryEligibleArgs,
    push_charge_probe_cost, push_classify_join_vars, push_key_type_ok, push_now_fn_ok,
    push_now_ts_bounds_ok, push_now_ts_op_kind, push_path_costs, push_probe_step,
    push_query_eligible, push_rows_max, push_scan_chunk_plan, push_skew_charge,
    push_sort_unique_i64,
};
use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_cost::star::dim_cost::STAR_SSC_INT;
use sift_cost::star::dim_cost::STAR_SSC_STR;
use sift_cost::star::lazy::LPF_HAS_QUAL;
use sift_cost::star::lazy::LPF_LIMIT_ONE;
use sift_cost::star::lazy::LPF_NL_INNER_NO_JQUAL;
use sift_cost::star::lazy::LPF_RES_CONST_QUAL;
use sift_cost::star::lazy::LPN_INDEX_ONLY_SCAN;
use sift_cost::star::lazy::LPN_INDEX_SCAN;
use sift_cost::star::lazy::LPN_LIMIT;
use sift_cost::star::lazy::LPN_MEMOIZE;
use sift_cost::star::lazy::LPN_NEST_LOOP;
use sift_cost::star::lazy::LPN_RESULT;
use sift_cost::star::lazy::LPN_SEQ_SCAN;
use sift_cost::star::lazy::LPN_SORT;
use sift_cost::star::lazy::LPN_UNIQUE;
use sift_cost::star::lazy::LazyChainNode;
use sift_cost::star::lazy::LazySpecIr;
use sift_cost::star::lazy::PG_INDOPTION_DESC;
use sift_cost::star::lazy::PG_INDOPTION_NULLS_FIRST;
use sift_cost::star::lazy::SCAN_DIR_BACKWARD;
use sift_cost::star::lazy::SCAN_DIR_FORWARD;
use sift_cost::star::lazy::SCAN_DIR_NONE;
use sift_cost::star::lazy::classify_probed_chain;
use sift_cost::star::lazy::classify_unprobed_chain;
use sift_cost::star::lazy::cols_match_keys;
use sift_cost::star::lazy::lazy_col_to_key_and_range_ok;
use sift_cost::star::lazy::lazy_fact_ratio_ok;
use sift_cost::star::lazy::lazy_heap_size_ok;
use sift_cost::star::lazy::lazy_key_type_ok;
use sift_cost::star::lazy::lazy_pick_fallback_decision;
use sift_cost::star::lazy::lazy_same_pay;
use sift_cost::star::lazy::lazy_shared_init_meta;
use sift_cost::star::lazy::lazy_shared_merge_pay;
use sift_cost::star::lazy::lazy_spec_equal;
use sift_cost::star::lazy::{IndexMatchesTiebreakArgs, index_matches_tiebreak};
use sift_cost::star::lazy::{LazyTryEligibleArgs, lazy_try_eligible};
use sift_cost::star::leaves::leaves_bit_set;
use sift_cost::star::leaves::leaves_ios_target_var_ok;
use sift_cost::star::leaves::leaves_ios_var_action;
use sift_cost::star::leaves::leaves_next_active_row;
use sift_cost::star::leaves::leaves_order_candidates;
use sift_cost::star::leaves::leaves_qual_push_step;
use sift_cost::star::leaves::leaves_scan_atts_ok;
use sift_cost::star::leaves::leaves_table_col_ok;
use sift_cost::star::plan::SAGG_SRC_ATTR;
use sift_cost::star::plan::SIFT_AGG_SCALE_DATUM;
use sift_cost::star::plan::star_add_key_slot;
use sift_cost::star::plan::star_allow_row_tests;
use sift_cost::star::plan::star_dim_fits;
use sift_cost::star::plan::star_dim_of;
use sift_cost::star::plan::star_empty_none_mask_bits;
use sift_cost::star::plan::star_hoist_dim_ok;
use sift_cost::star::plan::star_hoist_param_ok;
use sift_cost::star::plan::star_hoist_pick_dim;
use sift_cost::star::plan::star_join_step;
use sift_cost::star::plan::star_path_dominates;
use sift_cost::star::plan::star_sort_facts;
use sift_cost::star::plan::{StarAddCostsArgs, star_add_costs};
use sift_cost::star::plan::{StarClassifyClauseKeyArgs, star_classify_clause_key};
use sift_cost::star::plan::{StarJoinedColPlanArgs, star_joined_col_plan};
use sift_cost::star::plan::{StarResolveColumnArgs, star_resolve_column};

#[test]
fn dim_guard_ranges_bounds_and_clauses() {
    assert_ne!(range_ctor_of(DATEOID).0, 0);
    assert_eq!(range_ctor_of(FLOAT8OID), (0, 0));

    assert!(const_range_non_empty(ConstRangeNonEmptyArgs {
        range_oid: PG_INT4RANGEOID,
        is_empty: false,
        lo_inf: false,
        lo_inc: true,
        lo_val: 5,
        hi_inf: false,
        hi_inc: true,
        hi_val: 5
    }));
    assert!(!const_range_non_empty(ConstRangeNonEmptyArgs {
        range_oid: PG_INT4RANGEOID,
        is_empty: false,
        lo_inf: false,
        lo_inc: false,
        lo_val: 5,
        hi_inf: false,
        hi_inc: false,
        hi_val: 6
    }));
    assert!(!const_range_non_empty(ConstRangeNonEmptyArgs {
        range_oid: PG_TSRANGEOID,
        is_empty: false,
        lo_inf: false,
        lo_inc: false,
        lo_val: i64::MAX,
        hi_inf: true,
        hi_inc: false,
        hi_val: 0
    }));
    assert!(!const_range_non_empty(ConstRangeNonEmptyArgs {
        range_oid: PG_DATERANGEOID,
        is_empty: true,
        lo_inf: false,
        lo_inc: true,
        lo_val: 1,
        hi_inf: false,
        hi_inc: true,
        hi_val: 10
    }));

    assert!(bounds_row_non_empty(INT4OID, 10, true, 10, true));
    assert!(!bounds_row_non_empty(INT4OID, 10, false, 11, false));
    assert!(bounds_row_non_empty(INT8OID, 10, false, 12, false));
    assert!(bounds_row_non_empty(TIMESTAMPOID, 0, true, 1, false));

    assert_eq!(classify_bound_strat(BT_LESS, false), Some((true, false)));
    assert_eq!(classify_bound_strat(BT_LESS, true), Some((false, false)));
    assert_eq!(
        classify_bound_strat(BT_GREATER_EQUAL, false),
        Some((false, true))
    );
    assert_eq!(
        classify_bound_strat(BT_GREATER_EQUAL, true),
        Some((true, true))
    );
    assert_eq!(
        classify_bound_strat(BT_LESS_EQUAL, false),
        Some((true, true))
    );
    assert_eq!(
        classify_bound_strat(BT_GREATER, false),
        Some((false, false))
    );
    assert_eq!(classify_bound_strat(99, false), None);

    assert!(nest_bounds_non_empty(
        &[0, 0],
        &[INT4OID, INT4OID],
        &[5, 10],
        &[0b10, 0b11],
    ));
    assert!(!nest_bounds_non_empty(
        &[0, 0],
        &[INT4OID, INT4OID],
        &[5, 6],
        &[0b00, 0b01],
    ));

    assert_eq!(
        dim_expr_func_non_null_kind(PG_F_DATE_TIMESTAMP, false, 1, 0),
        2
    );
    assert_eq!(
        dim_expr_func_non_null_kind(PG_F_JSONB_BUILD_ARRAY_ANY, false, 2, 0),
        1
    );
    assert_eq!(
        dim_expr_func_non_null_kind(PG_F_JSONB_BUILD_ARRAY_ANY, true, 1, 0),
        0
    );
    assert!(is_date_ts_cast_func(PG_F_DATE_TIMESTAMP, 1));
    assert!(!is_date_ts_cast_func(PG_F_DATE_TIMESTAMP, 2));

    assert!(eq_builtin_oids_ok(96, 65, 96, 65, 450, 450, true));
    assert!(!eq_builtin_oids_ok(
        PG_FIRST_NORMAL_OID,
        65,
        0,
        0,
        0,
        0,
        false
    ));
    assert!(!eq_builtin_oids_ok(96, 65, 96, 65, 450, 450, false));

    assert!(strict_clauses_cover(MODE_INNER_EQUI, 2, 0, &[0b01, 0b10]));
    assert!(!strict_clauses_cover(MODE_INNER_EQUI, 2, 0, &[0b01]));
    assert!(!strict_clauses_cover(MODE_RANGE_SMALL, 1, 0, &[0b01]));
    assert!(strict_clauses_cover(MODE_INNER_EQUI, 2, 0b10, &[0b01]));

    assert!(guard_keep_sorted(false, false, 10.0, 12.0));
    assert!(!guard_keep_sorted(true, false, 1.0, 12.0));
    assert!(guard_keep_sorted(false, true, 100.0, 12.0));
    assert!((guard_effective_fraction(5.0, 20.0) - 0.25).abs() < 1e-12);
    assert!(values_query_header_ok(0, 0));
    assert!(!values_query_header_ok(8, 0));
    assert!(!values_query_header_ok(0, 1));
}

#[test]
fn star_lazy_chains_tiebreak_and_shared_merge() {
    assert!(lazy_key_type_ok(INT2OID));
    assert!(lazy_key_type_ok(TEXTOID));
    assert!(!lazy_key_type_ok(FLOAT8OID));

    assert!(lazy_try_eligible(LazyTryEligibleArgs {
        mode: MODE_LEFT_EQUI,
        null_safe: 0,
        nkeys: 2,
        has_on: false,
        guard_dims: 0,
        date_to_ts_mask: 0,
        dim_date_to_ts_mask: 0,
        key_cls: &[STAR_SSC_INT, STAR_SSC_STR],
        key_native: &[true, true],
        skip_unsafe: false
    }));
    assert!(!lazy_try_eligible(LazyTryEligibleArgs {
        mode: MODE_INNER_EQUI,
        null_safe: 0,
        nkeys: 1,
        has_on: false,
        guard_dims: 0,
        date_to_ts_mask: 0,
        dim_date_to_ts_mask: 0,
        key_cls: &[STAR_SSC_INT],
        key_native: &[true],
        skip_unsafe: false
    }));

    assert!(lazy_heap_size_ok(1500.0, 4));
    assert!(!lazy_heap_size_ok(100.0, 4));
    assert!(lazy_fact_ratio_ok(100.0, 1000.0));
    assert!(!lazy_fact_ratio_ok(300.0, 1000.0));

    let probed = [
        LazyChainNode {
            tag: LPN_NEST_LOOP,
            flags: LPF_NL_INNER_NO_JQUAL,
        },
        LazyChainNode {
            tag: LPN_MEMOIZE,
            flags: 0,
        },
        LazyChainNode {
            tag: LPN_LIMIT,
            flags: LPF_LIMIT_ONE,
        },
        LazyChainNode {
            tag: LPN_SORT,
            flags: 0,
        },
        LazyChainNode {
            tag: LPN_INDEX_ONLY_SCAN,
            flags: 0,
        },
    ];
    let pp = classify_probed_chain(&probed).expect("valid probed chain");
    assert_eq!(
        (pp.join_idx, pp.limit_idx, pp.sort_idx, pp.scan_idx),
        (0, 2, 3, 4)
    );

    let bad_probed = [
        LazyChainNode {
            tag: LPN_NEST_LOOP,
            flags: LPF_HAS_QUAL | LPF_NL_INNER_NO_JQUAL,
        },
        LazyChainNode {
            tag: LPN_INDEX_SCAN,
            flags: 0,
        },
    ];
    assert!(classify_probed_chain(&bad_probed).is_none());

    let unprobed = [
        LazyChainNode {
            tag: LPN_UNIQUE,
            flags: 0,
        },
        LazyChainNode {
            tag: LPN_RESULT,
            flags: 0,
        },
        LazyChainNode {
            tag: LPN_SEQ_SCAN,
            flags: 0,
        },
    ];
    let up = classify_unprobed_chain(&unprobed, false).expect("valid unprobed chain");
    assert_eq!((up.uniq_idx, up.sort_idx, up.scan_idx), (0, -1, 2));
    assert!(
        classify_unprobed_chain(
            &[LazyChainNode {
                tag: LPN_RESULT,
                flags: LPF_RES_CONST_QUAL
            }],
            true
        )
        .is_none()
    );

    assert_eq!(
        index_matches_tiebreak(IndexMatchesTiebreakArgs {
            indnkeyatts: 3,
            nconst: 0,
            nkeys: 1,
            ntb: 2,
            indkeys: &[4, 5],
            indopts: &[PG_INDOPTION_DESC | PG_INDOPTION_NULLS_FIRST, 0],
            indcolls: &[0, 0],
            strats: &[BT_GREATER, BT_LESS],
            tb_attnums: &[4, 5],
            tb_colls: &[0, 0],
            tb_nulls_first: &[true, false]
        }),
        SCAN_DIR_FORWARD
    );
    assert_eq!(
        index_matches_tiebreak(IndexMatchesTiebreakArgs {
            indnkeyatts: 2,
            nconst: 0,
            nkeys: 1,
            ntb: 1,
            indkeys: &[4],
            indopts: &[0],
            indcolls: &[0],
            strats: &[BT_GREATER],
            tb_attnums: &[4],
            tb_colls: &[0],
            tb_nulls_first: &[true]
        }),
        SCAN_DIR_BACKWARD
    );

    assert!(cols_match_keys(&[3, 5], &[5, 3]));
    assert!(!cols_match_keys(&[3, 5], &[3, 3]));

    let mut c2k = [0u8; STAR_MAX_KEYS];
    assert_eq!(
        lazy_col_to_key_and_range_ok(
            SCAN_DIR_FORWARD,
            1,
            2,
            &[3, 2],
            &[STAR_SSC_INT, STAR_SSC_STR],
            0,
            &mut c2k
        ),
        (true, 0)
    );
    assert_eq!((c2k[0], c2k[1]), (1, 0));

    let spec_a = LazySpecIr {
        heap_relid: 100,
        index_relid: 200,
        dir: SCAN_DIR_FORWARD,
        nkeys: 1,
        key_attnum: [2, 0, 0, 0, 0, 0, 0, 0],
        key_cls: [1, 0, 0, 0, 0, 0, 0, 0],
        ..LazySpecIr::default()
    };
    let mut spec_b = spec_a;
    spec_b.key_cls[0] = 2;
    assert!(lazy_spec_equal(&spec_a, &spec_b, false, true));
    assert!(!lazy_spec_equal(&spec_a, &spec_b, true, true));
    assert!(lazy_same_pay(2, 1, 7, 3, 2, 7));

    let merged =
        lazy_shared_merge_pay(&[4, 5], &[0, 2], &[5, 9, 9], &[2, 0, 0]).expect("payload merge");
    assert_eq!(merged.new_npay, 3);
    assert_eq!(merged.nadd, 1);
    assert_eq!(
        (merged.pay_map[0], merged.pay_map[1], merged.pay_map[2]),
        (1, 2, 2)
    );
    assert_eq!(merged.pay_mask, 0b110);
    assert_eq!(lazy_shared_init_meta(3, 1024), (0b111, 65_536));
    assert_eq!(
        lazy_pick_fallback_decision(true, true, SCAN_DIR_BACKWARD),
        (true, true, true, SCAN_DIR_BACKWARD)
    );
    assert_eq!(
        lazy_pick_fallback_decision(true, true, SCAN_DIR_NONE),
        (false, false, false, SCAN_DIR_NONE)
    );
}
