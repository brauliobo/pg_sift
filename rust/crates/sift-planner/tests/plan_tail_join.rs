use sift_abi::pg::{
    BTLESS_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, DATEOID, FLOAT4OID, FLOAT8OID, INT4OID,
    INT8OID, INVALID_OID, NUMERICOID, TEXTOID,
};
use sift_planner::join::pair_period::PG_DATE_LAST_FINITE_DAY;
use sift_planner::join::pair_period::pair_flag_attno_valid;
use sift_planner::join::pair_period::pair_need_block;
use sift_planner::join::pair_period::pair_resid_slot_plan;
use sift_planner::join::pair_period::plan_bounds_range;
use sift_planner::plan_tail::AvgNumCast;
use sift_planner::plan_tail::AvgOuterPlan;
use sift_planner::plan_tail::DateShiftKeyPlan;
use sift_planner::plan_tail::DimKeyId;
use sift_planner::plan_tail::PG_AGGKIND_NORMAL;
use sift_planner::plan_tail::PG_BOOLTEST_IS_NOT_TRUE;
use sift_planner::plan_tail::PG_BOOLTEST_IS_TRUE;
use sift_planner::plan_tail::PG_F_COUNT_ANY;
use sift_planner::plan_tail::PG_F_COUNT_STAR;
use sift_planner::plan_tail::PG_F_DATE_MI_INTERVAL;
use sift_planner::plan_tail::PG_F_DATE_MII;
use sift_planner::plan_tail::PG_F_DATE_PL_INTERVAL;
use sift_planner::plan_tail::PG_F_DATE_PLI;
use sift_planner::plan_tail::PG_F_DATE_TIMESTAMP;
use sift_planner::plan_tail::PG_F_FLOAT4_INT8;
use sift_planner::plan_tail::PG_F_FLOAT8_INT8;
use sift_planner::plan_tail::PG_F_INTEGER_PL_DATE;
use sift_planner::plan_tail::PG_F_INTERVAL_PL_DATE;
use sift_planner::plan_tail::PG_F_NUMERIC_INT8;
use sift_planner::plan_tail::PG_RELKIND_MATVIEW;
use sift_planner::plan_tail::PG_RELKIND_PARTITIONED_TABLE;
use sift_planner::plan_tail::PG_RELKIND_RELATION;
use sift_planner::plan_tail::SAGG_SRC_DIM;
use sift_planner::plan_tail::SIFT_AGG_XFLAG_VATT;
use sift_planner::plan_tail::SIFT_AGG_XTESTS;
use sift_planner::plan_tail::copies_cast_func_oid;
use sift_planner::plan_tail::freg_commit_slot;
use sift_planner::plan_tail::is_xflag_vatt;
use sift_planner::plan_tail::plan_avg_outer_coercion;
use sift_planner::plan_tail::plan_dim_wide_ref_slot;
use sift_planner::plan_tail::plan_presence_qual;
use sift_planner::plan_tail::pt_date_op_kind;
use sift_planner::plan_tail::pt_func_name_code;
use sift_planner::plan_tail::pt_is_plain_count_agg;
use sift_planner::plan_tail::relkind_notnull_eligible;
use sift_planner::plan_tail::upsert_bounded_slot;
use sift_planner::plan_tail::upsert_dim_key_slot;
use sift_planner::plan_tail::upsert_unbinned_col_key;
use sift_planner::plan_tail::{PlanDateShiftKeysArgs, plan_date_shift_keys};

