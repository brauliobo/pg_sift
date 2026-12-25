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
    BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL, GF_BLOCK_IF_FALSE, GF_BLOCK_IF_TRUE,
    GF_GUARD_NON_EMPTY, GF_HASH_OUTER_FIRST, GF_KEEPS_INNER, GF_KEEPS_OUTER, GF_KIND_HASH,
    GF_KIND_MERGE, GF_KIND_NEST, GF_KIND_SCAN, GF_MERGE_HAS_CLAUSES, GF_MERGE_INNERSORT_NIL,
    GF_MERGE_SORTS_OUTER, GF_SCAN_SUBQ_BLOCK, GF_SCAN_TARGET, GF_STRICT_COVERED, GuardPathNode,
    MODE_ANTI_EQUI, MODE_FULL_EQUI, MODE_INNER_EQUI, MODE_LEFT_EQUI, MODE_RANGE_SMALL,
    MODE_RIGHT_EQUI, PG_DATERANGEOID, PG_F_DATE_TIMESTAMP, PG_F_JSONB_BUILD_ARRAY_ANY,
    PG_FIRST_NORMAL_OID, PG_INT4RANGEOID, PG_TSRANGEOID, bounds_row_non_empty,
    classify_bound_strat, const_range_non_empty, dim_expr_func_non_null_kind, eq_builtin_oids_ok,
    eval_dim_guards, guard_effective_fraction, guard_keep_sorted, is_date_ts_cast_func,
    nest_bounds_non_empty, pick_quiet_guard_dim, range_ctor_of, strict_clauses_cover,
    values_query_header_ok,
};
use sift_cost::join_plan::{
    EcMemberIr, JDF_CLOSING, JDF_HAS_ON, JDF_IS_BASEREL, JDF_KEY_NEEDS_LOOKUP, JDF_REL_OK,
    JSF_ELEM_NEST_OK, JSF_HAS_AGGS, JSF_HAS_RESID, JSF_OUTER_COVERED_OK, JSF_SEMI, JoinDimIr,
    JoinShapeIr, ROLE_ELEM, ROLE_FACT, ROLE_NONE, RelMask, classify_other_clause,
    eval_equivalence_class, join_add_total_cost, join_can_place_key, join_int_key,
    join_key_prune_eligible, join_subqual_cost_ok, jsonb_array_key_types_ok, validate_join_shape,
};
use sift_cost::join_push::{
    PG_END_TIMESTAMP, PG_F_INTERVAL_PL_TIMESTAMPTZ, PG_F_NOW, PG_F_TIMESTAMPTZ_MI_INTERVAL,
    PG_F_TIMESTAMPTZ_PL_INTERVAL, PG_MIN_TIMESTAMP, PUSH_SORTED_MIN_VALS, PushKeyCollector,
    PushProbeStep, push_charge_probe_cost, push_classify_join_vars, push_key_type_ok,
    push_keys_ingest_one, push_now_fn_ok, push_now_ts_bounds_ok, push_now_ts_op_kind,
    push_path_costs, push_probe_step, push_query_eligible, push_rows_max, push_scan_chunk_plan,
    push_skew_charge, push_sort_unique_i64,
};
use sift_cost::star_dim_cost::{STAR_MAX_KEYS, STAR_SSC_INT, STAR_SSC_STR};
use sift_cost::star_lazy::{
    LPF_HAS_QUAL, LPF_LIMIT_ONE, LPF_NL_INNER_NO_JQUAL, LPF_RES_CONST_QUAL, LPN_INDEX_ONLY_SCAN,
    LPN_INDEX_SCAN, LPN_LIMIT, LPN_MEMOIZE, LPN_NEST_LOOP, LPN_RESULT, LPN_SEQ_SCAN, LPN_SORT,
    LPN_UNIQUE, LazyChainNode, LazySpecIr, PG_INDOPTION_DESC, PG_INDOPTION_NULLS_FIRST,
    SCAN_DIR_BACKWARD, SCAN_DIR_FORWARD, SCAN_DIR_NONE, classify_probed_chain,
    classify_unprobed_chain, cols_match_keys, index_matches_tiebreak, lazy_col_to_key_and_range_ok,
    lazy_fact_ratio_ok, lazy_heap_size_ok, lazy_key_type_ok, lazy_pick_fallback_decision,
    lazy_same_pay, lazy_shared_init_meta, lazy_shared_merge_pay, lazy_spec_equal,
    lazy_try_eligible,
};
use sift_cost::star_leaves::{
    leaves_bit_set, leaves_ios_target_var_ok, leaves_ios_var_action, leaves_next_active_row,
    leaves_order_candidates, leaves_qual_push_step, leaves_scan_atts_ok, leaves_table_col_ok,
};
use sift_cost::star_plan::{
    JT_LEFT, JT_OTHER, SAGG_SRC_ATTR, SIFT_AGG_SCALE_DATUM, star_add_costs, star_add_key_slot,
    star_allow_row_tests, star_classify_clause_key, star_dim_fits, star_dim_of,
    star_dims_dominated, star_empty_none_mask, star_empty_none_mask_bits, star_hoist_dim_ok,
    star_hoist_param_ok, star_hoist_pick_dim, star_join_step, star_joined_col_plan, star_joins_ok,
    star_path_dominates, star_resolve_column, star_sort_facts,
};

