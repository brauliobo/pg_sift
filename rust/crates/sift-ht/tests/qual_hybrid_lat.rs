//! Unit tests for the safe Rust modules in `sift-ht`:
//! `jsonb_qual`, `jsonb_rules`, `hybrid_plan`, and `lateral_plan`.

use std::collections::BTreeMap;

use sift_host::SiftError;
use sift_ht::hybrid_plan::{
    HYB_DIR_ADAPTIVE, HYB_DIR_BM25_TO_COL, HYB_DIR_NONE, HYB_DIR_OR, HYB_FMT_2_1, HYB_OID_INT4,
    HYB_OID_NUMERIC, HYB_OID_TEXT, HYB_OID_TEXTARRAY, HYB_SELF_CTID_ATTNO, HybAggChoiceIn,
    HybEstInput, HybIndexCand, HybScanChoiceIn, hyb_build_est, hyb_col_holds, hyb_decide_agg_path,
    hyb_decide_scan_path, hyb_key_set_cap, hyb_or_cols_readable, hyb_pick_best_col_index,
    hyb_wide_scan_ok,
};
use sift_ht::jsonb_qual::{
    JQ_MODE_CHAIN, JQ_MODE_MEMBER_TEXT, JQ_MODE_QUAL, JQ_MODE_READ, JQ_RES_EXISTS, JQ_RES_MEMBER,
    JQ_RES_TYPE, JQF_EXISTS, JQF_OBJ_FIELD, JQF_OBJ_FIELD_TEXT, JQF_TEXTEQ, JQF_TYPEOF, JQN_CONST,
    JQN_OP, JQN_VAR, JQNF_COLL_DET, JqHost, JqNodeId, JqNodeView, jq_eval,
};
use sift_ht::jsonb_rules::{
    JQ_ALL_TYPE_MASK, JQ_BT_IS_FALSE, JQ_BT_IS_NOT_FALSE, JQ_BT_IS_UNKNOWN, JQ_COLK_SCALAR,
    JQ_COLS_F8, JQ_COLS_INT, JQ_COLS_STR, JQ_COLT_INT4, JQ_IXPR_VATT, JQ_JF8_VATT, JQ_JMEMBER_VATT,
    JQ_JPRES_VATT, JQ_JTYPE_VATT, JQ_OID_BOOL, JQ_OID_FLOAT8, JQ_OID_INT4, JQ_OID_INT8,
    JQ_OID_JSONB, JQ_OID_TEXT, JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL, JQ_PRES_ACT_CONST_FALSE,
    JQ_PRES_ACT_DOC_IS_NULL, JQ_PRES_ACT_NONE, JQ_PRES_ACT_OR_DOC_IS_NULL, JQ_PRES_ACT_RETURN_PRES,
    JqLeafMeta, JsonbColIr, JsonbMemberLeafCheckArgs, jsonb_doc_att, jsonb_group_ok,
    jsonb_leaf_reads, jsonb_member_leaf_check, jsonb_object_key, jsonb_presence_action,
    jsonb_text_unambiguous, jsonb_type_bit, jsonb_type_clash, jsonb_vars_vatt_ok,
};
use sift_ht::lateral_plan::{
    LAT_J_LEFT_EQUI, LAT_ORD_HEAP, LAT_ORD_INDEX, LAT_ORD_REJECT, LAT_PICK_PROBED, LAT_PICK_REJECT,
    LAT_PICK_UNKEYED, LAT_Q_GATE, LAT_Q_REJECT, LAT_Q_REST, LAT_Q_TIE_0, LAT_Q_TIE_1,
    LAT_ROLE_ELEM, LAT_ROLE_FACT, LAT_ROLE_NONE, LAT_SCAN_BITMAP_IDX, LAT_SCAN_INDEX, LAT_SCAN_SEQ,
    LAT_SF_BASIC_OK, LAT_SF_HAS_OFFSET, LAT_SF_HAS_SORT, LAT_SF_RTE_OK, LAT_STRAT_DISTINCT_HEAP,
    LAT_STRAT_DISTINCT_IDX, LAT_STRAT_RANKED, LAT_STRAT_REJECT, LAT_STRAT_UNIQUE, LatChooseDimArgs,
    LatNativeOrderArgs, LatQualIr, LatShapeIn, LatSideIr, LatUnreadLeftArgs, lat_check_shape,
    lat_choose_dim, lat_classify_qual, lat_dim_load, lat_dim_strategy, lat_keyed_path_cost,
    lat_native_order, lat_pick_gate_key, lat_skip_keyed, lat_ties_finalize, lat_unread_left,
    lat_validate_dim_keys,
};

