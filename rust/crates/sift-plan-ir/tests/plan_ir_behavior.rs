//! Behavioral and parity tests for `sift-plan-ir`.

use std::sync::Arc;

use sift_col_api::ColOp;
use sift_plan_ir::{
    AsofCmp, AsofDir, AsofShape, BoolOpKind, BuiltinFunc, CmpOp, CoercionKind, ConstVal,
    DateBinShape, ExprIr, ExprKind, ExprProps, FilterReg, GraceJoinType, HookStage, Interval16,
    JoinShape, JoinType, JsonbQualKind, ParamKind, PgNodeId, PgRuntimeCaps, PredTerm, QualIr,
    QueryFlags, QueryIr, RefusalCandidate, RefusalRecord, RefusalSlug, RefusalTrace, RelIdSet,
    RelIr, ShapeVerdict, TimeGrain, TimeWindow, WinArgType, WinShape, WinShapeFunc, WinxKind,
    check_asof_shape, check_datebin_shape, check_join_shape, check_winx_shape, collect_var_refs,
    expr_has_prop, extract_time_bounds, normalize_quals, pg_oid, shape_build_bytes,
};

#[test]
fn pg_runtime_caps_capture_version_diffs() {
    let pg17 = PgRuntimeCaps::pg17();
    let pg18 = PgRuntimeCaps::pg18();
    let pg19 = PgRuntimeCaps::pg19();
    let pg20 = PgRuntimeCaps::pg20_dev();

    assert!(pg17.json_null_cast_raises);
    assert!(!pg18.json_null_cast_raises);
    assert!(pg17.supports_semi_unique_path);
    assert!(pg18.supports_semi_unique_path);
    assert!(!pg19.supports_semi_unique_path);
    assert!(!pg20.supports_semi_unique_path);
    assert!(!pg17.tracks_disabled_nodes);
    assert!(pg18.tracks_disabled_nodes);
    assert_eq!(CmpOp::Eq.to_col_op(), Some(ColOp::Eq));
    assert_eq!(CmpOp::Lt.commute(), Some(CmpOp::Gt));
    assert_eq!(CmpOp::Le.negate(), Some(CmpOp::Gt));
}

#[test]
fn query_ir_opaque_escape_hatch_tracks_vars_and_props() {
    let mut ir = QueryIr::new(HookStage::RelPaths);
    let mut fact = RelIr::table(1, 1001, "events", 50_000.0);
    fact.notnull_attnums.insert(1);
    ir.push_rel(fact);

    let opaque = ir.push_expr(
        ExprIr::new(
            pg_oid::TEXT,
            ExprKind::Opaque {
                var_refs: vec![(1, 3), (1, 7)],
            },
        )
        .with_node(PgNodeId(42))
        .with_props(ExprProps::MAY_RAISE.union(ExprProps::VOLATILE))
        .with_cost(0.05),
    );
    let relab = ir.push_expr(ExprIr::new(pg_oid::TEXT, ExprKind::Relabel { arg: opaque }));

    let mut vars = Vec::new();
    collect_var_refs(&ir.exprs, relab, &mut vars);
    assert_eq!(vars, vec![(1, 3), (1, 7)]);
    assert!(expr_has_prop(&ir.exprs, relab, ExprProps::MAY_RAISE));
    assert!(expr_has_prop(&ir.exprs, relab, ExprProps::VOLATILE));
    assert!(!expr_has_prop(&ir.exprs, relab, ExprProps::HAS_AGG));
}

