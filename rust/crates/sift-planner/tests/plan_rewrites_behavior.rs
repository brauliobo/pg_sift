//! Behavior and unit tests for `sift_planner::plan_rewrites` covering
//! `union_partial`, `lateral_union`, `left_partials`, `pk_strip`, `rewrite`,
//! `rewrite_derive`, `part`, `cols`, and `qual`.

use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, VARCHAROID,
};
use std::collections::HashMap;

use sift_planner::plan_rewrites::{
    BR_CATALOG, BR_NODE_META, BR_READ_NODE, ConstHead, DATEOID, FN_AVG_FLOAT4, FN_AVG_FLOAT8,
    FN_COUNT_ANY, FN_COUNT_STAR, FN_FLOAT8_FLOAT4, FN_INT2_NUMERIC, FN_INT4_INT2, FN_INT4_NUMERIC,
    FN_INT8_INT2, FN_INT8_INT4, FN_INT8_NUMERIC, JoinHead, NT_CONST, NT_OP, NT_VAR, PlanHost,
    QueryHead, QueryTail, RteHead, TIMESTAMPOID, TleHead, VarHead,
    cols::{
        SAGG_J_LEFT_EQUI, SAGG_J_RANGE_LEFT, SIFT_COLS_F4, SIFT_COLS_F8, piped_dims_keep_fact,
        unnest_member_allowed, unnest_member_type_ok,
    },
    lateral_union::{SIFT_LATERAL_UNION_MAX_DISTINCT, lateral_union_within_budget},
    left_partials::{LeftAggMeta, LeftPartKind, classify_left_agg},
    part::{PartSigCache, leaf_visit_index},
    qual::{
        BTEQUAL_STRAT, BTGREATER_STRAT, BTLESS_STRAT, COL_STRAT_LIKE, COL_STRAT_NE,
        COL_STRAT_NOT_LIKE, CompareStrategyIn, QualStageState, SAGG_C_F64, SAGG_C_TEXT,
        SIFT_BQ_HEAP, SIFT_BQ_PGX, SIFT_BQ_SCAN, SIFT_BQ_VX, decide_compare_strategy,
    },
    rewrite::{
        SAGG_C_I32, SIFT_AGG_ELSE_BYTES, SVD_CASE_STR, SVD_URL_HOST, affine_range, is_widen_cast,
        offset_sum_delta_valid, run_affine_of,
    },
    rewrite_derive::{
        DeriveCol, DeriveEntry, DerivePackSpec, SortItemSpec, decode_derive_spec,
        encode_derive_spec, run_derive_of,
    },
    union_partial::{AggMeta, PartialKind, classify_partial_agg, is_const_key_scalar},
};

#[test]
fn union_partial_classifier_matrix() {
    let base = AggMeta {
        name: "count",
        arg_type: INT4OID,
        n_arg_types: 1,
        n_args: 1,
        n_distinct: 0,
        normal_catalog_ok: true,
        has_filter: false,
    };
    assert_eq!(classify_partial_agg(false, false, base), PartialKind::Sum);
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                name: "min",
                ..base
            }
        ),
        PartialKind::Same
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                name: "max",
                ..base
            }
        ),
        PartialKind::Same
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                name: "sum",
                arg_type: NUMERICOID,
                ..base
            }
        ),
        PartialKind::Sum
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                name: "sum",
                arg_type: FLOAT8OID,
                ..base
            }
        ),
        PartialKind::None
    );
    assert_eq!(
        classify_partial_agg(
            true,
            false,
            AggMeta {
                name: "sum",
                arg_type: FLOAT8OID,
                ..base
            }
        ),
        PartialKind::Sum
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                name: "avg",
                arg_type: INT8OID,
                ..base
            }
        ),
        PartialKind::Avg
    );
    assert_eq!(
        classify_partial_agg(
            true,
            false,
            AggMeta {
                name: "avg",
                arg_type: FLOAT8OID,
                ..base
            }
        ),
        PartialKind::Same
    );
    assert_eq!(
        classify_partial_agg(
            true,
            true,
            AggMeta {
                name: "avg",
                arg_type: FLOAT8OID,
                ..base
            }
        ),
        PartialKind::None
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                n_distinct: 1,
                ..base
            }
        ),
        PartialKind::Distinct
    );
    assert_eq!(
        classify_partial_agg(
            false,
            false,
            AggMeta {
                n_distinct: 1,
                has_filter: true,
                ..base
            }
        ),
        PartialKind::None
    );
    assert_eq!(
        classify_partial_agg(
            true,
            false,
            AggMeta {
                n_distinct: 1,
                has_filter: true,
                ..base
            }
        ),
        PartialKind::Sum
    );
    assert_eq!(
        classify_partial_agg(
            true,
            false,
            AggMeta {
                normal_catalog_ok: false,
                ..base
            }
        ),
        PartialKind::None
    );

    assert!(is_const_key_scalar(INT2OID));
    assert!(is_const_key_scalar(INT4OID));
    assert!(is_const_key_scalar(INT8OID));
    assert!(is_const_key_scalar(BOOLOID));
    assert!(is_const_key_scalar(DATEOID));
    assert!(!is_const_key_scalar(TEXTOID));
    assert!(!is_const_key_scalar(VARCHAROID));
    assert!(!is_const_key_scalar(FLOAT8OID));
}

