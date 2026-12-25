//! Behavioral and parity tests for `sift-scope-plan`.

use std::sync::Arc;

use sift_plan_ir::{
    BuiltinFunc, CmpOp, ConstVal, CteIr, CteMaterialize, ExprIr, ExprKind, HookStage, IndexId,
    JoinType, KnownAggKind, PgNodeId, PgRuntimeCaps, QualIr, QueryFlags, QueryIr, RefusalSlug,
    RelIdSet, RelIr, RteKind, ScopeLayout, ScopeLayoutDim, ScopeLayoutDimKind, ScopeLayoutListCube,
    ScopeLayoutMeas, ScopeLayoutRollup, ScopeReadiness, SetOpIr, SetOpKind, SiftSourceRef,
    SortGroupIr, SpecialJoinIr, StoreCaps, StoreCatalogSnapshot, StoreIndexSnapshot, StoreStats,
    TargetEntryIr, UpperKind, pg_oid,
};
use sift_scope_plan::{
    SCOPE_COL_KEY, ScopeColKind, ScopeCounts, ScopePair, ScopePlanChoice, pairs_distinct,
    parse_scope_option, plan_scope, scope_col_idx, scope_col_slot, scope_entity_price,
    scope_preagg_kept, scope_rows_price, scope_topn_price,
};

#[test]
fn scope_ddl_parser_handles_one_hop_two_hop_options_and_errors() {
    let Ok(one) = parse_scope_option(
        "tenant: entity_id -> public.memberships(entity_id, tenant_id) using idx_mem cols(amount, created_at) max_multiplicity(128)",
    ) else {
        panic!("expected 1-hop parse success");
    };
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].key_name, "tenant");
    assert_eq!(one[0].fk, "entity_id");
    assert_eq!(one[0].rel.schema.as_deref(), Some("public"));
    assert_eq!(one[0].rel.name, "memberships");
    assert_eq!(one[0].rel.index_name.as_deref(), Some("idx_mem"));
    assert_eq!(one[0].cols, vec!["amount", "created_at"]);
    assert_eq!(one[0].max_multiplicity, Some(128.0));
    assert!(!one[0].is_two_hop());
    assert_eq!(one[0].journal_count(), 1);

    let Ok(two) = parse_scope_option(
        "org: emp_id -> direct_orgs(emp_id, org_id) | team_orgs(team_id, org_id) via team_members(team_id, emp_id) cols(salary)",
    ) else {
        panic!("expected 2-hop parse success");
    };
    assert_eq!(two.len(), 1);
    assert!(two[0].is_two_hop());
    assert_eq!(two[0].journal_count(), 3);
    assert_eq!(
        two[0].via.as_ref().map(|v| v.name.as_str()),
        Some("team_members")
    );

    assert!(parse_scope_option("off").is_ok_and(|v| v.is_empty()));
    assert!(parse_scope_option("a: x -> r(m, k); a: y -> r2(m, k)").is_err());
    assert!(parse_scope_option("a: x -> r(m, k) max_multiplicity(0)").is_err());
}

#[test]
fn pairs_distinct_slot_encoding_and_instruction_cost_model() {
    let mut pairs = vec![
        ScopePair { member: 5, key: 2 },
        ScopePair { member: 1, key: 1 },
        ScopePair { member: 5, key: 2 },
        ScopePair { member: 1, key: 3 },
    ];
    assert_eq!(pairs_distinct(&mut pairs), 3);
    assert_eq!(pairs[0], ScopePair { member: 1, key: 1 });

    let slot = scope_col_slot(ScopeColKind::BinBand, 2);
    assert_eq!(scope_col_idx(slot, ScopeColKind::BinBand), Some(2));
    assert_eq!(scope_col_idx(slot, ScopeColKind::Dim), None);
    assert_eq!(SCOPE_COL_KEY, -1);

    let counts = ScopeCounts {
        nkeys: 1,
        units: 10,
        entries: 5000,
        preagg: 0.8,
        walk_units: 2,
        pairs: 1000,
        path_units: 200,
        path_rows: 1_000_000,
        ..ScopeCounts::default()
    };
    assert!(scope_rows_price(&counts) < scope_entity_price(&counts));
    assert!(scope_topn_price(&counts) > 0.0);
    assert!(scope_preagg_kept(10, 100) < 1.0);
}

