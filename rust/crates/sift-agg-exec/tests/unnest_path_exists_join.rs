//! Unit tests for `sift_agg_exec::{unnest_path, unnest_exists, unnest_dead, join_exec_driver}`.

use sift_abi::agg::{
    SAGG_C_I32, SAGG_C_TEXT, SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE,
};
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_agg_exec::join_exec_driver::{
    JDRV_DONE, JDRV_FINISH_PROBE, JDRV_PROBE_ROW, JDRV_PULL_OBATCH, JDRV_START,
    JDRV_TRY_DRAIN_NEXT, JDRV_TRY_PROBE_NEXT, JEV_DRAIN_EOF, JEV_OBATCH_EOF, JEV_OBATCH_OK,
    JEV_PROBE_NEXT_MISS, JEV_PROBED_ROW, JEV_STARTED, JOIN_TYPE_FULL, JOIN_TYPE_LEFT,
    JoinExecDriver, JoinPlanHeader, decode_join_plan_ints, grow_side_buf_cap, join_type_label,
    next_active_row,
};
use sift_agg_exec::unnest::dead::RecFnLayout;
use sift_agg_exec::unnest::dead::TwoFilterDimMeta;
use sift_agg_exec::unnest::dead::classify_two_filter_dims;
use sift_agg_exec::unnest::dead::compute_recfn_layout;
use sift_agg_exec::unnest::dead::find_dead_left_dim;
use sift_agg_exec::unnest::dead::find_unused_left_dim;
use sift_agg_exec::unnest::dead::jexpr_injective_col_ok;
use sift_agg_exec::unnest::dead::numeric_f8_needs_tiebreak;
use sift_agg_exec::unnest::dead::numeric_f8_tiebreak;
use sift_agg_exec::unnest::dead::test_dim_direct_key_status;
use sift_agg_exec::unnest::dead::{BindDeadLookupAttnumsArgs, bind_dead_lookup_attnums};
use sift_agg_exec::unnest::dead::{TestDimOuterHeaderOkArgs, test_dim_outer_header_ok};
use sift_agg_exec::unnest::dead::{TestDimOuterKeyOkArgs, test_dim_outer_key_ok};
use sift_agg_exec::unnest::exists::ELEM_FN_EACH;
use sift_agg_exec::unnest::exists::ELEM_FN_ELEMS_TEXT;
use sift_agg_exec::unnest::exists::ELEM_FN_MEMBERS;
use sift_agg_exec::unnest::exists::ELEM_FN_RECORDSET;
use sift_agg_exec::unnest::exists::VREAD_CAST;
use sift_agg_exec::unnest::exists::cmp_op_from_strategies;
use sift_agg_exec::unnest::exists::elem_null_cast_raises;
use sift_agg_exec::unnest::exists::find_subplan_param;
use sift_agg_exec::unnest::exists::find_test_info_idx;
use sift_agg_exec::unnest::exists::members_cast_type_ok;
use sift_agg_exec::unnest::exists::normalize_exists_fn;
use sift_agg_exec::unnest::exists::outer_cmp_types_ok;
use sift_agg_exec::unnest::exists::select_elems_leaf_type;
use sift_agg_exec::unnest::exists::test_need_code;
use sift_agg_exec::unnest::exists::unnest_exists_cost;
use sift_agg_exec::unnest::exists::{ExistsSubplanFlagsOkArgs, exists_subplan_flags_ok};
use sift_agg_exec::unnest::exists::{ResolveArrayLengthLeafArgs, resolve_array_length_leaf};
use sift_agg_exec::unnest::exists::{ReuseFixedStreamCheckArgs, reuse_fixed_stream_check};
use sift_agg_exec::unnest::path::ELEM_KIND_ABSENT;
use sift_agg_exec::unnest::path::ELEM_KIND_JNULL;
use sift_agg_exec::unnest::path::ELEM_KIND_VALUE;
use sift_agg_exec::unnest::path::PNODE_AND;
use sift_agg_exec::unnest::path::PNODE_ATOM;
use sift_agg_exec::unnest::path::PNODE_NOT;
use sift_agg_exec::unnest::path::PNODE_OR;
use sift_agg_exec::unnest::path::PathAtomSpec;
use sift_agg_exec::unnest::path::PathExprNode;
use sift_agg_exec::unnest::path::PathPredTerm;
use sift_agg_exec::unnest::path::commute_cmp_op;
use sift_agg_exec::unnest::path::compile_path_filter_cnf;
use sift_agg_exec::unnest::path::expand_atom_clause;
use sift_agg_exec::unnest::path::int_fits_oid;
use sift_agg_exec::unnest::path::negate_cmp_op;
use sift_agg_exec::unnest::path::path_recheck_rows;
use sift_agg_exec::unnest::path::validate_int_pattern;
use sift_agg_exec::unnest::plan::SAGG_J_INNER_EQUI;
use sift_agg_exec::unnest::plan::SAGG_J_LEFT_EQUI;
use sift_agg_exec::unnest::plan::SAGG_J_RANGE_SMALL;