#[test]
fn lateral_union_budget_bounds() {
    assert!(lateral_union_within_budget(
        4,
        3,
        3,
        true,
        SIFT_LATERAL_UNION_MAX_DISTINCT
    ));
    assert!(lateral_union_within_budget(
        16,
        4,
        4,
        false,
        SIFT_LATERAL_UNION_MAX_DISTINCT
    ));
    // 16 * 15 / 2 * 5 = 600 > 512
    assert!(!lateral_union_within_budget(
        16,
        4,
        5,
        false,
        SIFT_LATERAL_UNION_MAX_DISTINCT
    ));
    // UNION ALL skips the quadratic pair budget.
    assert!(lateral_union_within_budget(
        16,
        4,
        5,
        true,
        SIFT_LATERAL_UNION_MAX_DISTINCT
    ));
    assert!(!lateral_union_within_budget(0, 2, 1, true, 512));
    assert!(!lateral_union_within_budget(2, 0, 1, true, 512));
    assert!(!lateral_union_within_budget(100, 10, 1, true, 512));
}

#[test]
fn left_partials_agg_classifier() {
    let base = LeftAggMeta {
        fnoid: FN_COUNT_STAR,
        name: "count",
        arg_type: 0,
        has_filter: false,
        has_distinct: false,
        normal_catalog_ok: true,
    };
    assert_eq!(
        classify_left_agg(base),
        Some((LeftPartKind::Rows, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            has_filter: true,
            ..base
        }),
        Some((LeftPartKind::Add, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: FN_COUNT_ANY,
            has_distinct: true,
            ..base
        }),
        Some((LeftPartKind::Distinct, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: 99,
            name: "min",
            arg_type: TEXTOID,
            ..base
        }),
        Some((LeftPartKind::One, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: 99,
            name: "sum",
            arg_type: INT4OID,
            ..base
        }),
        Some((LeftPartKind::Add, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: 99,
            name: "sum",
            arg_type: FLOAT8OID,
            ..base
        }),
        None
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: 99,
            name: "avg",
            arg_type: NUMERICOID,
            ..base
        }),
        Some((LeftPartKind::Avg, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: FN_AVG_FLOAT8,
            name: "avg",
            arg_type: FLOAT8OID,
            ..base
        }),
        Some((LeftPartKind::Mean, true, true))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            fnoid: FN_AVG_FLOAT4,
            name: "avg",
            arg_type: FLOAT4OID,
            has_distinct: true,
            ..base
        }),
        Some((LeftPartKind::Mean, true, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta {
            normal_catalog_ok: false,
            ..base
        }),
        None
    );
}