#[test]
fn predicate_normalization_folds_or_in_optional_param_and_jsonb() {
    let mut ir = QueryIr::upper_agg();
    ir.push_rel(RelIr::table(1, 1001, "events", 100_000.0));

    // OR of equalities on col 1 -> InList([10, 20])
    let v1 = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Var {
            rti: 1,
            attno: 1,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let c10 = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Const(ConstVal::Int64(10)),
    ));
    let c20 = ir.push_expr(ExprIr::new(
        pg_oid::INT8,
        ExprKind::Const(ConstVal::Int64(20)),
    ));
    let eq10 = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: Some(CmpOp::Ne),
            hashable: true,
            args: vec![v1, c10],
        },
    ));
    let eq20 = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 410,
            funcid: 467,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: Some(CmpOp::Ne),
            hashable: true,
            args: vec![v1, c20],
        },
    ));
    let or_eq = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::BoolOp {
            op: BoolOpKind::Or,
            args: vec![eq10, eq20],
        },
    ));
    ir.push_qual(QualIr {
        pg_node: PgNodeId(1),
        expr: or_eq,
        required_relids: RelIdSet::singleton(1),
        is_join_clause: false,
        is_pushed_down: true,
        norm_selec: None,
        outer_selec: None,
        position: 0,
    });

    // Optional parameter pattern: ($1 IS NULL OR col2 = $1)
    let v2 = ir.push_expr(ExprIr::new(
        pg_oid::INT4,
        ExprKind::Var {
            rti: 1,
            attno: 2,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let p1 = ir.push_expr(ExprIr::new(
        pg_oid::INT4,
        ExprKind::Param {
            kind: ParamKind::Extern,
            id: 1,
        },
    ));
    let p1_null = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::NullTest {
            is_null: true,
            arg_is_row: false,
            arg: p1,
        },
    ));
    let eq_p1 = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 96,
            funcid: 65,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: Some(CmpOp::Ne),
            hashable: true,
            args: vec![v2, p1],
        },
    ));
    let opt_or = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::BoolOp {
            op: BoolOpKind::Or,
            args: vec![p1_null, eq_p1],
        },
    ));
    ir.push_qual(QualIr {
        pg_node: PgNodeId(2),
        expr: opt_or,
        required_relids: RelIdSet::singleton(1),
        is_join_clause: false,
        is_pushed_down: true,
        norm_selec: None,
        outer_selec: None,
        position: 1,
    });

    // JSONB typeof guard: jsonb_typeof(doc -> 'price') = 'number'
    let doc = ir.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Var {
            rti: 1,
            attno: 4,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let k_price = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Const(ConstVal::Text(Arc::from("price"))),
    ));
    let ext = ir.push_expr(ExprIr::new(
        pg_oid::JSONB,
        ExprKind::Func {
            funcid: 1,
            builtin: BuiltinFunc::JsonbExtract,
            args: vec![doc, k_price],
        },
    ));
    let tyof = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Func {
            funcid: 2,
            builtin: BuiltinFunc::JsonbTypeof,
            args: vec![ext],
        },
    ));
    let c_num = ir.push_expr(ExprIr::new(
        pg_oid::TEXT,
        ExprKind::Const(ConstVal::Text(Arc::from("number"))),
    ));
    let ty_eq = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 98,
            funcid: 67,
            cmp: Some(CmpOp::Eq),
            opfamily_strats: Vec::new(),
            negator_cmp: Some(CmpOp::Ne),
            hashable: true,
            args: vec![tyof, c_num],
        },
    ));
    ir.push_qual(QualIr {
        pg_node: PgNodeId(3),
        expr: ty_eq,
        required_relids: RelIdSet::singleton(1),
        is_join_clause: false,
        is_pushed_down: true,
        norm_selec: None,
        outer_selec: None,
        position: 2,
    });

    let norm = normalize_quals(&ir);
    assert!(!norm.contradiction);
    assert!(norm.terms.iter().any(|t| matches!(
        t,
        PredTerm::InList { rti: 1, attno: 1, negated: false, vals, .. } if vals.len() == 2
    )));
    assert!(norm.terms.iter().any(|t| matches!(
        t,
        PredTerm::OptionalParam {
            rti: 1,
            attno: 2,
            param_id: 1,
            cmp: CmpOp::Eq
        }
    )));
    assert_eq!(norm.jsonb_quals.len(), 1);
    assert_eq!(norm.jsonb_quals[0].kind, JsonbQualKind::TypeEq);
    assert_eq!(norm.jsonb_quals[0].key.as_ref(), "price");
}

#[test]
fn time_bounds_extraction_contradiction_and_gap_union() {
    let mut ir = QueryIr::upper_agg();
    ir.push_rel(RelIr::table(1, 1001, "events", 10_000.0));
    let ts = ir.push_expr(ExprIr::new(
        pg_oid::DATE,
        ExprKind::Var {
            rti: 1,
            attno: 3,
            levelsup: 0,
            nulling_rels: RelIdSet::new(),
        },
    ));
    let c100 = ir.push_expr(ExprIr::new(
        pg_oid::DATE,
        ExprKind::Const(ConstVal::Int64(100)),
    ));
    let c200 = ir.push_expr(ExprIr::new(
        pg_oid::DATE,
        ExprKind::Const(ConstVal::Int64(200)),
    ));
    let ge = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 1,
            funcid: 1,
            cmp: Some(CmpOp::Ge),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: false,
            args: vec![ts, c100],
        },
    ));
    let lt = ir.push_expr(ExprIr::new(
        pg_oid::BOOL,
        ExprKind::Op {
            opno: 2,
            funcid: 2,
            cmp: Some(CmpOp::Lt),
            opfamily_strats: Vec::new(),
            negator_cmp: None,
            hashable: false,
            args: vec![ts, c200],
        },
    ));
    for (i, expr) in [ge, lt].into_iter().enumerate() {
        ir.push_qual(QualIr {
            pg_node: PgNodeId((i + 1) as u32),
            expr,
            required_relids: RelIdSet::singleton(1),
            is_join_clause: false,
            is_pushed_down: true,
            norm_selec: None,
            outer_selec: None,
            position: i as u32,
        });
    }

    let Some(win) = extract_time_bounds(&ir, 1, 3) else {
        panic!("expected extracted time window");
    };
    assert_eq!(win, TimeWindow::closed(1, 3, 100, 199));
    assert_eq!(TimeGrain::from_name("MONTH"), Some(TimeGrain::Month));

    // Gap <= 25%: [100, 199] (len 100) and [220, 319] (len 100), union len 220 <= 1.25 * 200 = 250
    let near = TimeWindow::closed(1, 3, 220, 319);
    assert_eq!(
        win.union_within_gap(&near, 0.25),
        Some(TimeWindow::closed(1, 3, 100, 319))
    );
    // Gap > 25%: [400, 499], union len 400 > 250
    let far = TimeWindow::closed(1, 3, 400, 499);
    assert_eq!(win.union_within_gap(&far, 0.25), None);
}