#[test]
fn dim_guard_ranges_bounds_and_clauses() {
    assert_ne!(range_ctor_of(DATEOID).0, 0);
    assert_eq!(range_ctor_of(FLOAT8OID), (0, 0));

    assert!(const_range_non_empty(
        PG_INT4RANGEOID,
        false,
        false,
        true,
        5,
        false,
        true,
        5
    ));
    assert!(!const_range_non_empty(
        PG_INT4RANGEOID,
        false,
        false,
        false,
        5,
        false,
        false,
        6
    ));
    assert!(!const_range_non_empty(
        PG_TSRANGEOID,
        false,
        false,
        false,
        i64::MAX,
        true,
        false,
        0
    ));
    assert!(!const_range_non_empty(
        PG_DATERANGEOID,
        true,
        false,
        true,
        1,
        false,
        true,
        10
    ));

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
fn dim_guard_path_tree_evaluation() {
    // Hash join (inner built first): inner is quiet guard dim 0 (strict covered),
    // outer is target scan dim 1.
    let nodes = [
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_BLOCK_IF_TRUE | GF_SCAN_TARGET | GF_SCAN_SUBQ_BLOCK,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_BLOCK_IF_TRUE,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_HASH | GF_BLOCK_IF_TRUE | GF_STRICT_COVERED,
            outer_idx: 0,
            inner_idx: 1,
            guard_dim: 0,
        },
    ];
    let res = eval_dim_guards(&nodes, &[2], &[MODE_INNER_EQUI, MODE_INNER_EQUI], false);
    assert_eq!(res, Some((0b01, 0)));

    // Preserved dim anywhere rejects non-zero guard masks.
    assert_eq!(
        eval_dim_guards(&nodes, &[2], &[MODE_INNER_EQUI, MODE_RIGHT_EQUI], false),
        None
    );

    // NestPath with non-empty guard clears guard bits.
    let nest_nodes = [
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_BLOCK_IF_TRUE,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_BLOCK_IF_TRUE | GF_SCAN_TARGET | GF_SCAN_SUBQ_BLOCK,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_NEST | GF_BLOCK_IF_TRUE | GF_GUARD_NON_EMPTY,
            outer_idx: 0,
            inner_idx: 1,
            guard_dim: 0,
        },
    ];
    assert_eq!(
        eval_dim_guards(&nest_nodes, &[2], &[MODE_INNER_EQUI, MODE_INNER_EQUI], true),
        Some((0, 0))
    );

    // Hash outer-first + Merge join branches.
    let hof_nodes = [
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_BLOCK_IF_TRUE,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_SCAN
                | GF_BLOCK_IF_FALSE
                | GF_BLOCK_IF_TRUE
                | GF_SCAN_TARGET
                | GF_SCAN_SUBQ_BLOCK,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_HASH | GF_HASH_OUTER_FIRST | GF_KEEPS_OUTER,
            outer_idx: 0,
            inner_idx: 1,
            guard_dim: 0,
        },
    ];
    assert_eq!(
        eval_dim_guards(&hof_nodes, &[2], &[MODE_INNER_EQUI, MODE_INNER_EQUI], false),
        Some((0b01, 0b01))
    );

    let merge_nodes = [
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_SCAN_TARGET,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_SCAN | GF_SCAN_TARGET | GF_SCAN_SUBQ_BLOCK,
            outer_idx: -1,
            inner_idx: -1,
            guard_dim: -1,
        },
        GuardPathNode {
            flags: GF_KIND_MERGE
                | GF_MERGE_SORTS_OUTER
                | GF_MERGE_HAS_CLAUSES
                | GF_MERGE_INNERSORT_NIL
                | GF_KEEPS_INNER,
            outer_idx: 0,
            inner_idx: 1,
            guard_dim: 0,
        },
    ];
    assert_eq!(
        eval_dim_guards(&merge_nodes, &[2], &[MODE_INNER_EQUI], true),
        Some((0, 0))
    );

    let pmask = [0b100u64, 0, 0, 0];
    let dmask = [0b1000u64, 0, 0, 0];
    let cands = [[0b100u64, 0, 0, 0], [0b1000u64, 0, 0, 0]];
    assert_eq!(
        pick_quiet_guard_dim(
            &pmask,
            &dmask,
            &cands,
            &[MODE_INNER_EQUI, MODE_INNER_EQUI],
            &[false, false],
            &[false, false],
            2
        ),
        0
    );
}