#[test]
fn rewrite_affine_widen_and_pack_roundtrip() {
    assert_eq!(
        affine_range(INT4OID, 10, -100, i64::from(i32::MAX)),
        (-100, i64::from(i32::MAX) - 10)
    );
    assert_eq!(
        affine_range(INT4OID, -25, i64::from(i32::MIN), 50),
        (i64::from(i32::MIN) + 25, 50)
    );
    assert_eq!(
        affine_range(INT8OID, 100, -5, i64::MAX),
        (-5, i64::MAX - 100)
    );
    assert_eq!(affine_range(INT8OID, 0, -5, 5), (-5, 5));

    assert!(offset_sum_delta_valid(0));
    assert!(offset_sum_delta_valid(
        i64::from(i32::MAX) - i64::from(i16::MAX)
    ));
    assert!(!offset_sum_delta_valid(i64::from(i32::MAX)));
    assert!(offset_sum_delta_valid(
        i64::from(i32::MIN) - i64::from(i16::MIN)
    ));
    assert!(!offset_sum_delta_valid(i64::from(i32::MIN)));

    for f in [
        FN_INT4_INT2,
        FN_INT8_INT2,
        FN_INT8_INT4,
        FN_INT2_NUMERIC,
        FN_INT4_NUMERIC,
        FN_INT8_NUMERIC,
        FN_FLOAT8_FLOAT4,
    ] {
        assert!(is_widen_cast(f));
    }
    assert!(!is_widen_cast(FN_COUNT_STAR));

    let spec = DerivePackSpec {
        derives: vec![
            DeriveEntry {
                kind: SVD_URL_HOST,
                src: DeriveCol {
                    attno: 3,
                    typid: TEXTOID,
                    src: 0,
                    slot: 1,
                    scale: 0,
                    jleaf: 5,
                    jflags: 0b1011,
                },
                ncond: 0,
                else_len: 0,
                utf8: 1,
                aux: -42_000_000_001,
                cond: vec![],
                cval: vec![],
                else_bytes: [0u8; SIFT_AGG_ELSE_BYTES],
            },
            DeriveEntry {
                kind: SVD_CASE_STR,
                src: DeriveCol {
                    attno: 4,
                    typid: TEXTOID,
                    src: 1,
                    slot: 2,
                    scale: 0,
                    jleaf: 0,
                    jflags: 0,
                },
                ncond: 2,
                else_len: 5,
                utf8: 0,
                aux: 12345,
                cond: vec![
                    DeriveCol {
                        attno: 1,
                        typid: INT4OID,
                        src: 0,
                        slot: 0,
                        scale: 0,
                        jleaf: 0,
                        jflags: 1,
                    },
                    DeriveCol {
                        attno: 2,
                        typid: INT2OID,
                        src: 0,
                        slot: 1,
                        scale: 0,
                        jleaf: 3,
                        jflags: 4,
                    },
                ],
                cval: vec![7, -9_876_543_210],
                else_bytes: *b"other\0\0\0\0\0\0\0",
            },
        ],
        key_derives: vec![1, 0, 2],
        agg_derives: vec![0, 1],
        fcol_derives: vec![2],
        affine: 1,
        aff_type: INT4OID,
        aff_lo: -500,
        aff_hi: 900,
        rows: 1,
        groups_est: 4096,
        topk: 25,
        topk_ties: 1,
        rows_unbounded: 0,
        topk_items: vec![SortItemSpec {
            pos: 2,
            sortop: 97,
            collid: 100,
            nulls_first: 1,
        }],
        outs: vec![(1, 0), (2, 3)],
        lock_k: 64,
        having: 1,
        ord_items: vec![SortItemSpec {
            pos: 1,
            sortop: 664,
            collid: 950,
            nulls_first: 0,
        }],
    };
    let encoded = encode_derive_spec(&spec);
    let decoded = decode_derive_spec(
        &encoded,
        0,
        spec.key_derives.len(),
        spec.agg_derives.len(),
        spec.fcol_derives.len(),
    );
    assert_eq!(decoded, spec);
}

#[test]
fn part_sig_cache_and_miss_first_order() {
    let mut cache = PartSigCache::new();
    assert_eq!(
        cache
            .lookup(b"sigA", 10, 20, |a, b| Ok::<_, ()>(a == b))
            .unwrap(),
        None
    );
    cache.insert(b"sigA".to_vec(), 10, 20, true);
    cache.insert(b"sigA".to_vec(), 10, 99, false);
    assert_eq!(
        cache
            .lookup(b"sigA", 10, 20, |a, b| Ok::<_, ()>(a == b))
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        cache
            .lookup(b"sigA", 10, 99, |a, b| Ok::<_, ()>(a == b))
            .unwrap(),
        Some(false)
    );
    assert_eq!(
        cache
            .lookup(b"", 10, 20, |a, b| Ok::<_, ()>(a == b))
            .unwrap(),
        None
    );

    let order: Vec<usize> = (0..5).map(|s| leaf_visit_index(3, s)).collect();
    assert_eq!(order, vec![3, 0, 1, 2, 4]);
    let order0: Vec<usize> = (0..4).map(|s| leaf_visit_index(0, s)).collect();
    assert_eq!(order0, vec![0, 1, 2, 3]);
}