#[test]
fn unnest_path_cnf_and_recheck() {
    assert_eq!(negate_cmp_op(SCMP_LT), SCMP_GE);
    assert_eq!(commute_cmp_op(SCMP_LE), SCMP_GE);
    assert!(int_fits_oid(INT2OID, 32767));
    assert!(!int_fits_oid(INT2OID, 32768));

    let atom_eq = PathAtomSpec {
        lit_kind: b'n',
        op: SCMP_EQ,
        member_type: INT4OID,
        num_int_ok: true,
        num_int_val: 42,
        vcol: 0,
        kcol: 1,
        ..Default::default()
    };
    let atom_null = PathAtomSpec {
        lit_kind: b'z',
        op: SCMP_EQ,
        member_type: INT4OID,
        vcol: 2,
        kcol: 3,
        ..Default::default()
    };
    let pos = expand_atom_clause(&atom_eq, 0, false).unwrap();
    assert_eq!(pos.len(), 1);
    assert!(!pos[0].is_kind && pos[0].op == SCMP_EQ);
    let neg = expand_atom_clause(&atom_eq, 0, true).unwrap();
    assert_eq!(neg.len(), 3);
    assert_eq!(neg[0].arg, ELEM_KIND_ABSENT);
    assert_eq!(neg[1].arg, ELEM_KIND_JNULL);
    assert_eq!(neg[2].op, SCMP_NE);

    let null_pos = expand_atom_clause(&atom_null, 1, false).unwrap();
    assert_eq!(
        null_pos,
        vec![PathPredTerm {
            col: 3,
            typid: INT8OID,
            op: SCMP_EQ,
            arg: ELEM_KIND_JNULL,
            is_kind: true,
            _pad: [0; 3],
        }]
    );
    let null_neg = expand_atom_clause(&atom_null, 1, true).unwrap();
    assert_eq!(null_neg.len(), 2);
    assert_eq!(null_neg[1].arg, ELEM_KIND_VALUE);

    // !(atom0 && atom1) -> (!atom0) || (!atom1) -> 1 clause of 3 + 2 = 5 terms
    let nodes = [
        PathExprNode {
            kind: PNODE_ATOM,
            lhs: 0,
            rhs: 0,
            _pad: 0,
        },
        PathExprNode {
            kind: PNODE_ATOM,
            lhs: 1,
            rhs: 0,
            _pad: 0,
        },
        PathExprNode {
            kind: PNODE_AND,
            lhs: 0,
            rhs: 1,
            _pad: 0,
        },
        PathExprNode {
            kind: PNODE_NOT,
            lhs: 2,
            rhs: 0,
            _pad: 0,
        },
    ];
    let cnf = compile_path_filter_cnf(&nodes, &[atom_eq, atom_null], 3, false).unwrap();
    assert_eq!(cnf.len(), 1);
    assert_eq!(cnf[0].len(), 5);
    // Strict mode forbids NOT
    assert!(compile_path_filter_cnf(&nodes, &[atom_eq, atom_null], 3, true).is_none());

    // (a0 || a1) -> 1 clause of 2 terms; (a0 && a1) -> 2 clauses of 1 term
    let nodes_or = [
        PathExprNode {
            kind: PNODE_ATOM,
            lhs: 0,
            rhs: 0,
            _pad: 0,
        },
        PathExprNode {
            kind: PNODE_ATOM,
            lhs: 1,
            rhs: 0,
            _pad: 0,
        },
        PathExprNode {
            kind: PNODE_OR,
            lhs: 0,
            rhs: 1,
            _pad: 0,
        },
    ];
    let cnf_or = compile_path_filter_cnf(&nodes_or, &[atom_eq, atom_null], 2, true).unwrap();
    assert_eq!(cnf_or.len(), 1);
    assert_eq!(cnf_or[0].len(), 2);

    assert_eq!(
        validate_int_pattern(&[5, 2, 5, 9], INT4OID, 8),
        Some(vec![5, 2, 9])
    );
    assert!(validate_int_pattern(&[100_000], INT2OID, 8).is_none());

    // Bitmap recheck: row 0 has 1.5 (match), row 1 has 1.5 invalid (keep), row 2 has 2.0 (keep)
    let mut held = [0b111u64];
    let values = [1.5, 1.5, 2.0];
    let valid = [0b101u64];
    let offsets = [0u32, 1, 2, 3];
    path_recheck_rows(&mut held, 3, &values, &valid, &offsets, 1.5);
    assert_eq!(held[0], 0b110u64);
}