#[test]
fn func_name_and_date_op_classifiers() {
    let names: &[(&[u8], u64)] = &[
        (b"count", 1),
        (b"sum", 2),
        (b"avg", 3),
        (b"min", 4),
        (b"max", 5),
        (b"bool_and", 6),
        (b"bool_or", 7),
        (b"string_agg", 8),
        (b"array_agg", 9),
        (b"stddev", 0),
        (b"", 0),
    ];
    for &(name, want) in names {
        assert_eq!(pt_func_name_code(name), want);
    }

    let ops: &[(u32, u64)] = &[
        (PG_F_DATE_PLI, 1),
        (PG_F_DATE_MII, 2),
        (PG_F_INTEGER_PL_DATE, 3),
        (PG_F_DATE_PL_INTERVAL, 4),
        (PG_F_DATE_MI_INTERVAL, 5),
        (PG_F_INTERVAL_PL_DATE, 6),
        (PG_F_DATE_TIMESTAMP, 7),
        (INVALID_OID, 0),
        (PG_F_COUNT_STAR, 0),
    ];
    for &(oid, want) in ops {
        assert_eq!(pt_date_op_kind(oid), want);
    }

    assert!(pt_is_plain_count_agg(
        0,
        PG_AGGKIND_NORMAL,
        PG_F_COUNT_STAR,
        INT8OID
    ));
    assert!(pt_is_plain_count_agg(
        0,
        PG_AGGKIND_NORMAL,
        PG_F_COUNT_ANY,
        INT8OID
    ));
    assert!(!pt_is_plain_count_agg(
        1,
        PG_AGGKIND_NORMAL,
        PG_F_COUNT_STAR,
        INT8OID
    ));
    assert!(!pt_is_plain_count_agg(0, b'o', PG_F_COUNT_STAR, INT8OID));
    assert!(!pt_is_plain_count_agg(
        0,
        PG_AGGKIND_NORMAL,
        PG_F_DATE_PLI,
        INT8OID
    ));
    assert!(!pt_is_plain_count_agg(
        0,
        PG_AGGKIND_NORMAL,
        PG_F_COUNT_STAR,
        INT4OID
    ));
}

#[test]
fn notnull_relkind_and_date_shift_placement() {
    assert!(relkind_notnull_eligible(PG_RELKIND_RELATION, 1));
    assert!(relkind_notnull_eligible(PG_RELKIND_PARTITIONED_TABLE, 3));
    assert!(relkind_notnull_eligible(PG_RELKIND_MATVIEW, 2));
    assert!(!relkind_notnull_eligible(b'f', 1));
    assert!(!relkind_notnull_eligible(b'v', 1));
    assert!(!relkind_notnull_eligible(PG_RELKIND_RELATION, 0));
    assert!(!relkind_notnull_eligible(PG_RELKIND_RELATION, -1));

    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 2,
            max_keys: 32,
            base_derive: 0,
            base_typid: DATEOID,
            has_base: false,
            has_shift: true,
            shift_derive: 0,
            shift_src: SAGG_SRC_DIM,
            has_shift_var: false
        }),
        Some(DateShiftKeyPlan {
            append_base: true,
            append_shift: true,
        })
    );
    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 31,
            max_keys: 32,
            base_derive: 0,
            base_typid: DATEOID,
            has_base: false,
            has_shift: true,
            shift_derive: 0,
            shift_src: SAGG_SRC_DIM,
            has_shift_var: false
        }),
        None
    );
    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 31,
            max_keys: 32,
            base_derive: 0,
            base_typid: DATEOID,
            has_base: true,
            has_shift: true,
            shift_derive: 0,
            shift_src: SAGG_SRC_DIM,
            has_shift_var: false
        }),
        Some(DateShiftKeyPlan {
            append_base: false,
            append_shift: true,
        })
    );
    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 0,
            max_keys: 32,
            base_derive: 1,
            base_typid: DATEOID,
            has_base: false,
            has_shift: false,
            shift_derive: 0,
            shift_src: 0,
            has_shift_var: false
        }),
        None
    );
    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 0,
            max_keys: 32,
            base_derive: 0,
            base_typid: INT4OID,
            has_base: false,
            has_shift: false,
            shift_derive: 0,
            shift_src: 0,
            has_shift_var: false
        }),
        None
    );
    assert_eq!(
        plan_date_shift_keys(PlanDateShiftKeysArgs {
            nkeys: 0,
            max_keys: 32,
            base_derive: 0,
            base_typid: DATEOID,
            has_base: false,
            has_shift: true,
            shift_derive: 0,
            shift_src: 0,
            has_shift_var: false
        }),
        None
    );
}