#[test]
fn star_plan_keys_costs_and_columns() {
    assert_eq!(star_dim_of(&[2, 5, 7], 5), 1);
    assert_eq!(star_dim_of(&[2, 5, 7], 9), -1);

    let mut lm = 0u32;
    assert!(star_join_step(&[2, 5], true, true, 5, &mut lm));
    assert_eq!(lm, 0b10);
    assert!(!star_join_step(&[2, 5], false, true, 2, &mut lm));

    assert_eq!(
        star_joins_ok(&[2, 5], &[JT_LEFT], &[true], &[5]),
        Some(0b10)
    );
    assert_eq!(star_joins_ok(&[2, 5], &[JT_OTHER], &[true], &[5]), None);

    let mut nk = 0u32;
    let mut fa = [0i16; STAR_MAX_KEYS];
    let mut da = [0i16; STAR_MAX_KEYS];
    assert_eq!(star_add_key_slot(&mut nk, &mut fa, &mut da, 1, 2, true), 2);
    assert_eq!(star_add_key_slot(&mut nk, &mut fa, &mut da, 1, 2, true), 1);
    assert_eq!(star_add_key_slot(&mut nk, &mut fa, &mut da, 3, 4, false), 0);
    assert_eq!(nk, 1);

    assert_eq!(
        star_classify_clause_key(
            1,
            &[2, 3],
            0b10,
            false,
            true,
            false,
            true,
            3,
            true,
            1,
            false,
            false
        ),
        (2, 1, true)
    );
    assert_eq!(
        star_classify_clause_key(
            1,
            &[2, 3],
            0b10,
            true,
            false,
            false,
            false,
            0,
            false,
            0,
            false,
            false
        ),
        (1, -1, false)
    );

    assert_eq!(star_empty_none_mask(&[2, 3], 0b10, &[2]), Some(0b01));
    assert_eq!(star_empty_none_mask(&[2, 3], 0b10, &[3]), None);
    assert_eq!(
        star_empty_none_mask_bits(&[2, 3], 0b10, &[1u64 << 2, 0, 0, 0]),
        Some(0b01)
    );
    assert!(star_dim_fits(500.0, true, 1000));
    assert!(!star_dim_fits(501.0, true, 1000));

    let (xs, xt) = star_add_costs(
        &[false, true],
        &[10.0, 20.0],
        &[100.0, 50.0],
        &[true, false],
        1000.0,
        0.0025,
        true,
        4.0,
        0.5,
    );
    assert!((xs - 10.0).abs() < 1e-12);
    assert!(xt > xs);

    assert!(star_path_dominates(25.0, false, false, 20.0, true));
    assert!(!star_path_dominates(25.0, true, false, 20.0, true));
    assert!(star_dims_dominated(
        false,
        false,
        &[10.0, 15.0],
        &[false],
        &[false],
        &[20.0],
        &[true]
    ));

    let mut rtis = [3, 1, 2];
    let mut tups = [100.0, 500.0, 500.0];
    star_sort_facts(&mut rtis, &mut tups);
    assert_eq!(rtis, [1, 2, 3]);

    assert!(star_allow_row_tests(0, false, false, false));
    assert!(star_allow_row_tests(0, true, true, true));
    assert!(star_allow_row_tests(10, false, true, true));

    assert_eq!(star_hoist_pick_dim(&[1, 1], 3, 2), 1);
    assert_eq!(star_hoist_pick_dim(&[0, 1], 3, 2), -1);
    assert!(star_hoist_dim_ok(false, false, MODE_LEFT_EQUI, true, 0, -1));
    assert!(!star_hoist_dim_ok(
        false,
        false,
        MODE_LEFT_EQUI,
        false,
        0,
        -1
    ));
    assert!(star_hoist_param_ok(false, true, true, false));

    let (ok, unord, last, jrow, scale) = star_joined_col_plan(
        true, false, false, true, true, true, false, true, 2, 5, false, false, true, true,
    );
    assert!(ok && unord && last == 2 && jrow && scale == SIFT_AGG_SCALE_DATUM);

    // Probing column shortcut on INNER_EQUI integer key
    assert_eq!(
        star_resolve_column(
            MODE_INNER_EQUI,
            1,
            &[4],
            &[0],
            &[SAGG_SRC_ATTR],
            &[0],
            &[0],
            0,
            &[INT4OID],
            &[INT4OID],
            &[9],
            0,
            &[],
            &[],
            4,
            INT4OID,
            0,
            SAGG_C_I32,
            true,
        ),
        (1, 9, 0)
    );
    // Numeric never shortcuts to probing col -> allocates new payload slot
    assert_eq!(
        star_resolve_column(
            MODE_INNER_EQUI,
            1,
            &[4],
            &[0],
            &[SAGG_SRC_ATTR],
            &[0],
            &[0],
            0,
            &[NUMERICOID],
            &[NUMERICOID],
            &[9],
            0,
            &[],
            &[],
            4,
            NUMERICOID,
            0,
            SAGG_C_I64,
            false,
        ),
        (3, 0, SIFT_AGG_SCALE_DATUM)
    );
}