#[test]
fn unnest_exists_and_members_helpers() {
    assert!(exists_subplan_flags_ok(ExistsSubplanFlagsOkArgs {
        has_sub_rel: true,
        has_aggs: false,
        has_window_funcs: false,
        has_target_srfs: false,
        has_group_clause: false,
        has_having_qual: false,
        has_limit_count: false,
        has_limit_offset: false,
        has_distinct_clause: false,
        has_row_marks: false,
        has_set_ops: false,
        has_cte_list: false
    }));
    assert!(!exists_subplan_flags_ok(ExistsSubplanFlagsOkArgs {
        has_sub_rel: true,
        has_aggs: true,
        has_window_funcs: false,
        has_target_srfs: false,
        has_group_clause: false,
        has_having_qual: false,
        has_limit_count: false,
        has_limit_offset: false,
        has_distinct_clause: false,
        has_row_marks: false,
        has_set_ops: false,
        has_cte_list: false
    }));
    assert_eq!(cmp_op_from_strategies(&[1], &[]), Some(SCMP_LT));
    assert_eq!(cmp_op_from_strategies(&[5], &[]), Some(SCMP_GT));
    assert_eq!(cmp_op_from_strategies(&[], &[3]), Some(SCMP_NE));
    assert_eq!(cmp_op_from_strategies(&[], &[]), None);

    assert!(outer_cmp_types_ok(FLOAT8OID, FLOAT8OID));
    assert!(outer_cmp_types_ok(INT4OID, INT8OID));
    assert!(!outer_cmp_types_ok(INT4OID, FLOAT8OID));
    assert_eq!(find_subplan_param(&[10, 20, 30], 20), Some(1));
    assert_eq!(find_subplan_param(&[10, 20, 30], 99), None);

    let mut map = [-1i32; 4];
    assert!(reuse_fixed_stream_check(ReuseFixedStreamCheckArgs {
        nfixed: 1,
        own_fn: ELEM_FN_RECORDSET,
        fn_kind: ELEM_FN_RECORDSET,
        same_array: true,
        own_names: &[b"id", b"label", b"raw"],
        own_types: &[INT4OID, TEXTOID, JSONBOID],
        one_names: &[b"id"],
        one_types: &[INT4OID],
        map_out: &mut map
    }));
    assert_eq!(map[0], 0);
    // Missing non-text/non-jsonb column in `own` must fail
    assert!(!reuse_fixed_stream_check(ReuseFixedStreamCheckArgs {
        nfixed: 1,
        own_fn: ELEM_FN_RECORDSET,
        fn_kind: ELEM_FN_RECORDSET,
        same_array: true,
        own_names: &[b"id", b"score"],
        own_types: &[INT4OID, INT8OID],
        one_names: &[b"id"],
        one_types: &[INT4OID],
        map_out: &mut map
    }));

    assert_eq!(normalize_exists_fn(ELEM_FN_MEMBERS), ELEM_FN_MEMBERS);
    assert_eq!(normalize_exists_fn(0), ELEM_FN_RECORDSET);
    assert_eq!(test_need_code(false, false), 0);
    assert_eq!(test_need_code(true, false), 1);
    assert_eq!(test_need_code(true, true), 2);
    assert_eq!(find_test_info_idx(&[-1, 2], &[0, 3], 4, true), Some(1));
    assert_eq!(find_test_info_idx(&[-1, 2], &[0, 3], 5, true), None);

    let cost = unnest_exists_cost(0.5, 1000.0, 0.0025, 1.5, &[8.0, 50.0], &[2, 1]);
    // 0.5 * 1000 * 0.0025 * (50 + (3 - 1)) + 1.5 = 1.25 * 52 + 1.5 = 66.5
    assert!((cost - 66.5).abs() < 1e-9);

    assert_eq!(
        select_elems_leaf_type(ELEM_FN_ELEMS_TEXT, true, false, false, false),
        TEXTOID
    );
    assert_eq!(select_elems_leaf_type(5, false, false, true, true), INT4OID);
    assert_eq!(
        resolve_array_length_leaf(ResolveArrayLengthLeafArgs {
            is_table: false,
            varattno: 3,
            elem_attno: 2,
            elem_group_leaf: 7,
            lane: 2,
            index_keys: &[1, 3],
            first_leaves: &[10, 20],
            is_arrlen_head: &[false, true]
        }),
        22
    );
    assert!(members_cast_type_ok(FLOAT8OID));
    assert!(!members_cast_type_ok(BOOLOID));
    assert!(elem_null_cast_raises(true, ELEM_FN_EACH, 1, VREAD_CAST));
}