#[test]
fn filter_presence_fcol_and_freg_decisions() {
    assert_eq!(plan_presence_qual(false, false, false, 0), Some(true));
    assert_eq!(
        plan_presence_qual(false, false, true, PG_BOOLTEST_IS_TRUE),
        Some(true)
    );
    assert_eq!(
        plan_presence_qual(false, false, true, PG_BOOLTEST_IS_NOT_TRUE),
        Some(false)
    );
    assert_eq!(plan_presence_qual(false, false, true, 2), None);
    assert_eq!(plan_presence_qual(true, false, false, 0), None);
    assert_eq!(
        plan_presence_qual(true, true, true, PG_BOOLTEST_IS_NOT_TRUE),
        Some(false)
    );

    assert!(is_xflag_vatt(true, SIFT_AGG_XFLAG_VATT));
    assert!(is_xflag_vatt(
        true,
        SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS - 1
    ));
    assert!(!is_xflag_vatt(true, SIFT_AGG_XFLAG_VATT - 1));
    assert!(!is_xflag_vatt(true, SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS));
    assert!(!is_xflag_vatt(false, SIFT_AGG_XFLAG_VATT));

    assert_eq!(upsert_bounded_slot(3, 128, Some(1)), Some((1, false)));
    assert_eq!(upsert_bounded_slot(3, 128, None), Some((3, true)));
    assert_eq!(upsert_bounded_slot(128, 128, None), None);

    assert_eq!(freg_commit_slot(-1, 0), None);
    assert_eq!(freg_commit_slot(0, 0), Some((true, 1)));
    assert_eq!(freg_commit_slot(1, 3), Some((false, 2)));
}

#[test]
fn rows_out_slots_and_dim_wide_ref_planning() {
    let k0 = DimKeyId {
        src: SAGG_SRC_DIM,
        dim: 0,
        slot: 0,
        attno: 0,
    };
    let k1 = DimKeyId {
        src: SAGG_SRC_DIM,
        dim: 1,
        slot: 2,
        attno: 0,
    };
    assert_eq!(upsert_dim_key_slot(&[k0], 32, k0), Some((0, false)));
    assert_eq!(upsert_dim_key_slot(&[k0], 32, k1), Some((1, true)));
    assert_eq!(upsert_dim_key_slot(&[k0], 1, k1), None);

    assert_eq!(
        upsert_unbinned_col_key(3, 32, &[0], true, |k| k == 0 || k == 2),
        Some((2, false))
    );
    assert_eq!(
        upsert_unbinned_col_key(2, 32, &[0], false, |k| k == 0),
        None
    );
    assert_eq!(
        upsert_unbinned_col_key(2, 32, &[0], true, |k| k == 0),
        Some((2, true))
    );
    assert_eq!(upsert_unbinned_col_key(32, 32, &[], true, |_| false), None);

    assert_eq!(plan_dim_wide_ref_slot(0, -1, &[], &[], 0, 8), None);
    assert_eq!(plan_dim_wide_ref_slot(3, 8, &[], &[], 0, 8), None);
    assert_eq!(plan_dim_wide_ref_slot(3, -1, &[(3, 0)], &[], 0, 8), None);
    assert_eq!(
        plan_dim_wide_ref_slot(3, -1, &[(3, 2)], &[(4, 0), (5, 0)], 0b10, 8),
        Some((1, false))
    );
    assert_eq!(
        plan_dim_wide_ref_slot(3, -1, &[(1, 0)], &[(2, 0)], 0, 8),
        Some((1, true))
    );
    assert_eq!(
        plan_dim_wide_ref_slot(3, -1, &[], &[(2, 0), (4, 0)], 0, 2),
        None
    );
}

