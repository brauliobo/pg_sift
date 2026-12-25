//! End-to-end behavioral and parity tests for `sift-planner`.

use std::sync::Arc;

use sift_plan_ir::{
    BuiltinFunc, CmpOp, CoercionKind, ConstVal, CteIr, CteMaterialize, CustomPathSpec,
    ExistingPathSummary, ExprIr, ExprKind, ExprProps, HookStage, IndexId, JoinType, KnownAggKind,
    PathCost, PgColStatIr, PgNodeId, PgRuntimeCaps, PlanAction, QualIr, QueryFlags, QueryIr,
    RefusalSlug, RelIdSet, RelIr, RewriteVariantKind, RteKind, SetOpIr, SetOpKind, SiftSourceRef,
    SortGroupIr, SpecialJoinIr, StoreAtt, StoreCaps, StoreCatalogSnapshot, StoreIndexSnapshot,
    StoreSchema, StoreStats, TargetEntryIr, TimeWindow, UniqueKeyIr, UnnestKind, pg_oid,
};
use sift_planner::{
    CteTrialDriver, CteVariantId, DriverStep, FuseArm, KeySpan, PlannedStmtSummary, PlannerConfig,
    compute_adaptive_breakeven, plan_adaptive_keys, plan_fuse_cohorts, plan_query,
    plan_union_collapse,
};

fn make_catalog() -> StoreCatalogSnapshot {
    let mut cat = StoreCatalogSnapshot::default();
    cat.push(StoreIndexSnapshot {
        index_oid: 5000,
        rel_oid: 1000,
        name: "idx_facts".to_owned(),
        am_name: "sift_col".to_owned(),
        is_table: false,
        is_partial: false,
        predicate_implied: true,
        caps: StoreCaps::f2_default(),
        schema: StoreSchema {
            is_table: false,
            has_jsonb: true,
            lead_att: 1,
            key_order_atts: vec![1, 2],
            atts: vec![
                StoreAtt {
                    attno: 1,
                    typid: pg_oid::INT8,
                    name: "org_id".to_owned(),
                    ..StoreAtt::default()
                },
                StoreAtt {
                    attno: 2,
                    typid: pg_oid::INT4,
                    name: "cat_id".to_owned(),
                    ..StoreAtt::default()
                },
                StoreAtt {
                    attno: 3,
                    typid: pg_oid::FLOAT8,
                    name: "amount".to_owned(),
                    ..StoreAtt::default()
                },
                StoreAtt {
                    attno: 4,
                    typid: pg_oid::JSONB,
                    is_jsonb: true,
                    name: "doc".to_owned(),
                    shredded_keys: vec!["score".to_owned()],
                    ..StoreAtt::default()
                },
                StoreAtt {
                    attno: 5,
                    typid: pg_oid::INT4,
                    name: "tags".to_owned(),
                    ..StoreAtt::default()
                },
            ],
        },
        stats: StoreStats {
            live_rows: 500_000.0,
            stored_bytes: 16_000_000,
            total_granules: 64,
            nparts: 4,
            nfiles: 4,
            allvis_frac: 1.0,
            ..StoreStats::default()
        },
        scopes: Vec::new(),
    });
    cat
}

fn make_fact_rel() -> RelIr {
    let mut fact = RelIr::table(1, 1000, "facts", 500_000.0);
    fact.sift_source = Some(SiftSourceRef {
        is_table: false,
        source_oid: 5000,
        index_ids: vec![IndexId(0)],
    });
    fact.pg_stats.push(PgColStatIr {
        attno: 1,
        ndistinct: 200.0,
        correlation: 1.0,
        ..PgColStatIr::default()
    });
    fact.pg_stats.push(PgColStatIr {
        attno: 2,
        ndistinct: 20.0,
        ..PgColStatIr::default()
    });
    fact
}