#[test]
fn shape_validators_and_25_refusals_explain_sift_rendering() {
    // FilterReg deduplicates and enforces 64-clause limit.
    let mut freg = FilterReg::new();
    for i in 0u8..64 {
        assert_eq!(freg.add(&[i]), Ok(usize::from(i)));
    }
    assert_eq!(freg.add(&[5]), Ok(5));
    assert_eq!(freg.add(&[99]), Err(ShapeVerdict::FilterTooMany));

    // Grace join shape check.
    let gj = JoinShape {
        join_type: JoinType::Inner,
        nequi: 1,
        nother: 0,
        nunhashable: 0,
        build_rows: 1_000_000.0,
        build_width: 64.0,
        hash_mem_bytes: 8 * 1024 * 1024,
    };
    assert!(shape_build_bytes(gj.build_rows, gj.build_width) > gj.hash_mem_bytes / 2);
    assert_eq!(check_join_shape(&gj), Ok(GraceJoinType::Inner));

    // ASOF join shape check.
    let asof = AsofShape {
        join_type: JoinType::Left,
        on_true: true,
        single_table: true,
        limit_one: true,
        has_offset: false,
        nsort: 1,
        sort_on_ts: true,
        sort_desc: true,
        nkey_eq: 1,
        nts_cmp: 1,
        ts_cmp: AsofCmp::Le,
        nother: 0,
        types_ok: true,
    };
    let Ok(spec) = check_asof_shape(&asof) else {
        panic!("expected valid ASOF spec");
    };
    assert_eq!(spec.dir, AsofDir::Backward);
    assert!(!spec.strict);

    // DateBin & Winx shape checks.
    let db = DateBinShape {
        stride_const: true,
        stride_null: false,
        origin_const: true,
        origin_null: false,
        source_ok: true,
        stride: Interval16 {
            months: 0,
            days: 1,
            time_us: 0,
        },
        origin: 0,
    };
    assert!(check_datebin_shape(&db).is_ok());
    let win = WinShape {
        funcs: vec![WinShapeFunc {
            kind: WinxKind::Avg,
            arg_type: WinArgType::Num64,
            has_filter: true,
            known: true,
        }],
        frame_from_start: true,
        window_mode: true,
        topk: false,
    };
    assert_eq!(check_winx_shape(&win), ShapeVerdict::Ok);

    // Verify all 25 refusal slugs round-trip and EXPLAIN (SIFT) renders cleanly.
    assert_eq!(RefusalSlug::ALL.len(), 25);
    for slug in RefusalSlug::ALL {
        assert_eq!(RefusalSlug::from_slug(slug.slug()), Some(slug));
    }

    let mut trace = RefusalTrace::new();
    trace.record(
        RefusalRecord::new("single", RefusalSlug::Cost, "normal cheaper")
            .with_rows(5_000.0)
            .with_costs(120.5, 80.0),
    );
    trace.record(
        RefusalRecord::new("single", RefusalSlug::JsonOrder, "PG17 null cast").with_rows(50_000.0),
    );
    trace.record(
        RefusalRecord::new("preagg", RefusalSlug::Stale, "needs maintain")
            .with_rows(10_000.0)
            .with_candidate(RefusalCandidate {
                index_oid: 5001,
                am_oid: 9001,
                index_name: "idx_daily_preagg".to_owned(),
                am_name: "sift_preagg".to_owned(),
                cube_ordinal: Some(0),
                coverage: Some(0.95),
                linked_ratio: Some(1.0),
            }),
    );
    trace.mark_used("scope");

    let report = trace.to_explain_report();
    assert_eq!(report.notes.len(), 2);
    assert_eq!(report.notes[0].slug, RefusalSlug::JsonOrder);
    let rendered = report.render_text();
    assert!(rendered.contains("Sift Used: scope"));
    assert!(rendered.contains("json_order"));
    assert!(rendered.contains("idx_daily_preagg"));
    let _ = (CoercionKind::JsonCast, QueryFlags::EXPLAIN_SIFT);
}
