//! Behavior and unit tests for `sift_planner::plan_rewrites` covering
//! `union_partial`, `lateral_union`, `left_partials`, `pk_strip`, `rewrite`,
//! `rewrite_derive`, `part`, `cols`, and `qual`.

use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, VARCHAROID};
use std::collections::HashMap;

use sift_plan_ir::query::{
    reader::ExprReader,
    records::{ConstHead, FuncHead, NodeInfo, OpHead},
};
use sift_planner::plan_rewrites::{
    DATEOID, FN_AVG_FLOAT4, FN_AVG_FLOAT8, FN_COUNT_ANY, FN_COUNT_STAR, FN_FLOAT8_FLOAT4, FN_INT2_NUMERIC,
    FN_INT4_INT2, FN_INT4_NUMERIC, FN_INT8_INT2, FN_INT8_INT4, FN_INT8_NUMERIC, NT_CONST, NT_OP, NT_VAR, TleHead,
    VarHead,
    cols::{
        SAGG_J_LEFT_EQUI, SAGG_J_RANGE_LEFT, SIFT_COLS_F4, SIFT_COLS_F8, piped_dims_keep_fact, unnest_member_allowed,
        unnest_member_type_ok,
    },
    left_partials::{LeftAggMeta, LeftPartKind, classify_left_agg},
    part::{PartSigCache, leaf_visit_index},
    qual::SAGG_C_TEXT,
    rewrite::{
        ExprHost, FuncName, SIFT_AGG_ELSE_BYTES, SVD_CASE_STR, SVD_URL_HOST, affine_of, affine_range, is_widen_cast,
        offset_sum_delta_valid,
    },
    rewrite_derive::{
        CaseHead, Derivation, DeriveCol, DeriveEntry, DeriveEnv, DeriveHost, DerivePackSpec, SortItemSpec,
        decode_derive_spec, derive_of, encode_derive_spec,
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
    assert_eq!(classify_partial_agg(false, false, AggMeta { name: "min", ..base }), PartialKind::Same);
    assert_eq!(classify_partial_agg(false, false, AggMeta { name: "max", ..base }), PartialKind::Same);
    assert_eq!(
        classify_partial_agg(false, false, AggMeta { name: "sum", arg_type: NUMERICOID, ..base }),
        PartialKind::Sum
    );
    assert_eq!(
        classify_partial_agg(false, false, AggMeta { name: "sum", arg_type: FLOAT8OID, ..base }),
        PartialKind::None
    );
    assert_eq!(
        classify_partial_agg(true, false, AggMeta { name: "sum", arg_type: FLOAT8OID, ..base }),
        PartialKind::Sum
    );
    assert_eq!(
        classify_partial_agg(false, false, AggMeta { name: "avg", arg_type: INT8OID, ..base }),
        PartialKind::Avg
    );
    assert_eq!(
        classify_partial_agg(true, false, AggMeta { name: "avg", arg_type: FLOAT8OID, ..base }),
        PartialKind::Same
    );
    assert_eq!(
        classify_partial_agg(true, true, AggMeta { name: "avg", arg_type: FLOAT8OID, ..base }),
        PartialKind::None
    );
    assert_eq!(classify_partial_agg(false, false, AggMeta { n_distinct: 1, ..base }), PartialKind::Distinct);
    assert_eq!(
        classify_partial_agg(false, false, AggMeta { n_distinct: 1, has_filter: true, ..base }),
        PartialKind::None
    );
    assert_eq!(
        classify_partial_agg(true, false, AggMeta { n_distinct: 1, has_filter: true, ..base }),
        PartialKind::Sum
    );
    assert_eq!(classify_partial_agg(true, false, AggMeta { normal_catalog_ok: false, ..base }), PartialKind::None);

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
fn left_partials_agg_classifier() {
    let base = LeftAggMeta {
        fnoid: FN_COUNT_STAR,
        name: "count",
        arg_type: 0,
        has_filter: false,
        has_distinct: false,
        normal_catalog_ok: true,
    };
    assert_eq!(classify_left_agg(base), Some((LeftPartKind::Rows, false, false)));
    assert_eq!(classify_left_agg(LeftAggMeta { has_filter: true, ..base }), Some((LeftPartKind::Add, false, false)));
    assert_eq!(
        classify_left_agg(LeftAggMeta { fnoid: FN_COUNT_ANY, has_distinct: true, ..base }),
        Some((LeftPartKind::Distinct, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta { fnoid: 99, name: "min", arg_type: TEXTOID, ..base }),
        Some((LeftPartKind::One, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta { fnoid: 99, name: "sum", arg_type: INT4OID, ..base }),
        Some((LeftPartKind::Add, false, false))
    );
    assert_eq!(classify_left_agg(LeftAggMeta { fnoid: 99, name: "sum", arg_type: FLOAT8OID, ..base }), None);
    assert_eq!(
        classify_left_agg(LeftAggMeta { fnoid: 99, name: "avg", arg_type: NUMERICOID, ..base }),
        Some((LeftPartKind::Avg, false, false))
    );
    assert_eq!(
        classify_left_agg(LeftAggMeta { fnoid: FN_AVG_FLOAT8, name: "avg", arg_type: FLOAT8OID, ..base }),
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
    assert_eq!(classify_left_agg(LeftAggMeta { normal_catalog_ok: false, ..base }), None);
}

#[test]
fn rewrite_affine_widen_and_pack_roundtrip() {
    assert_eq!(affine_range(INT4OID, 10, -100, i64::from(i32::MAX)), (-100, i64::from(i32::MAX) - 10));
    assert_eq!(affine_range(INT4OID, -25, i64::from(i32::MIN), 50), (i64::from(i32::MIN) + 25, 50));
    assert_eq!(affine_range(INT8OID, 100, -5, i64::MAX), (-5, i64::MAX - 100));
    assert_eq!(affine_range(INT8OID, 0, -5, 5), (-5, 5));

    assert!(offset_sum_delta_valid(0));
    assert!(offset_sum_delta_valid(i64::from(i32::MAX) - i64::from(i16::MAX)));
    assert!(!offset_sum_delta_valid(i64::from(i32::MAX)));
    assert!(offset_sum_delta_valid(i64::from(i32::MIN) - i64::from(i16::MIN)));
    assert!(!offset_sum_delta_valid(i64::from(i32::MIN)));

    for f in
        [FN_INT4_INT2, FN_INT8_INT2, FN_INT8_INT4, FN_INT2_NUMERIC, FN_INT4_NUMERIC, FN_INT8_NUMERIC, FN_FLOAT8_FLOAT4]
    {
        assert!(is_widen_cast(f));
    }
    assert!(!is_widen_cast(FN_COUNT_STAR));

    let spec = DerivePackSpec {
        derives: vec![
            DeriveEntry {
                kind: SVD_URL_HOST,
                src: DeriveCol { attno: 3, typid: TEXTOID, src: 0, slot: 1, scale: 0, jleaf: 5, jflags: 0b1011 },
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
                src: DeriveCol { attno: 4, typid: TEXTOID, src: 1, slot: 2, scale: 0, jleaf: 0, jflags: 0 },
                ncond: 2,
                else_len: 5,
                utf8: 0,
                aux: 12345,
                cond: vec![
                    DeriveCol { attno: 1, typid: INT4OID, src: 0, slot: 0, scale: 0, jleaf: 0, jflags: 1 },
                    DeriveCol { attno: 2, typid: INT2OID, src: 0, slot: 1, scale: 0, jleaf: 3, jflags: 4 },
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
        topk_items: vec![SortItemSpec { pos: 2, sortop: 97, collid: 100, nulls_first: 1 }],
        outs: vec![(1, 0), (2, 3)],
        lock_k: 64,
        having: 1,
        ord_items: vec![SortItemSpec { pos: 1, sortop: 664, collid: 950, nulls_first: 0 }],
    };
    let encoded = encode_derive_spec(&spec);
    let decoded =
        decode_derive_spec(&encoded, 0, spec.key_derives.len(), spec.agg_derives.len(), spec.fcol_derives.len());
    assert_eq!(decoded, spec);
}

#[test]
fn part_sig_cache_and_miss_first_order() {
    let mut cache = PartSigCache::default();
    let same = |a: u64, b: u64| Ok::<_, ()>(a == b);
    assert_eq!(cache.lookup(b"sigA", 20, same), Ok(None));
    cache.insert(b"sigA".to_vec(), 20, true);
    cache.insert(b"sigA".to_vec(), 99, false);
    cache.insert(Vec::new(), 20, true);
    assert_eq!(cache.lookup(b"sigA", 20, same), Ok(Some(true)));
    assert_eq!(cache.lookup(b"sigA", 99, same), Ok(Some(false)));
    assert_eq!(cache.lookup(b"", 20, same), Ok(None));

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
    assert!(unnest_member_allowed(false, false, false, false, false, TEXTOID, 0, 99));
    // Unnest map leaf with non-float store rejected.
    assert!(!unnest_member_allowed(true, true, false, false, false, FLOAT8OID, 0, 1));
    // Unnest map leaf with F8 store and INT4 allowed when unnest_keys enabled.
    assert!(unnest_member_allowed(true, true, false, false, false, INT4OID, 0, u64::from(SIFT_COLS_F8)));
    // Unnest map leaf with F4 store and INT4 rejected (requires F8 for non-f8).
    assert!(!unnest_member_allowed(true, true, false, false, false, INT4OID, 0, u64::from(SIFT_COLS_F4)));
    // Unnest without unnest_keys rejects plain int/bool scalar reads.
    assert!(!unnest_member_allowed(true, false, false, false, false, INT8OID, -1, 0));

    assert!(piped_dims_keep_fact([]));
    assert!(piped_dims_keep_fact([(SAGG_J_LEFT_EQUI, false, false, false), (SAGG_J_RANGE_LEFT, false, false, false),]));
    assert!(!piped_dims_keep_fact([(SAGG_J_LEFT_EQUI, true, false, false)]));
    assert!(!piped_dims_keep_fact([(SAGG_J_LEFT_EQUI, false, true, false)]));
    assert!(!piped_dims_keep_fact([(SAGG_J_LEFT_EQUI, false, false, true)]));
    assert!(!piped_dims_keep_fact([(1, false, false, false)]));
}

/// An in-memory expression tree: node and list handles are small integers.
#[derive(Default)]
struct MockExprs {
    tags: HashMap<u64, u64>,
    lists: HashMap<u64, Vec<u64>>,
    ops: HashMap<u64, (u64, u32)>,
    fn_names: HashMap<u32, &'static str>,
    types: HashMap<u64, u32>,
    consts: HashMap<u64, (u32, u64)>,
    case: Option<CaseHead<u64>>,
}

impl ExprReader for MockExprs {
    type Error = ();
    type Node = u64;

    fn node_info(&self, node: u64, _strip: bool) -> Result<NodeInfo<u64>, ()> {
        Ok(NodeInfo { tag: self.tags.get(&node).copied().unwrap_or_default(), node })
    }
    fn len(&self, list: u64) -> Result<i32, ()> {
        Ok(self.lists.get(&list).map_or(0, Vec::len) as i32)
    }
    fn nth(&self, list: u64, index: i32) -> Result<u64, ()> {
        Ok(self.lists[&list][index as usize])
    }
    fn target_fields(&self, _target: u64) -> Result<TleHead, ()> {
        unreachable!()
    }
    fn var_fields(&self, _var: u64) -> Result<VarHead, ()> {
        Ok(VarHead { varno: 1, attno: 2, ..Default::default() })
    }
    fn const_fields(&self, node: u64) -> Result<ConstHead, ()> {
        let &(typid, datum) = self.consts.get(&node).ok_or(())?;
        Ok(ConstHead { is_null: false, typid, datum, is_true: false })
    }
    fn operator_fields(&self, node: u64) -> Result<OpHead<u64>, ()> {
        let &(args, opno) = self.ops.get(&node).ok_or(())?;
        Ok(OpHead { args, opno, ..Default::default() })
    }
    fn function_fields(&self, _node: u64) -> Result<FuncHead<u64>, ()> {
        unreachable!()
    }
}

impl ExprHost for MockExprs {
    fn expr_type(&self, node: u64) -> Result<(u32, u32), ()> {
        Ok((self.types.get(&node).copied().unwrap_or_default(), 0))
    }
    fn func_name(&self, funcid: u32) -> Result<Option<FuncName>, ()> {
        Ok(self.fn_names.get(&funcid).map(|&name| FuncName { name: name.to_owned(), builtin: true }))
    }
    fn operator_func(&self, opno: u32) -> Result<u32, ()> {
        Ok(opno)
    }
    fn deterministic(&self, _collation: u32) -> Result<bool, ()> {
        unreachable!()
    }
    fn relabel_arg(&self, _node: u64) -> Result<u64, ()> {
        unreachable!()
    }
    fn io_coercion(&self, _node: u64) -> Result<Option<(u64, u32, u32)>, ()> {
        unreachable!()
    }
}

impl DeriveHost<()> for MockExprs {
    type Column = DeriveCol;

    fn environment(&self, (): ()) -> Result<DeriveEnv, ()> {
        Ok(DeriveEnv {
            arithmetic: false,
            utf8: true,
            countable_characters: true,
            max_case: 4,
            max_tokens: 8,
            max_stack: 4,
        })
    }
    fn column(&self, (): (), _e: u64) -> Result<Option<DeriveCol>, ()> {
        Ok(None)
    }
    fn describe(&self, column: &DeriveCol) -> DeriveCol {
        *column
    }
    fn text_bytes(&self, _node: u64) -> Result<Vec<u8>, ()> {
        panic!("read a non-text constant as text")
    }
    fn type_class(&self, typid: u32) -> Result<u32, ()> {
        Ok(if typid == TEXTOID { SAGG_C_TEXT as u32 } else { 0 })
    }
    fn type_base(&self, typid: u32) -> Result<u32, ()> {
        Ok(typid)
    }
    fn case_fields(&self, _node: u64) -> Result<Option<CaseHead<u64>>, ()> {
        Ok(self.case)
    }
    fn when_fields(&self, _node: u64) -> Result<(u64, u64), ()> {
        Ok((0, 0))
    }
    fn and_args(&self, _node: u64) -> Result<Option<u64>, ()> {
        unreachable!()
    }
    fn date_trunc_unit(&self, _unit: u64) -> Result<Option<i64>, ()> {
        unreachable!()
    }
    fn date_trunc_source(&self, _e: u64) -> Result<Option<(u64, i64)>, ()> {
        unreachable!()
    }
}

#[test]
fn mock_host_affine_of_int4_sub_and_overflow_guard() {
    let h = MockExprs {
        tags: HashMap::from([(10, NT_OP), (11, NT_VAR), (12, NT_CONST), (13, NT_CONST), (14, NT_OP)]),
        lists: HashMap::from([(20, vec![11, 12]), (21, vec![11, 13])]),
        ops: HashMap::from([(10, (20, 514)), (14, (21, 514))]),
        fn_names: HashMap::from([(514, "int4mi")]),
        types: HashMap::from([(11, INT4OID)]),
        consts: HashMap::from([(12, (INT4OID, 7)), (13, (INT4OID, i32::MIN as u32 as u64))]),
        ..MockExprs::default()
    };
    assert_eq!(affine_of(&h, 10), Ok(Some((11, -7, INT4OID))));
    // Negating INT32_MIN must be rejected.
    assert_eq!(affine_of(&h, 14), Ok(None));
}

#[test]
fn case_with_integer_else_is_not_read_as_text() {
    let h = MockExprs {
        tags: HashMap::from([(31, NT_CONST)]),
        lists: HashMap::from([(30, vec![32])]),
        consts: HashMap::from([(31, (INT4OID, 0))]),
        case: Some(CaseHead { has_arg: false, whens: 30, fallback: 31 }),
        ..MockExprs::default()
    };
    assert_eq!(derive_of(&h, (), 33, true), Ok(Derivation::None));
}