fn base_scope_catalog(readiness: ScopeReadiness) -> StoreCatalogSnapshot {
    let mut cat = StoreCatalogSnapshot::default();
    cat.push(StoreIndexSnapshot {
        index_oid: 5000,
        rel_oid: 1000,
        name: "idx_facts_scope".to_owned(),
        am_name: "sift_col".to_owned(),
        is_table: false,
        is_partial: false,
        predicate_implied: true,
        caps: StoreCaps::f2_default(),
        stats: StoreStats {
            live_rows: 1_000_000.0,
            total_granules: 128,
            ..StoreStats::default()
        },
        scopes: vec![ScopeLayout {
            ord: 0,
            key_name: "tenant".to_owned(),
            summary_oid: 6000,
            summary_gen: 7,
            readiness,
            ring_cols: vec![4],
            topk: 100,
            member_col: 1,
            time_col: 4,
            has_entity_month: true,
            meas: vec![
                ScopeLayoutMeas {
                    col: 2,
                    is_bin: true,
                    bin_cut: [10.0, 50.0],
                    ..ScopeLayoutMeas::default()
                },
                ScopeLayoutMeas {
                    col: 5,
                    is_complete_map: true,
                    ..ScopeLayoutMeas::default()
                },
            ],
            dims: vec![
                ScopeLayoutDim {
                    col: 3,
                    path: 0,
                    kind: ScopeLayoutDimKind::Int,
                    flags: Vec::new(),
                },
                ScopeLayoutDim {
                    col: 6,
                    path: 0,
                    kind: ScopeLayoutDimKind::Dict,
                    flags: Vec::new(),
                },
            ],
            rollups: vec![ScopeLayoutRollup {
                nd: 2,
                dims: [0, 1, 0],
            }],
            list_cubes: vec![ScopeLayoutListCube {
                parent_leaf: 7,
                nstr: 2,
                nval: 1,
                complete: true,
                str_leaf: [8, 9, 0],
                val_leaf: [10, 0],
                val_is_float: [true, false],
            }],
            pairs_rel_oid: 2000,
            pairs_member_att: 1,
            pairs_key_att: 2,
            pairs_multiset: false,
            via_rel_oid: Some(3000),
            via_join_att: 1,
            via_member_att: 2,
            ..ScopeLayout::default()
        }],
        ..StoreIndexSnapshot::default()
    });
    cat
}

fn scope_join_query(ir: &mut QueryIr) {
    let mut fact = RelIr::table(1, 1000, "facts", 1_000_000.0);
    fact.sift_source = Some(SiftSourceRef {
        is_table: false,
        source_oid: 5000,
        index_ids: vec![IndexId(0)],
    });
    ir.push_rel(fact);
    ir.push_rel(RelIr::table(2, 2000, "pairs", 500.0));

    let f_mem = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let p_mem = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 2,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let p_key = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 2,
            attno: 2,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let c42 = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Const(ConstVal::Int64(42)),
    ));
    let join_eq = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: true,
            args: vec![f_mem, p_mem],
        },
    ));
    let key_eq = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: true,
            args: vec![p_key, c42],
        },
    ));
    ir.push_qual(QualIr {
        pg_node: PgNodeId(1),
        expr: join_eq,
        required_relids: RelIdSet::singleton(1).union(&RelIdSet::singleton(2)),
        is_join_clause: true,
        is_pushed_down: false,
        norm_selec: None,
        outer_selec: None,
        position: 0,
    });
    ir.push_qual(QualIr {
        pg_node: PgNodeId(2),
        expr: key_eq,
        required_relids: RelIdSet::singleton(2),
        is_join_clause: false,
        is_pushed_down: true,
        norm_selec: None,
        outer_selec: None,
        position: 1,
    });
}