#[test]
fn shared_reduce_coercion_planning() {
    assert_eq!(copies_cast_func_oid(FLOAT8OID), PG_F_FLOAT8_INT8);
    assert_eq!(copies_cast_func_oid(FLOAT4OID), PG_F_FLOAT4_INT8);
    assert_eq!(copies_cast_func_oid(NUMERICOID), PG_F_NUMERIC_INT8);
    assert_eq!(copies_cast_func_oid(INT8OID), INVALID_OID);

    assert_eq!(
        plan_avg_outer_coercion(FLOAT8OID, FLOAT8OID),
        AvgOuterPlan {
            num_cast: AvgNumCast::None,
            den_to_float8: true,
            zero_is_float8: true,
        }
    );
    assert_eq!(
        plan_avg_outer_coercion(FLOAT4OID, FLOAT8OID),
        AvgOuterPlan {
            num_cast: AvgNumCast::Float4ToFloat8,
            den_to_float8: true,
            zero_is_float8: true,
        }
    );
    assert_eq!(
        plan_avg_outer_coercion(INT8OID, NUMERICOID),
        AvgOuterPlan {
            num_cast: AvgNumCast::CoerceToNumeric,
            den_to_float8: false,
            zero_is_float8: false,
        }
    );
    assert_eq!(
        plan_avg_outer_coercion(NUMERICOID, NUMERICOID),
        AvgOuterPlan {
            num_cast: AvgNumCast::None,
            den_to_float8: false,
            zero_is_float8: false,
        }
    );
}

#[test]
fn join_pair_and_period_bounds_planning() {
    assert!(pair_flag_attno_valid(SIFT_AGG_XFLAG_VATT, 1));
    assert!(!pair_flag_attno_valid(SIFT_AGG_XFLAG_VATT, 0));
    assert!(!pair_flag_attno_valid(SIFT_AGG_XFLAG_VATT + 3, 3));
    assert!(!pair_flag_attno_valid(
        SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS,
        32
    ));
    assert_eq!(pair_resid_slot_plan(4, 16, Some(2)), Some((2, false)));
    assert_eq!(pair_resid_slot_plan(4, 16, None), Some((4, true)));
    assert_eq!(pair_resid_slot_plan(16, 16, None), None);

    assert!(!pair_need_block(
        false, 0.0, false, false, false, false, false
    ));
    assert!(pair_need_block(
        false, 0.1, false, false, false, false, false
    ));
    assert!(pair_need_block(
        false, 0.0, false, false, false, true, false
    ));

    let p_int4 = plan_bounds_range(INT4OID, true, true);
    assert_eq!(p_int4.date_last_finite_day, PG_DATE_LAST_FINITE_DAY);
    assert_eq!(p_int4.cmp_strategy, BTLESSEQUAL_STRATEGY_NUMBER);
    assert_eq!(p_int4.flags, *b"[]\0");
    assert_eq!(p_int4.int_max_nullif_width, 4);
    assert!(!p_int4.need_date_lo_arm);
    assert!(!p_int4.need_date_hi_arm);

    let p_int8 = plan_bounds_range(INT8OID, false, true);
    assert_eq!(p_int8.cmp_strategy, BTLESS_STRATEGY_NUMBER);
    assert_eq!(p_int8.flags, *b"(]\0");
    assert_eq!(p_int8.int_max_nullif_width, 8);

    let p_date_open_closed = plan_bounds_range(DATEOID, false, true);
    assert!(p_date_open_closed.need_date_lo_arm);
    assert!(p_date_open_closed.date_lo_unbounded);
    assert!(p_date_open_closed.need_date_hi_arm);
    assert_eq!(p_date_open_closed.date_hi_flags, *b"()\0");
    assert_eq!(p_date_open_closed.int_max_nullif_width, 0);

    let p_date_closed_closed = plan_bounds_range(DATEOID, true, true);
    assert!(!p_date_closed_closed.need_date_lo_arm);
    assert!(p_date_closed_closed.need_date_hi_arm);
    assert_eq!(p_date_closed_closed.date_hi_flags, *b"[)\0");

    let p_text = plan_bounds_range(TEXTOID, true, false);
    assert_eq!(p_text.flags, *b"[)\0");
    assert_eq!(p_text.int_max_nullif_width, 0);
    assert!(!p_text.need_date_lo_arm);
    assert!(!p_text.need_date_hi_arm);
}