#[test]
fn unnest_dead_recordset_and_test_dim() {
    assert_eq!(find_dead_left_dim(3, 0b110, &[0b010, 0, 0]), 2);
    assert_eq!(find_unused_left_dim(true, 3, &[0, 0, 0], 0b111), -1);

    let dims = [
        TwoFilterDimMeta {
            mode: SAGG_J_INNER_EQUI,
            nkeys: 1,
            npay: 1,
            ftype0_cls: SAGG_C_I32,
            fact_probe_repeated: true,
            ..Default::default()
        },
        TwoFilterDimMeta {
            mode: SAGG_J_LEFT_EQUI,
            nkeys: 1,
            is_dead_candidate: true,
            ..Default::default()
        },
        TwoFilterDimMeta {
            mode: SAGG_J_RANGE_SMALL,
            nkeys: 1,
            fatt0: 2,
            fact_probe_normal: true,
            ..Default::default()
        },
    ];
    let res = classify_two_filter_dims(&dims, -1);
    assert!(res.ok);
    assert_eq!(res.dead_left, 1);
    assert_eq!(res.lookup_dims, 0b001);

    // Non-int lookup dim with payload fails
    let bad = [TwoFilterDimMeta {
        mode: SAGG_J_INNER_EQUI,
        nkeys: 1,
        npay: 1,
        ftype0_cls: SAGG_C_TEXT,
        fact_probe_repeated: true,
        ..Default::default()
    }];
    assert!(!classify_two_filter_dims(&bad, -1).ok);

    assert!(jexpr_injective_col_ok(0, 1, 2, 0, TEXTOID, 0b100, 16));
    assert!(!jexpr_injective_col_ok(0, 1, 2, 0, FLOAT8OID, 0b100, 16));

    let mut bk = [0i16; 2];
    let mut bp = [0i16; 2];
    assert!(bind_dead_lookup_attnums(BindDeadLookupAttnumsArgs {
        key_mask: 0b11,
        nkeys: 2,
        npay: 1,
        dim_probed: false,
        scan_parameterized: false,
        scan_has_limit_one: false,
        dim_kcol: &[1, 2],
        dim_pcol: &[3],
        scan_key_slot: &[],
        scan_key_attnum: &[],
        scan_out_slot: &[1, 2, 3],
        scan_out_attnum: &[10, 20, 30],
        unique_keys: &[10, 20],
        bound_key_attnum: &mut bk,
        bound_out_attnum: &mut bp
    }));
    assert_eq!(bk, [10, 20]);
    assert_eq!(bp[0], 30);

    let lay = compute_recfn_layout(
        ELEM_FN_MEMBERS,
        3,
        0,
        &[INT8OID, TEXTOID, INT4OID],
        &[false, false, false],
    );
    assert_eq!(
        lay,
        RecFnLayout {
            kind_slot: -1,
            desc_natts: 1,
            has_late: true
        }
    );
    let lay_each = compute_recfn_layout(
        ELEM_FN_EACH,
        3,
        -1,
        &[TEXTOID, JSONBOID, INT8OID],
        &[false, false, true],
    );
    assert_eq!(
        lay_each,
        RecFnLayout {
            kind_slot: 2,
            desc_natts: 2,
            has_late: false
        }
    );

    assert!(numeric_f8_needs_tiebreak(42.0));
    assert!(!numeric_f8_needs_tiebreak(42.5));
    assert!(numeric_f8_tiebreak(42.0, 1) > 42.0);
    assert!(numeric_f8_tiebreak(42.0, -1) < 42.0);

    assert!(test_dim_outer_header_ok(TestDimOuterHeaderOkArgs {
        md: 0,
        nmain: 2,
        dim_rels_len: 2,
        mode: SAGG_J_INNER_EQUI,
        first_row: false,
        probed: false,
        has_on: false,
        nkeys: 1
    }));
    assert!(test_dim_outer_key_ok(TestDimOuterKeyOkArgs {
        kx: 0,
        kres: 0,
        fsrc: 0,
        fatt: 1,
        fatt_is_json: false,
        ftype: INT4OID,
        has_relid: true,
        kvarno: 0,
        kvarno_in_drel: false
    }));
    assert_eq!(test_dim_direct_key_status(2, 0, false, 0, 0, 1, 2), 1);
    assert_eq!(test_dim_direct_key_status(1, 0, false, 0, 1, 1, 2), 1);
    assert_eq!(test_dim_direct_key_status(1, 0, false, 0, 0, 1, 2), 2);
}