#[test]
fn single_rel_agg_with_grouping_sets_and_ordered_path() {
    let cat = make_catalog();
    let mut ir = QueryIr::upper_agg();
    ir.flags.insert(QueryFlags::HAS_AGGS);
    ir.push_rel(make_fact_rel());
    ir.existing_paths.push(ExistingPathSummary {
        pg_node: PgNodeId(99),
        is_sift_path: false,
        is_ordered: false,
        is_native_index_lookup: false,
        cost: PathCost::new(0.0, 50_000.0),
        rows: 500_000.0,
    });

    let k1 = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let k2 = ir.push_expr(ExprIr::new(
        pg_oid::INT4,
        ExprKind::Var {
            rti: 1,
            attno: 2,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let amt = ir.push_expr(ExprIr::new(
        pg_oid::FLOAT8,
        ExprKind::Var {
            rti: 1,
            attno: 3,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let sum = ir.push_expr(ExprIr::new(
        pg_oid::FLOAT8,
        ExprKind::AggRef {
            aggfnoid: 2111,
            kind: Some(KnownAggKind::Sum),
            args: vec![amt],
            distinct: Vec::new(),
            order: Vec::new(),
            filter: None,
            star: false,
            trantype_fixed: true,
            transfn_cost: 0.0025,
        },
    ));

    ir.group_clause.push(SortGroupIr {
        tle_sort_group_ref: 1,
        expr: Some(k1),
        ..SortGroupIr::default()
    });
    ir.group_clause.push(SortGroupIr {
        tle_sort_group_ref: 2,
        expr: Some(k2),
        ..SortGroupIr::default()
    });
    ir.grouping_sets = vec![vec![1, 2], vec![1], vec![]];
    ir.targets.push(TargetEntryIr {
        resno: 1,
        name: "total".to_owned(),
        expr: sum,
        resjunk: false,
        sort_group_ref: 0,
    });

    let dec = plan_query(&ir, &cat, &PlannerConfig::default());
    assert!(dec.has_custom_path());
    assert!(dec.refusals.is_empty());
    let Some(PlanAction::AddCustomPath(CustomPathSpec::SingleAgg(agg))) = dec.actions.first()
    else {
        panic!("expected SingleAgg path, got {:?}", dec.actions);
    };
    assert_eq!(agg.grouping_set_masks, vec![0b11, 0b01, 0b00]);
    assert_eq!(agg.group_keys.len(), 2);
}

#[test]
fn sans_io_cte_trial_driver_evaluates_four_variants_and_picks_winner() {
    let cat = make_catalog();
    let mut ir = QueryIr::new(HookStage::PlannerTop);
    ir.push_rel(make_fact_rel());
    ir.ctes.push(CteIr {
        name: "dim_keys".to_owned(),
        recursive: false,
        materialize: CteMaterialize::Always,
        ref_count: 2,
        is_dimension_like: true,
        is_scope_pairs: false,
        has_sift_scan: false,
        has_raising_expr: false,
        has_lateral_ref: true,
        est_rows: 100.0,
        body: None,
    });
    ir.ctes.push(CteIr {
        name: "base_facts".to_owned(),
        recursive: false,
        materialize: CteMaterialize::Always,
        ref_count: 2,
        is_dimension_like: false,
        is_scope_pairs: false,
        has_sift_scan: true,
        has_raising_expr: false,
        has_lateral_ref: false,
        est_rows: 500_000.0,
        body: None,
    });

    let mut driver = CteTrialDriver::new(PlannerConfig::default());

    // Step 1: Original baseline
    let DriverStep::PlanVariant(op1) = driver.begin(&ir, &cat) else {
        panic!("expected Original variant");
    };
    assert_eq!(op1.variant, CteVariantId::Original);

    // Step 2: DimInlined
    let DriverStep::PlanVariant(op2) = driver.feed(PlannedStmtSummary {
        variant: Some(CteVariantId::Original),
        cost: PathCost::new(10.0, 20_000.0),
        runs_agg_scan: false,
        repeated_lateral_work: false,
        union_scans_safe: true,
        ..PlannedStmtSummary::default()
    }) else {
        panic!("expected DimInlined variant");
    };
    assert_eq!(op2.variant, CteVariantId::DimInlined);

    // Step 3: CteInlined (cheaper, runs SiftAgg, but reports repeated lateral work!)
    let DriverStep::PlanVariant(op3) = driver.feed(PlannedStmtSummary {
        variant: Some(CteVariantId::DimInlined),
        cost: PathCost::new(10.0, 4_000.0),
        runs_agg_scan: true,
        repeated_lateral_work: true,
        union_scans_safe: true,
        ..PlannedStmtSummary::default()
    }) else {
        panic!("expected CteInlined variant");
    };
    assert_eq!(op3.variant, CteVariantId::CteInlined);

    // Step 4: Conditional LateralShared triggered because best had repeated_lateral_work
    let DriverStep::PlanVariant(op4) = driver.feed(PlannedStmtSummary {
        variant: Some(CteVariantId::CteInlined),
        cost: PathCost::new(10.0, 1_200.0),
        runs_agg_scan: true,
        repeated_lateral_work: true,
        union_scans_safe: true,
        ..PlannedStmtSummary::default()
    }) else {
        panic!("expected LateralShared variant");
    };
    assert_eq!(op4.variant, CteVariantId::LateralShared);

    // Step 5: LateralShared beats CteInlined -> Done(LateralShared)
    let DriverStep::Done(winner) = driver.feed(PlannedStmtSummary {
        variant: Some(CteVariantId::LateralShared),
        cost: PathCost::new(10.0, 900.0),
        runs_agg_scan: true,
        repeated_lateral_work: false,
        union_scans_safe: true,
        ..PlannedStmtSummary::default()
    }) else {
        panic!("expected Done");
    };
    assert_eq!(winner.variant, CteVariantId::LateralShared);
    assert_eq!(winner.variants_evaluated, 4);
    assert!(winner.runs_agg_scan);
}

#[test]
fn union_all_collapse_and_adaptive_key_route() {
    let cat = make_catalog();
    let mut arm1 = QueryIr::upper_agg();
    arm1.flags.insert(QueryFlags::HAS_AGGS);
    arm1.push_rel(make_fact_rel());
    let arm2 = arm1.clone();

    let mut top = QueryIr::new(HookStage::PlannerTop);
    top.set_op = Some(Box::new(SetOpIr {
        kind: SetOpKind::UnionAll,
        arms: vec![arm1, arm2],
    }));
    top.ctes.push(CteIr {
        name: "selected_orgs".to_owned(),
        recursive: false,
        materialize: CteMaterialize::Always,
        ref_count: 2,
        is_dimension_like: true,
        is_scope_pairs: false,
        has_sift_scan: false,
        has_raising_expr: false,
        has_lateral_ref: false,
        est_rows: 10.0,
        body: None,
    });

    let Some(u_dir) = plan_union_collapse(&top) else {
        panic!("expected UNION ALL collapse");
    };
    assert_eq!(u_dir.variant, RewriteVariantKind::UnionCollapsed);
    assert!(u_dir.collapse_union_arms);

    let be = compute_adaptive_breakeven(15.0, 3_000.0);
    assert_eq!(be.map(|b| b.threshold_keys), Some(200));
    let Some(a_dir) = plan_adaptive_keys(&top, &cat, be) else {
        panic!("expected adaptive _sift_key_route directive");
    };
    assert_eq!(a_dir.variant, RewriteVariantKind::AdaptiveKeyRoute);
    assert_eq!(a_dir.adaptive_threshold, Some(200));
}

#[test]
fn star_join_unnest_and_cohort_fuse() {
    let cat = make_catalog();

    // 1. Fact + unique dim star join
    let mut ir_star = QueryIr::upper_agg();
    ir_star.flags.insert(QueryFlags::HAS_AGGS);
    ir_star.push_rel(make_fact_rel());
    let mut dim = RelIr::table(2, 2000, "orgs", 200.0);
    dim.notnull_attnums.insert(1);
    dim.unique_key_sets.push(UniqueKeyIr {
        index_oid: 7000,
        attnums: vec![1],
        is_primary: true,
        is_partial: false,
        nulls_not_distinct: false,
        enforced: true,
    });
    dim.pg_stats.push(PgColStatIr {
        attno: 1,
        hist_min: Some(1),
        hist_max: Some(250),
        ..PgColStatIr::default()
    });
    ir_star.push_rel(dim);
    ir_star.existing_paths.push(ExistingPathSummary {
        pg_node: PgNodeId(1),
        is_sift_path: false,
        is_ordered: false,
        is_native_index_lookup: false,
        cost: PathCost::new(0.0, 80_000.0),
        rows: 500_000.0,
    });

    let fk = ir_star.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let pk = ir_star.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 2,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let jeq = ir_star.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: true,
            args: vec![fk, pk],
        },
    ));
    ir_star.push_qual(QualIr {
        pg_node: PgNodeId(1),
        expr: jeq,
        required_relids: RelIdSet::singleton(1).union(&RelIdSet::singleton(2)),
        is_join_clause: true,
        is_pushed_down: false,
        norm_selec: None,
        outer_selec: None,
        position: 0,
    });
    ir_star.joins.push(SpecialJoinIr {
        join_type: JoinType::Left,
        min_lefthand: RelIdSet::singleton(1),
        min_righthand: RelIdSet::singleton(2),
        syn_lefthand: RelIdSet::singleton(1),
        syn_righthand: RelIdSet::singleton(2),
        delay_upper_joins: false,
        lhs_strict: false,
        on_quals: Vec::new(),
    });

    let dec_star = plan_query(&ir_star, &cat, &PlannerConfig::default());
    let star_found = dec_star.actions.iter().find_map(|a| match a {
        PlanAction::AddCustomPath(CustomPathSpec::JoinStarAgg(j)) => Some(j),
        _ => None,
    });
    let Some(star) = star_found else {
        panic!("expected JoinStarAgg, got {:?}", dec_star);
    };
    assert_eq!(star.dims.len(), 1);
    assert!(star.dims[0].non_fanout_proven);
    assert!(star.dims[0].use_dense_table);

    // 2. Lateral jsonb_each unnest aggregate
    let mut ir_un = QueryIr::upper_agg();
    ir_un.flags.insert(QueryFlags::HAS_AGGS);
    ir_un.push_rel(make_fact_rel());
    let doc_v = ir_un.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Var {
            rti: 1,
            attno: 4,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let je_fn = ir_un.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Func {
            funcid: 3931,
            builtin: BuiltinFunc::JsonbEach,
            args: vec![doc_v],
        },
    ));
    let mut u_rel = RelIr::table(2, 0, "kv", 5.0);
    u_rel.rte_kind = RteKind::Function;
    u_rel.lateral_relids = RelIdSet::singleton(1);
    u_rel.func_expr = Some(je_fn);
    ir_un.push_rel(u_rel);
    ir_un.existing_paths.push(ExistingPathSummary {
        pg_node: PgNodeId(1),
        is_sift_path: false,
        is_ordered: false,
        is_native_index_lookup: false,
        cost: PathCost::new(0.0, 90_000.0),
        rows: 500_000.0,
    });

    let dec_un = plan_query(&ir_un, &cat, &PlannerConfig::default());
    let un_found = dec_un.actions.iter().find_map(|a| match a {
        PlanAction::AddCustomPath(CustomPathSpec::UnnestAgg(u)) => Some(u),
        _ => None,
    });
    let Some(un) = un_found else {
        panic!("expected UnnestAgg, got {:?}", dec_un);
    };
    assert_eq!(un.kind, UnnestKind::JsonbEach);
    assert_eq!(un.source_att, 4);

    // 3. Cohort fuse (<= 25% gap fuses; > 25% gap stays separate)
    let make_arm = |id: u32, lo: i64, hi: i64| FuseArm {
        arm_id: id,
        index_oid: 5000,
        is_table: false,
        nparts: 4,
        parts_sig: 0xAA,
        snap_id: 1,
        parallel: false,
        ordered: false,
        unnest: false,
        param_exec: false,
        cube_served: false,
        dependency: false,
        session_dep: false,
        raise_mask: 0,
        route_sig: 0,
        jsonqual_sig: 0,
        key_spans: vec![KeySpan { lo: 1, hi: 10 }],
        time_windows: vec![TimeWindow::closed(1, 2, lo, hi)],
    };
    let arms = [
        make_arm(1, 100, 199),
        make_arm(2, 220, 319), // 20-day gap <= 25% -> joins arm 1
        make_arm(3, 900, 999), // far away -> excluded from cohort
    ];
    let cohorts = plan_fuse_cohorts(&arms, false);
    assert_eq!(cohorts.len(), 1);
    assert_eq!(cohorts[0].member_ids, vec![1, 2]);
    assert_eq!(
        cohorts[0].merged_time_windows,
        vec![TimeWindow::closed(1, 2, 100, 319)]
    );
}

#[test]
fn pg17_vs_pg18_jsonb_cast_raise_order_safety() {
    let cat = make_catalog();

    let build_jsonb_cast_query = |caps: PgRuntimeCaps, with_typeof_guard: bool| -> QueryIr {
        let mut ir = QueryIr::upper_agg();
        ir.pg_caps = caps;
        ir.flags.insert(QueryFlags::HAS_AGGS);
        ir.push_rel(make_fact_rel());
        ir.existing_paths.push(ExistingPathSummary {
            pg_node: PgNodeId(1),
            is_sift_path: false,
            is_ordered: false,
            is_native_index_lookup: false,
            cost: PathCost::new(0.0, 80_000.0),
            rows: 500_000.0,
        });

        let doc = ir.push_expr(ExprIr::new(
            pg_oid::JSONB,
            ExprKind::Var {
                rti: 1,
                attno: 4,
                levelsup: 0,
                nulling_rels: RelIdSet::new(),
            },
        ));
        let k_score = ir.push_expr(ExprIr::new(
            pg_oid::TEXT,
            ExprKind::Const(ConstVal::Text(Arc::from("score"))),
        ));
        // Direct JSONB extraction `(doc -> 'score')::float8` — raises on JSON `null` in PG 17, returns NULL in PG 18+.
        let ext = ir.push_expr(ExprIr::new(
            pg_oid::JSONB,
            ExprKind::Func {
                funcid: 3478,
                builtin: BuiltinFunc::JsonbExtract,
                args: vec![doc, k_score],
            },
        ));
        let cast_f8 = ir.push_expr(
            ExprIr::new(
                pg_oid::FLOAT8,
                ExprKind::Cast {
                    arg: ext,
                    funcid: 316,
                    coercion: CoercionKind::JsonCast,
                    target_typid: pg_oid::FLOAT8,
                },
            )
            .with_props(ExprProps::MAY_RAISE),
        );
        let sum = ir.push_expr(ExprIr::new(
            pg_oid::FLOAT8,
            ExprKind::AggRef {
                aggfnoid: 2111,
                kind: Some(KnownAggKind::Sum),
                args: vec![cast_f8],
                distinct: Vec::new(),
                order: Vec::new(),
                filter: None,
                star: false,
                trantype_fixed: true,
                transfn_cost: 0.0025,
            },
        ));
        ir.targets.push(TargetEntryIr {
            resno: 1,
            name: "s".to_owned(),
            expr: sum,
            resjunk: false,
            sort_group_ref: 0,
        });

        if with_typeof_guard {
            let tyof = ir.push_expr(ExprIr::new(
                pg_oid::TEXT,
                ExprKind::Func {
                    funcid: 4027,
                    builtin: BuiltinFunc::JsonbTypeof,
                    args: vec![ext],
                },
            ));
            let c_num = ir.push_expr(ExprIr::new(
                pg_oid::TEXT,
                ExprKind::Const(ConstVal::Text(Arc::from("number"))),
            ));
            let eq = ir.push_expr(ExprIr::new(
                pg_oid::BOOL,
                ExprKind::Op {
                    opno: 98,
                    funcid: 67,
                    cmp: Some(CmpOp::Eq),
                    opfamily_strats: Vec::new(),
                    negator_cmp: None,
                    hashable: true,
                    args: vec![tyof, c_num],
                },
            ));
            ir.push_qual(QualIr {
                pg_node: PgNodeId(2),
                expr: eq,
                required_relids: RelIdSet::singleton(1),
                is_join_clause: false,
                is_pushed_down: true,
                norm_selec: None,
                outer_selec: None,
                position: 0,
            });
        }
        ir
    };

    // PG 17 unguarded direct JSONB cast -> refused with `RefusalSlug::JsonOrder`
    let dec_pg17_unguarded = plan_query(
        &build_jsonb_cast_query(PgRuntimeCaps::pg17(), false),
        &cat,
        &PlannerConfig::default(),
    );
    assert!(!dec_pg17_unguarded.has_custom_path());
    assert!(
        dec_pg17_unguarded
            .refusals
            .iter()
            .any(|r| r.slug == RefusalSlug::JsonOrder)
    );

    // PG 17 with `jsonb_typeof(doc -> 'score') = 'number'` guard -> accepted!
    let dec_pg17_guarded = plan_query(
        &build_jsonb_cast_query(PgRuntimeCaps::pg17(), true),
        &cat,
        &PlannerConfig::default(),
    );
    assert!(dec_pg17_guarded.has_custom_path());

    // PG 18 unguarded direct JSONB cast -> accepted because PG 18 returns SQL NULL for JSON `null`
    let dec_pg18 = plan_query(
        &build_jsonb_cast_query(PgRuntimeCaps::pg18(), false),
        &cat,
        &PlannerConfig::default(),
    );
    assert!(dec_pg18.has_custom_path());
}