#[test]
fn join_plan_roles_ec_clauses_and_validation() {
    let mut d0 = JoinDimIr {
        mode: MODE_INNER_EQUI,
        nkeys: 1,
        flags: JDF_IS_BASEREL | JDF_REL_OK,
        ..JoinDimIr::default()
    };
    d0.rels.add_member(2);

    let mut d1 = JoinDimIr {
        mode: MODE_RIGHT_EQUI,
        nkeys: 1,
        ojrelid: 10,
        flags: JDF_IS_BASEREL | JDF_REL_OK | JDF_CLOSING,
        ..JoinDimIr::default()
    };
    d1.rels.add_member(3);
    d1.under.add_member(1);
    d1.under.add_member(2);

    let mut sh = JoinShapeIr {
        fact_relid: 1,
        elem_relid: 4,
        nd: 2,
        nmain: 2,
        flags: JSF_ELEM_NEST_OK | JSF_OUTER_COVERED_OK | JSF_HAS_AGGS,
        ..JoinShapeIr::default()
    };
    sh.dims[0] = d0;
    sh.dims[1] = d1;

    assert_eq!(sh.role_of_rel(1), ROLE_FACT);
    assert_eq!(sh.role_of_rel(4), ROLE_ELEM);
    assert_eq!(sh.role_of_rel(2), 0);
    assert_eq!(sh.role_of_rel(3), 1);
    assert_eq!(sh.role_of_rel(99), ROLE_NONE);

    let mut m_fact = RelMask::empty();
    m_fact.add_member(1);
    let mut m_dim0 = RelMask::empty();
    m_dim0.add_member(2);
    let mut m_both = m_fact.union(&m_dim0);
    assert_eq!(sh.expr_role(&m_both, false, false), 0);
    assert_eq!(sh.single_role(&m_both, false), ROLE_NONE);
    assert!(sh.within_one_dim(&m_dim0));
    assert!(!sh.within_one_dim(&m_both));

    let mems = [
        EcMemberIr {
            var_in_base: m_fact,
            role: ROLE_FACT,
            dim_key_role: ROLE_FACT,
            single_role: ROLE_FACT,
            is_plain_var: true,
            probe_pgexpr_ok: true,
            matches_probe_later: false,
        },
        EcMemberIr {
            var_in_base: m_dim0,
            role: 0,
            dim_key_role: 0,
            single_role: 0,
            is_plain_var: true,
            probe_pgexpr_ok: true,
            matches_probe_later: false,
        },
    ];
    let mut kdims = [0i32; 4];
    let mut kmems = [0i32; 4];
    assert_eq!(
        eval_equivalence_class(&sh, true, &mems, &mut kdims, &mut kmems),
        (3, 0, ROLE_FACT, 1)
    );
    assert_eq!(kdims[0], 0);
    assert_eq!(kmems[0], 1);

    assert!(join_can_place_key(
        &sh,
        true,
        &m_both,
        &m_both,
        &RelMask::empty(),
        ROLE_FACT,
        true,
        0
    ));
    // Pushed-down quiet filter under RIGHT join moves to ON clause of dim 1
    assert_eq!(
        classify_other_clause(&sh, true, false, false, &m_both, &m_both, &RelMask::empty()),
        (2, 1)
    );
    // Raising filter under RIGHT join is rejected
    assert_eq!(
        classify_other_clause(&sh, true, false, true, &m_both, &m_both, &RelMask::empty()),
        (0, -1)
    );

    assert!(jsonb_array_key_types_ok(
        &[INT4OID, TEXTOID],
        &[INT8OID, TEXTOID],
        &[false, false],
        &[true, true]
    ));
    assert!(!jsonb_array_key_types_ok(
        &[FLOAT8OID],
        &[FLOAT8OID],
        &[false],
        &[true]
    ));
    assert!(join_int_key(SAGG_C_I32, INT4OID));
    assert!(!join_int_key(SAGG_C_I64, NUMERICOID));

    assert!(validate_join_shape(&sh, &[]));
    sh.flags |= JSF_SEMI | JSF_HAS_RESID;
    m_both.add_member(3);
    assert!(!validate_join_shape(&sh, &[m_both]));

    assert!(join_key_prune_eligible(
        false,
        MODE_INNER_EQUI,
        false,
        false
    ));
    assert!(join_key_prune_eligible(
        false,
        MODE_RIGHT_EQUI,
        false,
        false
    ));
    assert!(!join_key_prune_eligible(
        false,
        MODE_RIGHT_EQUI,
        true,
        false
    ));
    assert!((join_add_total_cost(10.0, true, 5.0, 10, &[8.0], &[3.0]) - 20.0).abs() < 1e-12);
    assert!(join_subqual_cost_ok(1.0, 2.0, 0.5, 1.0));
    assert!(!join_subqual_cost_ok(1.0, 2.0, 1.0, 2.0));
    let _ = (
        MODE_FULL_EQUI,
        MODE_ANTI_EQUI,
        JDF_HAS_ON,
        JDF_KEY_NEEDS_LOOKUP,
    );
}