#[derive(Default)]
struct MockJqHost {
    nodes: BTreeMap<u64, JqNodeView>,
    meta: JqLeafMeta,
}

impl JqHost for MockJqHost {
    fn inspect(&mut self, id: JqNodeId) -> Result<JqNodeView, SiftError> {
        Ok(self.nodes.get(&id.0).cloned().unwrap_or_default())
    }
    fn list_node(&mut self, _list: JqNodeId, _idx: usize) -> Result<JqNodeId, SiftError> {
        Ok(JqNodeId(0))
    }
    fn array_text(&mut self, _arr: JqNodeId, _idx: usize) -> Result<Option<Vec<u8>>, SiftError> {
        Ok(None)
    }
    fn leaf_meta(
        &mut self,
        _doc: JqNodeId,
        _keys: &[Vec<u8>],
        _member: bool,
    ) -> Result<JqLeafMeta, SiftError> {
        Ok(self.meta)
    }
}

#[test]
fn test_jsonb_rules_and_ast_eval() {
    assert!(!jsonb_object_key(b""));
    assert!(!jsonb_object_key(b"   "));
    assert!(!jsonb_object_key(b" 123"));
    assert!(!jsonb_object_key(b"-1"));
    assert!(jsonb_object_key(b"city"));
    assert!(jsonb_object_key(b"  _key"));

    assert_eq!(jsonb_type_bit(b"string"), 1 << 1);
    assert_eq!(jsonb_type_bit(b"null"), 1 << 7);
    assert_eq!(jsonb_type_bit(b"bogus"), 0);
    assert_ne!(JQ_ALL_TYPE_MASK & jsonb_type_bit(b"number"), 0);

    assert!(jsonb_text_unambiguous(b"paris"));
    assert!(!jsonb_text_unambiguous(b""));
    assert!(!jsonb_text_unambiguous(b"42"));
    assert!(!jsonb_text_unambiguous(b"true"));
    assert!(!jsonb_text_unambiguous(b"NaN"));
    assert!(!jsonb_text_unambiguous(b"INFINITY"));

    assert_eq!(jsonb_doc_att(true, 2, &[0, 1, 3], &[], &[]), 2);
    assert_eq!(jsonb_doc_att(true, 1, &[0, 1, 3], &[], &[]), 0);
    assert_eq!(
        jsonb_doc_att(false, 5, &[], &[3, 5], &[false, false, true]),
        2
    );
    assert_eq!(
        jsonb_doc_att(false, JQ_IXPR_VATT + 1, &[], &[0], &[false, true]),
        1
    );

    assert!(jsonb_leaf_reads(
        JQ_COLS_INT,
        JQ_COLT_INT4,
        true,
        true,
        true,
        JQ_OID_INT8
    ));
    assert!(!jsonb_leaf_reads(
        JQ_COLS_INT,
        JQ_COLT_INT4,
        true,
        true,
        true,
        JQ_OID_INT4 - 2
    ));
    assert!(jsonb_group_ok(JQ_COLK_SCALAR, JQ_COLS_STR, 0, true, true));
    assert!(!jsonb_group_ok(
        JQ_COLK_SCALAR,
        JQ_COLS_STR,
        0x0002,
        true,
        true
    ));

    let mchk = jsonb_member_leaf_check(JsonbMemberLeafCheckArgs {
        is_table: false,
        exact_values: true,
        path_casts: false,
        numeric_paths: true,
        int_casts: true,
        parent: -1,
        store: JQ_COLS_F8,
        col_type: 0,
        typid: JQ_OID_FLOAT8,
        jsonb_cast: false,
        varattno: 1,
    });
    assert!(mchk.ok && mchk.clear_path && !mchk.jint);

    assert_eq!(
        jsonb_presence_action(false, 0, false, false, false, false, false),
        JQ_PRES_ACT_RETURN_PRES
    );
    assert_eq!(
        jsonb_presence_action(true, JQ_BT_IS_UNKNOWN, false, true, true, true, true),
        JQ_PRES_ACT_NONE
    );
    assert_eq!(
        jsonb_presence_action(true, JQ_BT_IS_NOT_FALSE, false, true, false, true, true),
        JQ_PRES_ACT_DOC_IS_NULL
    );
    assert_eq!(
        jsonb_presence_action(false, 0, true, true, true, false, true),
        JQ_PRES_ACT_CONST_FALSE
    );
    assert_eq!(
        jsonb_presence_action(true, JQ_BT_IS_NOT_FALSE, false, false, false, true, true),
        JQ_PRES_ACT_OR_DOC_IS_NULL
    );
    assert_eq!(
        jsonb_presence_action(true, JQ_BT_IS_FALSE, false, false, false, true, true),
        JQ_PRES_ACT_AND_NOT_DOC_IS_NOT_NULL
    );

    assert!(!jsonb_vars_vatt_ok(
        false,
        true,
        JQ_JF8_VATT + 1,
        JQ_OID_BOOL,
        false
    ));
    assert!(jsonb_vars_vatt_ok(
        true,
        true,
        JQ_JMEMBER_VATT + 2,
        JQ_OID_FLOAT8,
        true
    ));

    let cols = [
        JsonbColIr {
            jleaf: 3,
            jmember: 0,
            typid: JQ_OID_FLOAT8,
            jtype: false,
            jint: false,
        },
        JsonbColIr {
            jleaf: 3,
            jmember: 0,
            typid: JQ_OID_TEXT,
            jtype: true,
            jint: false,
        },
    ];
    assert!(jsonb_type_clash(&cols, &[]));
    assert!(jsonb_type_clash(&cols[..1], &[JQ_JTYPE_VATT + 2]));
    assert!(!jsonb_type_clash(&cols[..1], &[JQ_JPRES_VATT + 2]));

    let mut host = MockJqHost {
        meta: JqLeafMeta {
            att: 1,
            leaf: 4,
            kind: JQ_COLK_SCALAR,
            store: JQ_COLS_STR,
            has_jsonb: true,
            exact_values: true,
            key_exists: true,
            key_presence: true,
            ..JqLeafMeta::default()
        },
        ..MockJqHost::default()
    };
    host.nodes.insert(
        1,
        JqNodeView {
            raw: JqNodeId(1),
            kind: JQN_VAR,
            typid: JQ_OID_JSONB,
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        2,
        JqNodeView {
            raw: JqNodeId(2),
            kind: JQN_CONST,
            typid: JQ_OID_TEXT,
            text: Some(b"city".to_vec()),
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        3,
        JqNodeView {
            raw: JqNodeId(3),
            kind: JQN_OP,
            fn_kind: JQF_OBJ_FIELD_TEXT,
            typid: JQ_OID_TEXT,
            arg0: JqNodeId(1),
            arg1: JqNodeId(2),
            list_len: 2,
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        4,
        JqNodeView {
            raw: JqNodeId(4),
            kind: JQN_OP,
            fn_kind: JQF_EXISTS,
            typid: JQ_OID_BOOL,
            arg0: JqNodeId(1),
            arg1: JqNodeId(2),
            list_len: 2,
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        5,
        JqNodeView {
            raw: JqNodeId(5),
            kind: JQN_OP,
            fn_kind: JQF_OBJ_FIELD,
            typid: JQ_OID_JSONB,
            arg0: JqNodeId(1),
            arg1: JqNodeId(2),
            list_len: 2,
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        6,
        JqNodeView {
            raw: JqNodeId(6),
            kind: JQN_OP,
            fn_kind: JQF_TYPEOF,
            typid: JQ_OID_TEXT,
            arg0: JqNodeId(5),
            list_len: 1,
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        7,
        JqNodeView {
            raw: JqNodeId(7),
            kind: JQN_CONST,
            typid: JQ_OID_TEXT,
            text: Some(b"string".to_vec()),
            ..JqNodeView::default()
        },
    );
    host.nodes.insert(
        8,
        JqNodeView {
            raw: JqNodeId(8),
            kind: JQN_OP,
            fn_kind: JQF_TEXTEQ,
            flags: JQNF_COLL_DET,
            typid: JQ_OID_BOOL,
            arg0: JqNodeId(6),
            arg1: JqNodeId(7),
            list_len: 2,
            ..JqNodeView::default()
        },
    );

    let r = jq_eval(&mut host, JQ_MODE_MEMBER_TEXT, 0, JqNodeId(3))
        .unwrap()
        .unwrap();
    assert_eq!(r.kind, JQ_RES_MEMBER);
    assert_eq!(r.keys, vec![b"city".to_vec()]);
    let ch = jq_eval(&mut host, JQ_MODE_CHAIN, 0, JqNodeId(3))
        .unwrap()
        .unwrap();
    assert_eq!(ch.doc, JqNodeId(1));
    let rd = jq_eval(&mut host, JQ_MODE_READ, 0, JqNodeId(3))
        .unwrap()
        .unwrap();
    assert_eq!(rd.leaf, 4);
    let ex = jq_eval(&mut host, JQ_MODE_QUAL, 0, JqNodeId(4))
        .unwrap()
        .unwrap();
    assert_eq!(ex.kind, JQ_RES_EXISTS);
    let ty = jq_eval(&mut host, JQ_MODE_QUAL, 0, JqNodeId(8))
        .unwrap()
        .unwrap();
    assert_eq!(ty.kind, JQ_RES_TYPE);
    assert_eq!(ty.mask, jsonb_type_bit(b"string"));
}

#[test]
fn test_hybrid_plan_decisions() {
    assert!(hyb_col_holds(
        false,
        HYB_SELF_CTID_ATTNO,
        0,
        false,
        false,
        false,
        false
    ));
    assert!(hyb_col_holds(
        false,
        1,
        HYB_OID_NUMERIC,
        true,
        false,
        true,
        false
    ));
    assert!(hyb_col_holds(
        false,
        1,
        HYB_OID_TEXTARRAY,
        true,
        false,
        false,
        true
    ));
    assert!(!hyb_col_holds(
        true,
        1,
        HYB_OID_INT4,
        true,
        false,
        false,
        false
    ));

    let cands = [
        HybIndexCand {
            pushed: 1,
            held: 2,
            ncols: 4,
            covers: false,
            lead: false,
        },
        HybIndexCand {
            pushed: 1,
            held: 3,
            ncols: 3,
            covers: true,
            lead: true,
        },
    ];
    assert_eq!(hyb_pick_best_col_index(false, &cands), Some(1));
    assert_eq!(hyb_pick_best_col_index(true, &cands), Some(1));
    assert!(hyb_wide_scan_ok(HYB_FMT_2_1, true, true, 1));
    assert!(!hyb_wide_scan_ok(0, true, false, 2));
    assert_eq!(hyb_key_set_cap(true, 100, 4096), 99);
    assert!(hyb_key_set_cap(false, 0, 65536) > 1000);
    assert!(hyb_or_cols_readable(
        &[HYB_SELF_CTID_ATTNO, 1, 2],
        &[0, HYB_OID_INT4, HYB_OID_TEXT]
    ));

    let calc = hyb_build_est(&HybEstInput {
        has_quals: true,
        rel_tuples: 100_000.0,
        rel_pages: 1000.0,
        granule_rows: 8192.0,
        quals_sel: 0.1,
        sel_bm25_raw: 0.05,
        store_prune: 0.25,
        blk_pages: 8,
        work_mem_kb: 4096,
        effective_cache_pages: 500,
        cpu_operator_cost: 0.0025,
        random_page_cost: 4.0,
        ..HybEstInput::default()
    });
    assert!(calc.granules >= 13.0);
    assert_eq!(calc.est_consts[0], 100_000.0);

    let sc = hyb_decide_scan_path(&HybScanChoiceIn {
        par_safe: true,
        both_apply: true,
        dir: HYB_DIR_BM25_TO_COL,
        nqueries: 1,
        text_oid: 10,
        store_oid: 20,
        rows: 100_000.0,
        sel_bm25: 0.05,
        sel_col: 0.2,
        cost_col_to_bm25: 500.0,
        cost_bm25_to_col: 120.0,
        cheapest_total: 1000.0,
        ..HybScanChoiceIn::default()
    });
    assert!(sc.emit && sc.add_partial && sc.dir == HYB_DIR_ADAPTIVE);

    let ac = hyb_decide_agg_path(&HybAggChoiceIn {
        disjunct: true,
        cost_or_agg: 88.0,
        nkeys: 1,
        nsets: 2,
        est_groups: 50.0,
        cpu_tuple_cost: 0.01,
        ..HybAggChoiceIn::default()
    });
    assert!(ac.emit_serial && ac.par_dir == HYB_DIR_OR && ac.groups == 100.0);
    let ac_ref = hyb_decide_agg_path(&HybAggChoiceIn {
        search_key_first: true,
        dir: HYB_DIR_NONE,
        ..HybAggChoiceIn::default()
    });
    assert!(ac_ref.refuse_search);
}

#[test]
fn test_lateral_plan_rules() {
    let sh = lat_check_shape(&LatShapeIn {
        flags: LAT_SF_BASIC_OK | LAT_SF_RTE_OK | LAT_SF_HAS_SORT | LAT_SF_HAS_OFFSET,
        limit_count: 3,
        offset_count: 2,
    });
    assert!(sh.ok && sh.is_ranked && !sh.limit_is_one && sh.from == 2 && sh.to == 5);

    let tie0 = lat_classify_qual(&LatQualIr {
        up1: true,
        is_op_or_ns: true,
        hashjoinable: true,
        nargs: 2,
        opno: 96,
        s0: LatSideIr {
            inner_var: true,
            outer_up1: true,
            lift_ok: true,
            types_agree: true,
            inner_varno: 1,
            inner_attno: 2,
            ..LatSideIr::default()
        },
        ..LatQualIr::default()
    });
    assert_eq!(tie0, LAT_Q_TIE_0);
    assert_eq!(
        lat_classify_qual(&LatQualIr {
            local: true,
            ..LatQualIr::default()
        }),
        LAT_Q_REST
    );
    assert_eq!(
        lat_classify_qual(&LatQualIr {
            up1: true,
            gate_lift_ok: true,
            ..LatQualIr::default()
        }),
        LAT_Q_GATE
    );
    assert_eq!(
        lat_classify_qual(&LatQualIr {
            deeper: true,
            ..LatQualIr::default()
        }),
        LAT_Q_REJECT
    );
    assert_eq!(
        lat_classify_qual(&LatQualIr {
            up2: true,
            has_map: true,
            is_op_or_ns: true,
            hashjoinable: true,
            nargs: 2,
            opno: 96,
            s1: LatSideIr {
                inner_var: true,
                outer_up2: true,
                lift_ok: true,
                types_agree: true,
                inner_varno: 1,
                inner_attno: 3,
                ..LatSideIr::default()
            },
            ..LatQualIr::default()
        }),
        LAT_Q_TIE_1
    );
    assert_eq!(lat_ties_finalize(0, 2), (true, true));
    assert_eq!(lat_ties_finalize(0, 0), (false, false));

    assert_eq!(
        lat_native_order(LatNativeOrderArgs {
            scan_kind: LAT_SCAN_INDEX,
            forward: true,
            nkeys: 1,
            idx_has_sortop: true,
            idx_nkeycols: 2,
            path_rows: 10.0,
            tbm_max_entries: 1000.0,
            idx_keys: &[1, 2],
            rev_sort: &[false, false],
            nulls_first: &[false, false],
            tie_attnos: &[1]
        }),
        LAT_ORD_INDEX
    );
    assert_eq!(
        lat_native_order(LatNativeOrderArgs {
            scan_kind: LAT_SCAN_SEQ,
            forward: false,
            nkeys: 1,
            idx_has_sortop: false,
            idx_nkeycols: 0,
            path_rows: 0.0,
            tbm_max_entries: 0.0,
            idx_keys: &[],
            rev_sort: &[],
            nulls_first: &[],
            tie_attnos: &[1]
        }),
        LAT_ORD_HEAP
    );
    assert_eq!(
        lat_native_order(LatNativeOrderArgs {
            scan_kind: LAT_SCAN_BITMAP_IDX,
            forward: true,
            nkeys: 1,
            idx_has_sortop: true,
            idx_nkeycols: 1,
            path_rows: 5000.0,
            tbm_max_entries: 1000.0,
            idx_keys: &[1],
            rev_sort: &[false],
            nulls_first: &[false],
            tie_attnos: &[1]
        }),
        LAT_ORD_REJECT
    );

    assert_eq!(
        lat_dim_strategy(false, true, true, false, false, true, LAT_ORD_HEAP),
        LAT_STRAT_REJECT
    );
    assert_eq!(
        lat_dim_strategy(true, false, false, false, false, false, LAT_ORD_HEAP),
        LAT_STRAT_UNIQUE
    );
    assert_eq!(
        lat_dim_strategy(false, false, false, false, true, true, LAT_ORD_HEAP),
        LAT_STRAT_RANKED
    );
    assert_eq!(
        lat_dim_strategy(false, false, false, false, false, true, LAT_ORD_INDEX),
        LAT_STRAT_DISTINCT_IDX
    );
    assert_eq!(
        lat_dim_strategy(false, false, false, false, false, true, LAT_ORD_HEAP),
        LAT_STRAT_DISTINCT_HEAP
    );
    assert!(lat_unread_left(LatUnreadLeftArgs {
        mode: LAT_J_LEFT_EQUI,
        is_subquery: true,
        has_offset: false,
        limit_is_one: true,
        has_baserestrict: false,
        needs_whole_row: false,
        any_visible_needed: false,
        joininfo_bad: false,
        sub_bad: false
    }));
    let dl = lat_dim_load(10.0, 4.0, 8.0, 100.0, 0.0025, false);
    assert!(lat_skip_keyed(false, true, 1.5));
    assert_eq!(
        lat_choose_dim(LatChooseDimArgs {
            has_keyed: true,
            keyed_load: 1.0,
            unkeyed_load: dl,
            unkeyed_ok: true,
            check_raise: true,
            keyed_ok: true,
            keyed_raises: true,
            unkeyed_raises: false
        }),
        LAT_PICK_UNKEYED
    );
    assert_eq!(
        lat_choose_dim(LatChooseDimArgs {
            has_keyed: true,
            keyed_load: 1.0,
            unkeyed_load: dl,
            unkeyed_ok: false,
            check_raise: true,
            keyed_ok: true,
            keyed_raises: true,
            unkeyed_raises: false
        }),
        LAT_PICK_REJECT
    );
    assert_eq!(
        lat_choose_dim(LatChooseDimArgs {
            has_keyed: true,
            keyed_load: 1.0,
            unkeyed_load: dl,
            unkeyed_ok: true,
            check_raise: false,
            keyed_ok: true,
            keyed_raises: false,
            unkeyed_raises: false
        }),
        LAT_PICK_PROBED
    );
    assert_eq!(
        lat_pick_gate_key(true, &[false, false], &[LAT_ROLE_ELEM, LAT_ROLE_FACT]),
        1
    );
    assert!(lat_validate_dim_keys(
        2,
        &[LAT_ROLE_FACT, 1],
        &[true, false],
        &[false, true]
    ));
    assert!(!lat_validate_dim_keys(
        1,
        &[LAT_ROLE_NONE],
        &[true],
        &[true]
    ));
    assert_eq!(
        lat_keyed_path_cost(50.0, 100.0, 10.0, 2.0, 0.5),
        (50.0, 135.0)
    );
}