#[test]
fn cols_unnest_member_and_piped_rules() {
    assert!(unnest_member_type_ok(FLOAT8OID));
    assert!(unnest_member_type_ok(INT4OID));
    assert!(!unnest_member_type_ok(TEXTOID));
    assert!(!unnest_member_type_ok(BOOLOID));

    // Non-unnest always allowed.
    assert!(unnest_member_allowed(
        false, false, false, false, false, TEXTOID, 0, 99
    ));
    // Unnest map leaf with non-float store rejected.
    assert!(!unnest_member_allowed(
        true, true, false, false, false, FLOAT8OID, 0, 1
    ));
    // Unnest map leaf with F8 store and INT4 allowed when unnest_keys enabled.
    assert!(unnest_member_allowed(
        true,
        true,
        false,
        false,
        false,
        INT4OID,
        0,
        u64::from(SIFT_COLS_F8)
    ));
    // Unnest map leaf with F4 store and INT4 rejected (requires F8 for non-f8).
    assert!(!unnest_member_allowed(
        true,
        true,
        false,
        false,
        false,
        INT4OID,
        0,
        u64::from(SIFT_COLS_F4)
    ));
    // Unnest without unnest_keys rejects plain int/bool scalar reads.
    assert!(!unnest_member_allowed(
        true, false, false, false, false, INT8OID, -1, 0
    ));

    assert!(piped_dims_keep_fact(&[
        (SAGG_J_LEFT_EQUI, false, false, false),
        (SAGG_J_RANGE_LEFT, false, false, false),
    ]));
    assert!(!piped_dims_keep_fact(&[(
        SAGG_J_LEFT_EQUI,
        true,
        false,
        false
    )]));
    assert!(!piped_dims_keep_fact(&[(
        SAGG_J_LEFT_EQUI,
        false,
        true,
        false
    )]));
    assert!(!piped_dims_keep_fact(&[(1, false, false, false)]));
}

#[test]
fn qual_compare_strategy_and_stage_ordering() {
    let base = CompareStrategyIn {
        is_table: false,
        in_filter: false,
        col_class: u64::from(SAGG_C_I32),
        col_typid: INT4OID,
        op_typid: INT4OID,
        pub_strat: BTEQUAL_STRAT,
        priv_strat: 0,
        text_bytes_eq: true,
        numeric_exact_ok: true,
        stable_op: false,
        is_const_op: true,
        like_exact: false,
        int_pair: true,
    };
    assert_eq!(decide_compare_strategy(base), BTEQUAL_STRAT);
    assert_eq!(
        decide_compare_strategy(CompareStrategyIn {
            pub_strat: BTLESS_STRAT,
            ..base
        }),
        BTLESS_STRAT
    );
    // Text range comparisons disallowed as scan keys.
    assert_eq!(
        decide_compare_strategy(CompareStrategyIn {
            col_class: u64::from(SAGG_C_TEXT),
            col_typid: TEXTOID,
            pub_strat: BTGREATER_STRAT,
            ..base
        }),
        0
    );
    // LIKE on index text column with exact pattern allowed outside FILTER.
    assert_eq!(
        decide_compare_strategy(CompareStrategyIn {
            col_class: u64::from(SAGG_C_TEXT),
            col_typid: TEXTOID,
            pub_strat: 0,
            priv_strat: COL_STRAT_LIKE,
            like_exact: true,
            ..base
        }),
        COL_STRAT_LIKE
    );
    // NOT LIKE inside FILTER rejected.
    assert_eq!(
        decide_compare_strategy(CompareStrategyIn {
            in_filter: true,
            col_class: u64::from(SAGG_C_TEXT),
            col_typid: TEXTOID,
            pub_strat: 0,
            priv_strat: COL_STRAT_NOT_LIKE,
            like_exact: true,
            ..base
        }),
        0
    );
    // NE on float64 rejected.
    assert_eq!(
        decide_compare_strategy(CompareStrategyIn {
            col_class: u64::from(SAGG_C_F64),
            col_typid: FLOAT8OID,
            op_typid: FLOAT8OID,
            pub_strat: 0,
            priv_strat: COL_STRAT_NE,
            ..base
        }),
        0
    );

    // Stage monotonicity state machine: scan -> vx -> pgx raising -> vx triggers vqual_ordered.
    let mut st = QualStageState::default();
    assert!(st.record(SIFT_BQ_SCAN, SIFT_BQ_SCAN, false, 0));
    assert!(st.record(SIFT_BQ_VX, SIFT_BQ_VX, false, 1));
    assert_eq!(st.vqual_prune_n, 1);
    assert!(st.record(SIFT_BQ_PGX, SIFT_BQ_PGX, true, 2));
    assert_eq!(st.vqual_prune_n, 1);
    assert!(!st.vqual_ordered);
    // Out-of-order VX after PGX raising promotes to ordered evaluation.
    assert!(st.record(SIFT_BQ_VX, SIFT_BQ_VX, false, 3));
    assert!(st.vqual_ordered);
    // Raising SCAN after PGX cannot be ordered in vqual -> rejected.
    assert!(!st.record(SIFT_BQ_SCAN, SIFT_BQ_SCAN, true, 3));
    // HEAP stage after raising PGX cannot be ordered -> rejected.
    let mut st2 = QualStageState::default();
    assert!(st2.record(SIFT_BQ_PGX, SIFT_BQ_PGX, true, 1));
    assert!(!st2.record(SIFT_BQ_SCAN, SIFT_BQ_HEAP, false, 1));
}