#[test]
fn star_lazy_chains_tiebreak_and_shared_merge() {
    assert!(lazy_key_type_ok(INT2OID));
    assert!(lazy_key_type_ok(TEXTOID));
    assert!(!lazy_key_type_ok(FLOAT8OID));

    assert!(lazy_try_eligible(
        MODE_LEFT_EQUI,
        0,
        2,
        false,
        0,
        0,
        0,
        &[STAR_SSC_INT, STAR_SSC_STR],
        &[true, true],
        false,
    ));
    assert!(!lazy_try_eligible(
        MODE_INNER_EQUI,
        0,
        1,
        false,
        0,
        0,
        0,
        &[STAR_SSC_INT],
        &[true],
        false,
    ));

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
        index_matches_tiebreak(
            3,
            0,
            1,
            2,
            &[4, 5],
            &[PG_INDOPTION_DESC | PG_INDOPTION_NULLS_FIRST, 0],
            &[0, 0],
            &[BT_GREATER, BT_LESS],
            &[4, 5],
            &[0, 0],
            &[true, false],
        ),
        SCAN_DIR_FORWARD
    );
    assert_eq!(
        index_matches_tiebreak(
            2,
            0,
            1,
            1,
            &[4],
            &[0],
            &[0],
            &[BT_GREATER],
            &[4],
            &[0],
            &[true],
        ),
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

#[test]
fn join_push_and_star_leaves_behavior() {
    assert!(push_rows_max(0) >= 1024.0);
    assert!(push_key_type_ok(INT4OID) && push_key_type_ok(DATEOID));
    assert!(!push_key_type_ok(TEXTOID));
    assert!(push_query_eligible(
        true, false, true, false, false, false, false, false, 2, true, 1, true
    ));
    assert_eq!(push_classify_join_vars(1, 2, 2, INT8OID, 1, INT4OID), 2);
    assert!((push_skew_charge(100.0, 1_000_000, 10.0, 1000.0, 250.0) - 4.0).abs() < 1e-12);

    let (st, tot) = push_charge_probe_cost(
        4.0, 1.0, true, 10.0, 5.0, 100.0, 1000.0, 1.0, 0.005, 0.01, 2.0, 20.0,
    );
    assert!(tot > 20.0 && st > 2.0);
    let (ps, pt, pr) = push_path_costs(
        5.0, 10.0, 1.0, 4.0, 0.5, 1000.0, 2, 0.25, 0.01, 250.0, 0.0025, 50.0, 0.5,
    );
    assert!((ps - 6.5).abs() < 1e-12 && pt > ps && (pr - 25.0).abs() < 1e-12);

    let mut dv = false;
    let mut dj = false;
    let mut loops = 1.0;
    let step = PushProbeStep {
        kind: 2,
        flags: 1,
        outer_rows: 12.0,
    };
    assert_eq!(push_probe_step(&step, &mut dv, &mut dj, &mut loops), 1);
    assert!((loops - 12.0).abs() < 1e-12);

    assert_eq!(push_now_ts_op_kind(PG_F_TIMESTAMPTZ_PL_INTERVAL, 2), 1);
    assert_eq!(push_now_ts_op_kind(PG_F_TIMESTAMPTZ_MI_INTERVAL, 2), 2);
    assert_eq!(push_now_ts_op_kind(PG_F_INTERVAL_PL_TIMESTAMPTZ, 2), 3);
    assert!(push_now_fn_ok(PG_F_NOW, 0));
    assert!(push_now_ts_bounds_ok(true, 0, -30, 30));
    assert!(!push_now_ts_bounds_ok(false, PG_END_TIMESTAMP, 0, 1));
    assert!(!push_now_ts_bounds_ok(false, PG_MIN_TIMESTAMP, -1, 0));

    let mut buf = [0i64; 4];
    let mut n = 0usize;
    let mut sorted = 0usize;
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 10), 0);
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 10), 1);
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 5), 0);
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 20), 0);
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 5), 0);
    // Buffer full -> sorts & deduplicates [5, 10, 20], then inserts 7.
    assert_eq!(push_keys_ingest_one(&mut buf, &mut n, &mut sorted, 7), 0);
    assert_eq!(push_sort_unique_i64(&mut buf[..n]), 4);
    assert_eq!(&buf[..4], &[5, 7, 10, 20]);

    let (arr, chunk) =
        push_scan_chunk_plan(PUSH_SORTED_MIN_VALS + 1, 1 << 20, 4096, 1 << 20, false);
    assert!(!arr && chunk > 0);
    let (arr_u, _) = push_scan_chunk_plan(PUSH_SORTED_MIN_VALS + 1, 1 << 20, 4096, 1 << 20, true);
    assert!(arr_u);

    let mut coll = PushKeyCollector::new(4096);
    assert!(coll.insert(30));
    assert!(coll.insert(10));
    assert!(coll.insert(30));
    assert!(coll.insert(20));
    let (keys, used) = coll.finish();
    assert_eq!(keys, &[10, 20, 30]);
    assert_eq!(used, 256 * 8);

    // star_leaves tests
    let mut oids = [10u32, 20, 30, 0];
    assert_eq!(leaves_order_candidates(30, &mut oids, 3), 3);
    assert_eq!(&oids[..3], &[30, 10, 20]);
    assert!(leaves_table_col_ok(true, SVEC_BOOL));
    assert!(!leaves_table_col_ok(false, SVEC_BOOL));
    assert!(!leaves_table_col_ok(false, SVEC_DATUM));
    assert!(leaves_scan_atts_ok(true, 8, -7));
    assert!(!leaves_scan_atts_ok(true, 7, -7));
    assert_eq!(leaves_ios_var_action(65002, 2, 0, 65002, 1, 3), 2);
    assert_eq!(leaves_ios_var_action(1, 2, 0, 65002, 1, 3), 1);
    assert!(leaves_ios_target_var_ok(1, 0, 3, 1));
    assert_eq!(
        leaves_qual_push_step(false, false, true, true),
        (false, true)
    );
    assert_eq!(
        leaves_qual_push_step(false, true, true, true),
        (true, false)
    );
    assert_eq!(leaves_next_active_row(&[0b10100], 0, 10), 2);
    assert_eq!(leaves_next_active_row(&[0b10100], 3, 10), 4);
    assert_eq!(leaves_next_active_row(&[0b10100], 5, 10), -1);
    assert!(leaves_bit_set(&[1u64 << 42], 42));
    assert!(!leaves_bit_set(&[1u64 << 42], 41));
}