#[test]
fn scope_planner_selects_cube_rollup_bin_band_list_cube_map_each_topk_and_refusals() {
    let cat = base_scope_catalog(ScopeReadiness::Ready);

    // 1. Multi-dim rollup cube + bin-band CASE
    let mut ir = QueryIr::upper_agg();
    ir.flags.insert(QueryFlags::HAS_AGGS);
    scope_join_query(&mut ir);
    let d0 = ir.push_expr(ExprIr::new(
        pg_oid::INT4,
        ExprKind::Var {
            rti: 1,
            attno: 3,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let d1 = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Var {
            rti: 1,
            attno: 6,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let lbl_low = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Const(ConstVal::Text(Arc::from("low"))),
    ));
    let lbl_hi = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Const(ConstVal::Text(Arc::from("high"))),
    ));
    let case_band = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Case {
            arg: None,
            whens: vec![(d0, lbl_low)],
            default: Some(lbl_hi),
        },
    ));
    let m_col = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 2,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let sum_agg = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::AggRef {
            aggfnoid: 2107,
            kind: Some(KnownAggKind::Sum),
            args: vec![m_col],
            distinct: Vec::new(),
            order: Vec::new(),
            filter: None,
            star: false,
            trantype_fixed: true,
            transfn_cost: 0.0025,
        },
    ));
    ir.group_clause.push(SortGroupIr {
        expr: Some(d0),
        ..SortGroupIr::default()
    });
    ir.group_clause.push(SortGroupIr {
        expr: Some(d1),
        ..SortGroupIr::default()
    });
    ir.group_clause.push(SortGroupIr {
        expr: Some(case_band),
        ..SortGroupIr::default()
    });
    ir.targets.push(TargetEntryIr {
        resno: 1,
        name: "total".to_owned(),
        expr: sum_agg,
        resjunk: false,
        sort_group_ref: 0,
    });

    match plan_scope(&ir, &cat) {
        ScopePlanChoice::Cube(cube) => {
            assert_eq!(cube.bound_keys, vec![42]);
            assert_eq!(cube.use_rollup, Some(0));
            assert_eq!(cube.bin_band_count, 2);
        }
        other => panic!("expected ScopeCube, got {other:?}"),
    }

    // 2. JSONB map_each + SLC1 list-cube
    let mut ir_map = QueryIr::upper_agg();
    ir_map.flags.insert(QueryFlags::HAS_AGGS);
    scope_join_query(&mut ir_map);
    let fn_each = ir_map.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Func {
            funcid: 3931,
            builtin: BuiltinFunc::JsonbEach,
            args: Vec::new(),
        },
    ));
    let mut fn_rel = RelIr::table(3, 0, "je", 5.0);
    fn_rel.rte_kind = RteKind::Function;
    fn_rel.func_expr = Some(fn_each);
    ir_map.push_rel(fn_rel);
    match plan_scope(&ir_map, &cat) {
        ScopePlanChoice::Cube(c) => assert_eq!(c.map_each_slots, vec![1]),
        other => panic!("expected map_each ScopeCube, got {other:?}"),
    }

    let mut ir_lc = QueryIr::upper_agg();
    ir_lc.flags.insert(QueryFlags::HAS_AGGS);
    scope_join_query(&mut ir_lc);
    let fn_rs = ir_lc.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Func {
            funcid: 3270,
            builtin: BuiltinFunc::JsonbToRecordset,
            args: Vec::new(),
        },
    ));
    let mut rs_rel = RelIr::table(3, 0, "rs", 5.0);
    rs_rel.rte_kind = RteKind::Function;
    rs_rel.func_expr = Some(fn_rs);
    ir_lc.push_rel(rs_rel);
    match plan_scope(&ir_lc, &cat) {
        ScopePlanChoice::Cube(c) => assert_eq!(c.list_cube_idx, Some(0)),
        other => panic!("expected list_cube ScopeCube, got {other:?}"),
    }

    // 3. ScopeTopK ring selection
    let mut ir_topk = QueryIr::new(HookStage::UpperPaths(UpperKind::Limit));
    scope_join_query(&mut ir_topk);
    let ring_var = ir_topk.push_expr(ExprIr::new(
        pg_oid::TIMESTAMP,
        ExprKind::Var {
            rti: 1,
            attno: 4,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    ir_topk.sort_clause.push(SortGroupIr {
        expr: Some(ring_var),
        desc: true,
        ..SortGroupIr::default()
    });
    let lim = ir_topk.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Const(ConstVal::Int64(25)),
    ));
    ir_topk.limit_count = Some(lim);
    match plan_scope(&ir_topk, &cat) {
        ScopePlanChoice::ScopeTopK(t) => {
            assert_eq!(t.ring_col, 4);
            assert_eq!(t.limit, 25);
        }
        other => panic!("expected ScopeTopK, got {other:?}"),
    }

    // 4. 2-leg UNION covering semi-join -> UnionSemiProbe (PG 19 caps)
    let mut ir_union = QueryIr::new(HookStage::JoinPaths);
    ir_union.pg_caps = PgRuntimeCaps::pg19();
    let mut fact = RelIr::table(1, 1000, "facts", 500_000.0);
    fact.sift_source = Some(SiftSourceRef {
        is_table: false,
        source_oid: 5000,
        index_ids: vec![IndexId(0)],
    });
    ir_union.push_rel(fact);
    let mut cte_rel = RelIr::table(2, 0, "mems", 200.0);
    cte_rel.rte_kind = RteKind::Cte;
    cte_rel.cte_name = Some("mems".to_owned());
    ir_union.push_rel(cte_rel);
    ir_union.joins.push(SpecialJoinIr {
        join_type: JoinType::Semi,
        min_lefthand: RelIdSet::singleton(1),
        min_righthand: RelIdSet::singleton(2),
        syn_lefthand: RelIdSet::singleton(1),
        syn_righthand: RelIdSet::singleton(2),
        delay_upper_joins: false,
        lhs_strict: true,
        on_quals: Vec::new(),
    });
    let fm = ir_union.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let cm = ir_union.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 2,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let u_eq = ir_union.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: true,
            args: vec![fm, cm],
        },
    ));
    ir_union.push_qual(QualIr {
        pg_node: PgNodeId(1),
        expr: u_eq,
        required_relids: RelIdSet::singleton(1).union(&RelIdSet::singleton(2)),
        is_join_clause: true,
        is_pushed_down: false,
        norm_selec: None,
        outer_selec: None,
        position: 0,
    });
    let mut arm0 = QueryIr::upper_agg();
    arm0.push_rel(RelIr::table(1, 2000, "pairs", 100.0));
    let ak0 = arm0.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 2,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let ac0 = arm0.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Const(ConstVal::Int64(99)),
    ));
    let aeq0 = arm0.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: true,
            args: vec![ak0, ac0],
        },
    ));
    arm0.push_qual(QualIr {
        pg_node: PgNodeId(1),
        expr: aeq0,
        required_relids: RelIdSet::singleton(1),
        is_join_clause: false,
        is_pushed_down: true,
        norm_selec: None,
        outer_selec: None,
        position: 0,
    });
    let arm1 = arm0.clone();
    let mut body = QueryIr::upper_agg();
    body.set_op = Some(Box::new(SetOpIr {
        kind: SetOpKind::Union,
        arms: vec![arm0, arm1],
    }));
    ir_union.ctes.push(CteIr {
        name: "mems".to_owned(),
        recursive: false,
        materialize: CteMaterialize::Always,
        ref_count: 1,
        is_dimension_like: false,
        is_scope_pairs: true,
        has_sift_scan: false,
        has_raising_expr: false,
        has_lateral_ref: false,
        est_rows: 200.0,
        body: Some(Box::new(body)),
    });
    match plan_scope(&ir_union, &cat) {
        ScopePlanChoice::UnionSemiProbe(u) => {
            assert_eq!(u.bound_key, Some(99));
            assert!(!u.uses_semi_unique_path);
        }
        other => panic!("expected UnionSemiProbe, got {other:?}"),
    }

    // 5. Fallback refusal slugs for stale / serializable summaries
    let stale_cat = base_scope_catalog(ScopeReadiness::Stale);
    match plan_scope(&ir, &stale_cat) {
        ScopePlanChoice::Fallback(r) => assert_eq!(r.slug, RefusalSlug::Stale),
        other => panic!("expected Stale fallback, got {other:?}"),
    }
    let mut ir_ser = ir;
    ir_ser.flags.insert(QueryFlags::SERIALIZABLE);
    match plan_scope(&ir_ser, &cat) {
        ScopePlanChoice::Fallback(r) => assert_eq!(r.slug, RefusalSlug::Serializable),
        other => panic!("expected Serializable fallback, got {other:?}"),
    }
}