/// Minimal mock host verifying `run_affine_of` over an in-memory AST.
struct MockHost {
    tags: HashMap<u64, u64>,
    lists: HashMap<u64, Vec<u64>>,
    op_args: HashMap<u64, (u64, u32)>,
    fn_names: HashMap<u32, &'static str>,
    types: HashMap<u64, u32>,
    consts: HashMap<u64, (bool, u32, u64)>,
}

impl PlanHost for MockHost {
    type Error = ();

    fn node_tag(&self, ptr: u64) -> Result<u64, Self::Error> {
        Ok(self.tags.get(&ptr).copied().unwrap_or_default())
    }
    fn not_arg(&self, _ptr: u64) -> Result<Option<u64>, Self::Error> {
        Ok(Default::default())
    }
    fn len_of(&self, list: u64) -> Result<usize, Self::Error> {
        Ok(self.lists.get(&list).map_or(0, Vec::len))
    }
    fn nth_ptr(&self, list: u64, idx: usize) -> Result<u64, Self::Error> {
        Ok(self
            .lists
            .get(&list)
            .and_then(|l| l.get(idx))
            .copied()
            .unwrap_or_default())
    }
    fn nth_oid(&self, list: u64, idx: usize) -> Result<u32, Self::Error> {
        Ok(self.nth_ptr(list, idx)? as u32)
    }
    fn push_ptr(&self, _list: u64, _elem: u64) -> Result<u64, Self::Error> {
        Ok(Default::default())
    }
    fn drop_list(&self, _list: u64) -> Result<(), Self::Error> {
        Ok(Default::default())
    }
    fn bms_member(&self, _bms: u64, _member: i32) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn bms_count(&self, _bms: u64) -> Result<usize, Self::Error> {
        Ok(Default::default())
    }
    fn drop_bms(&self, _bms: u64) -> Result<(), Self::Error> {
        Ok(Default::default())
    }
    fn query_head(&self, _q: u64) -> Result<QueryHead, Self::Error> {
        Ok(Default::default())
    }
    fn query_tail(&self, _q: u64) -> Result<QueryTail, Self::Error> {
        Ok(Default::default())
    }
    fn rte_head(&self, _rte: u64) -> Result<RteHead, Self::Error> {
        Ok(Default::default())
    }
    fn ref_rtindex(&self, _node: u64) -> Result<u32, Self::Error> {
        Ok(Default::default())
    }
    fn jointree_from_fields(&self, _node: u64) -> Result<(u64, u64), Self::Error> {
        Ok(Default::default())
    }
    fn join_head(&self, _node: u64) -> Result<JoinHead, Self::Error> {
        Ok(Default::default())
    }
    fn tle_head(&self, _node: u64) -> Result<TleHead, Self::Error> {
        Ok(Default::default())
    }
    fn var_head(&self, _node: u64) -> Result<VarHead, Self::Error> {
        Ok(VarHead {
            varno: 1,
            attno: 2,
            ..Default::default()
        })
    }
    fn const_head(&self, node: u64) -> Result<ConstHead, Self::Error> {
        let (is_null, typid, datum) = self.consts.get(&node).copied().unwrap_or((true, 0, 0));
        Ok(ConstHead {
            is_null,
            typid,
            datum,
            is_true: false,
        })
    }
    fn op_fields(&self, node: u64) -> Result<[u64; 4], Self::Error> {
        let (args, opno) = self.op_args.get(&node).copied().unwrap_or_default();
        Ok([args, opno.into(), 1, 0])
    }
    fn nulltest_fields(&self, _node: u64) -> Result<(u64, u64), Self::Error> {
        Ok(Default::default())
    }
    fn func_fields(&self, _node: u64) -> Result<[u64; 4], Self::Error> {
        Ok(Default::default())
    }
    fn nodes_equal(&self, _a: u64, _b: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn is_volatile(&self, _node: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn may_raise(&self, _node: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn has_sublink(&self, _node: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn is_nonstrict(&self, _node: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn pull_varnos(&self, _node: u64) -> Result<u64, Self::Error> {
        Ok(Default::default())
    }
    fn ands_implicit(&self, _node: u64) -> Result<u64, Self::Error> {
        Ok(Default::default())
    }
    fn join_index(&self, _node: u64) -> Result<u32, Self::Error> {
        Ok(Default::default())
    }
    fn cte_matches(&self, _cte: u64, _rte: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn cte_query(&self, _cte: u64) -> Result<u64, Self::Error> {
        Ok(Default::default())
    }
    fn set_children(&self, _node: u64) -> Result<(u64, u64), Self::Error> {
        Ok(Default::default())
    }
    fn contains_var(&self, _node: u64) -> Result<bool, Self::Error> {
        Ok(Default::default())
    }
    fn next_member(&self, _bms: u64, _member: i32) -> Result<i32, Self::Error> {
        Ok(Default::default())
    }
    fn target_entry(&self, _list: u64, _attno: i16) -> Result<u64, Self::Error> {
        Ok(Default::default())
    }
    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        _c: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        match (op, b) {
            (BR_NODE_META, 0) => Ok([u64::from(*self.types.get(&a).unwrap_or(&0)), 0, 0, 0]),
            (BR_CATALOG, 1) => Ok([a, 1, 0, 0]),
            (BR_CATALOG, 6) => Ok([
                0,
                0,
                u64::from(a == u64::from(TEXTOID)) * u64::from(SAGG_C_TEXT),
                0,
            ]),
            (BR_READ_NODE, 1) => Ok([1, 0, 30, 31]),
            (BR_READ_NODE, 6) => panic!("read a non-text constant as text"),
            (BR_CATALOG, 0) => {
                if let Some(nm) = self.fn_names.get(&(a as u32)) {
                    io_u8[0] = nm.len() as u8;
                    io_u8[1..1 + nm.len()].copy_from_slice(nm.as_bytes());
                    Ok([1, 0, 0, 0])
                } else {
                    Ok([0; 4])
                }
            }
            _ => Ok([0; 4]),
        }
    }

    fn ext(
        &self,
        _op: u32,
        _a: u64,
        _b: u64,
        _c: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        Ok([0; 4])
    }
}

#[test]
fn mock_host_affine_of_int4_sub_and_overflow_guard() {
    let mut h = MockHost {
        tags: HashMap::from([(10, NT_OP), (11, NT_VAR), (12, NT_CONST), (13, NT_CONST)]),
        lists: HashMap::from([(20, vec![11, 12]), (21, vec![11, 13])]),
        op_args: HashMap::from([(10, (20, 514)), (14, (21, 514))]),
        fn_names: HashMap::from([(514, "int4mi")]),
        types: HashMap::from([(11, INT4OID)]),
        consts: HashMap::from([
            (12, (false, INT4OID, 7)),
            (13, (false, INT4OID, i32::MIN as u32 as u64)),
        ]),
    };
    h.tags.insert(14, NT_OP);
    assert_eq!(run_affine_of(&h, 10).unwrap(), Some((11, -7, INT4OID)));
    // Negating INT32_MIN must be rejected.
    assert_eq!(run_affine_of(&h, 14).unwrap(), None);
    let _ = TIMESTAMPOID;
}

#[test]
fn case_with_integer_else_is_not_read_as_text() {
    let h = MockHost {
        tags: HashMap::from([(31, NT_CONST)]),
        lists: HashMap::from([(30, vec![32])]),
        op_args: HashMap::new(),
        fn_names: HashMap::new(),
        types: HashMap::new(),
        consts: HashMap::from([(31, (false, INT4OID, 0))]),
    };
    assert_eq!(run_derive_of(&h, 0, 33, true).unwrap(), None);
}
