//! Behavioral unit tests for `sift-plan-ir` modules replacing C logic in
//! `src/agg/plan/{gsets,cte_hoist,union_collapse,flat_rewrite,cte_read_eval}.c`.

use sift_abi::pg::INT2OID;
use sift_abi::pg::TIMESTAMPTZOID;
use std::collections::BTreeSet;

use sift_plan_ir::cte::hoist::CTE_MAT_CORR_AGG_SUBLINK;
use sift_plan_ir::cte::hoist::CTE_MAT_HAS_LIMIT;
use sift_plan_ir::cte::hoist::CTE_MAT_HAS_QUERY;
use sift_plan_ir::cte::hoist::CTE_MAT_IS_INLINED;
use sift_plan_ir::cte::hoist::CteSafeQueryGraph;
use sift_plan_ir::cte::hoist::CteUnnullableRef;
use sift_plan_ir::cte::hoist::DEFERRED_LOC_BASE;
use sift_plan_ir::cte::hoist::HOIST_HAS_AGG_OR_WIN;
use sift_plan_ir::cte::hoist::HOIST_IS_ANY_SUBLINK;
use sift_plan_ir::cte::hoist::HOIST_IS_SELECT;
use sift_plan_ir::cte::hoist::HOIST_NO_CTES;
use sift_plan_ir::cte::hoist::HOIST_NO_MOD_CTE;
use sift_plan_ir::cte::hoist::HOIST_NO_OUTER_REF;
use sift_plan_ir::cte::hoist::HOIST_NO_ROWMARKS;
use sift_plan_ir::cte::hoist::HOIST_NON_VOLATILE;
use sift_plan_ir::cte::hoist::SafeQueryDep;
use sift_plan_ir::cte::hoist::alloc_next_hoisted_id;
use sift_plan_ir::cte::hoist::cte_needs_materialization;
use sift_plan_ir::cte::hoist::cte_sublink_hoistable;
use sift_plan_ir::cte::hoist::deferred_fence_hit_index;
use sift_plan_ir::cte::hoist::deferred_fence_tag_loc;
use sift_plan_ir::cte::hoist::is_hoistable_cte_ref;
use sift_plan_ir::cte::hoist::resolve_uncond_reach_ctes;
use sift_plan_ir::cte::read_eval::TlistRaiseEntry;
use sift_plan_ir::cte::read_eval::TlistRaiseOutcome;
use sift_plan_ir::cte::read_eval::cte_body_filters;
use sift_plan_ir::cte::read_eval::cte_inlined_ok;
use sift_plan_ir::cte::read_eval::eval_exact_reader_update;
use sift_plan_ir::cte::read_eval::eval_expr_refs_rtis;
use sift_plan_ir::cte::read_eval::eval_tlist_raising;
use sift_plan_ir::cte::read_eval::float_agg_ok;
use sift_plan_ir::cte::read_eval::is_float_arith_oid;
use sift_plan_ir::cte::read_eval::is_float_sum_avg_agg_oid;
use sift_plan_ir::cte::read_eval::is_jsonb_srf_oid;
use sift_plan_ir::cte::read_eval::is_passthrough_wrapper;
use sift_plan_ir::cte::read_eval::lat_fence_needed;
use sift_plan_ir::cte::read_eval::postagg_mat_dep_eligible;
use sift_plan_ir::cte::read_eval::quiet_own_raises_eligible;
use sift_plan_ir::cte::read_eval::{QueryKeepsRowsArgs, query_keeps_rows};
use sift_plan_ir::flat_rewrite::{
    AggEmptyKind, ClassifySubselectArgs, KeyEqInput, LateralWrapKind, OID_INT4, OID_INT8,
    SubselectDecorKind, check_key_equality, choose_lateral_wrap, classify_agg_empty,
    classify_subselect, decor_from_eligible, decor_level_eligible, is_flat_level,
    is_one_table_query, is_topk_tie_type,
};
use sift_plan_ir::gsets_prune::{
    GsetBoolOp, GsetCteIr, GsetExprIr, GsetJoinKind, GsetJoinNode, GsetPruneGraph, GsetQueryIr,
    GsetRteIr, GsetRteKind, GsetSetOpNode, GsetTargetIr, is_single_set_plain_group_by,
};
use sift_plan_ir::pg_ast::{
    PG_CTE_MAT_ALWAYS, PG_CTE_MAT_DEFAULT, PG_CTE_MAT_NEVER, PG_Q_HAS_AGGS, PG_Q_HAS_GROUP_CLAUSE,
    PG_Q_HAS_HAVING, PG_Q_HAS_LIMIT, PG_Q_HAS_SUBLINKS, PG_Q_SELECT,
};
use sift_plan_ir::union_collapse::{
    BT_EQ, BT_GE, BT_GT, BT_LE, BT_LT, BranchQualInput, CollapseMode, CommonQualFlags,
    ConstRangeIsEmptyArgs, MergeArmColFlags, MergeColStrategy, OID_DATE, OID_DATERANGE,
    OID_INT4RANGE, OID_INT8RANGE, OID_TIMESTAMP, OID_TSRANGE, OID_TSTZRANGE, const_range_is_empty,
    eval_raising_filter_safe, parse_arm_branch, partition_common_quals, plan_guarded_quals,
    plan_merge_column, range_type_for_type, select_collapse_mode, union_scan_is_unsafe,
};

#[test]
fn gsets_plain_and_consumer_proven_pruning_across_cte_and_window() {
    assert!(is_single_set_plain_group_by(1, &[2, 1, 2], &[1, 2]));
    assert!(!is_single_set_plain_group_by(2, &[1], &[1]));
    assert!(!is_single_set_plain_group_by(1, &[], &[1]));
    assert!(!is_single_set_plain_group_by(1, &[1], &[1, 2]));

    // Build: WITH c AS (SELECT a, b FROM t GROUP BY GROUPING SETS ((a, b), (a), (b), ()))
    //        SELECT a, b FROM c WHERE a IS NOT NULL AND (b = 1 OR b = 2)
    // Wait: OR branch both demand b -> b is demanded! And a IS NOT NULL -> a is demanded!
    // Only (a, b) survives; group_clause_refs = [1, 2] are both covered by (a, b).
    let mut g = GsetPruneGraph::default();
    let va = g.push_expr(GsetExprIr::Var { rti: 1, attno: 1 });
    let vb = g.push_expr(GsetExprIr::Var { rti: 1, attno: 2 });
    let not_null_a = g.push_expr(GsetExprIr::NullTest {
        is_not_null: true,
        arg: va,
    });
    let eq_b1 = g.push_expr(GsetExprIr::StrictCall(vec![vb]));
    let eq_b2 = g.push_expr(GsetExprIr::StrictCall(vec![vb]));
    let or_b = g.push_expr(GsetExprIr::BoolOp {
        op: GsetBoolOp::Or,
        args: vec![eq_b1, eq_b2],
    });
    let and_q = g.push_expr(GsetExprIr::BoolOp {
        op: GsetBoolOp::And,
        args: vec![not_null_a, or_b],
    });
    let rtr = g.push_join_node(GsetJoinNode::RangeTblRef { rti: 1 });
    let from = g.push_join_node(GsetJoinNode::From {
        children: vec![rtr],
        qual: Some(and_q),
    });

    let cte_qid = g.push_query(GsetQueryIr {
        is_select: true,
        prune_eligible: true,
        n_rtes: 1,
        targets: vec![
            GsetTargetIr {
                resno: 1,
                group_ref: 1,
                ..GsetTargetIr::default()
            },
            GsetTargetIr {
                resno: 2,
                group_ref: 2,
                ..GsetTargetIr::default()
            },
        ],
        expanded_sets: vec![vec![1, 2], vec![1], vec![2], vec![]],
        group_clause_refs: vec![1, 2],
        ..GsetQueryIr::default()
    });
    let root_qid = g.push_query(GsetQueryIr {
        is_select: true,
        quals_safe: true,
        n_rtes: 1,
        jointree_root: Some(from),
        rtes: vec![GsetRteIr {
            rti: 1,
            has_security_quals: false,
            kind: GsetRteKind::Cte {
                name: "c".to_owned(),
                levelsup: 0,
                self_reference: false,
            },
        }],
        ctes: vec![GsetCteIr {
            name: "c".to_owned(),
            recursive: false,
            refcount: 1,
            body_query_id: Some(cte_qid),
        }],
        ..GsetQueryIr::default()
    });

    let acts = g.solve(root_qid);
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].query_id, cte_qid);
    assert_eq!(acts[0].kept_set_indices, vec![0]);

    // UNION ALL passthrough propagates parent demand down to each arm.
    let mut g2 = GsetPruneGraph::default();
    let v1 = g2.push_expr(GsetExprIr::Var { rti: 1, attno: 1 });
    let nn1 = g2.push_expr(GsetExprIr::NullTest {
        is_not_null: true,
        arg: v1,
    });
    let rtr1 = g2.push_join_node(GsetJoinNode::RangeTblRef { rti: 1 });
    let from1 = g2.push_join_node(GsetJoinNode::From {
        children: vec![rtr1],
        qual: Some(nn1),
    });
    let s1 = g2.push_setop_node(GsetSetOpNode::RangeTblRef { rti: 1 });
    let s2 = g2.push_setop_node(GsetSetOpNode::RangeTblRef { rti: 2 });
    let su = g2.push_setop_node(GsetSetOpNode::SetOp {
        is_union_all: true,
        larg: s1,
        rarg: s2,
    });
    let arm_qid = g2.push_query(GsetQueryIr {
        is_select: true,
        prune_eligible: true,
        n_rtes: 1,
        targets: vec![
            GsetTargetIr {
                resno: 1,
                group_ref: 1,
                ..GsetTargetIr::default()
            },
            GsetTargetIr {
                resno: 2,
                group_ref: 2,
                ..GsetTargetIr::default()
            },
        ],
        expanded_sets: vec![vec![1, 2], vec![2]],
        group_clause_refs: vec![1, 2],
        ..GsetQueryIr::default()
    });
    let union_qid = g2.push_query(GsetQueryIr {
        is_select: true,
        has_setops: true,
        union_all_passthrough_ok: true,
        n_rtes: 2,
        setop_root: Some(su),
        rtes: vec![GsetRteIr {
            rti: 1,
            has_security_quals: false,
            kind: GsetRteKind::Subquery { query_id: arm_qid },
        }],
        ..GsetQueryIr::default()
    });
    let outer_qid = g2.push_query(GsetQueryIr {
        is_select: true,
        quals_safe: true,
        n_rtes: 1,
        jointree_root: Some(from1),
        rtes: vec![GsetRteIr {
            rti: 1,
            has_security_quals: false,
            kind: GsetRteKind::Subquery {
                query_id: union_qid,
            },
        }],
        ..GsetQueryIr::default()
    });
    let acts2 = g2.solve(outer_qid);
    assert_eq!(acts2.len(), 1);
    assert_eq!(acts2[0].query_id, arm_qid);
    assert_eq!(acts2[0].kept_set_indices, vec![0]);

    // Left join preserves left side: ON clause on LEFT JOIN must NOT demand left side.
    let mut g3 = GsetPruneGraph::default();
    let vl = g3.push_expr(GsetExprIr::Var { rti: 1, attno: 1 });
    let on_eq = g3.push_expr(GsetExprIr::StrictCall(vec![vl]));
    let rl = g3.push_join_node(GsetJoinNode::RangeTblRef { rti: 1 });
    let rr = g3.push_join_node(GsetJoinNode::RangeTblRef { rti: 2 });
    let lj = g3.push_join_node(GsetJoinNode::Join {
        kind: GsetJoinKind::Left,
        larg: rl,
        rarg: rr,
        qual: Some(on_eq),
    });
    let f3 = g3.push_join_node(GsetJoinNode::From {
        children: vec![lj],
        qual: None,
    });
    let sub3 = g3.push_query(GsetQueryIr {
        is_select: true,
        prune_eligible: true,
        n_rtes: 1,
        targets: vec![GsetTargetIr {
            resno: 1,
            group_ref: 1,
            ..GsetTargetIr::default()
        }],
        expanded_sets: vec![vec![1], vec![]],
        group_clause_refs: vec![1],
        ..GsetQueryIr::default()
    });
    let top3 = g3.push_query(GsetQueryIr {
        is_select: true,
        quals_safe: true,
        n_rtes: 2,
        jointree_root: Some(f3),
        rtes: vec![GsetRteIr {
            rti: 1,
            has_security_quals: false,
            kind: GsetRteKind::Subquery { query_id: sub3 },
        }],
        ..GsetQueryIr::default()
    });
    assert!(g3.solve(top3).is_empty());
}

#[test]
fn cte_hoist_rules_transitive_unnullable_and_barrier_reachability() {
    assert!(is_hoistable_cte_ref(0, false, 0, 0));
    assert!(!is_hoistable_cte_ref(1, false, 0, 1));
    assert!(is_hoistable_cte_ref(2, false, 0, 1));
    assert!(!is_hoistable_cte_ref(2, false, 0, 2));
    assert!(is_hoistable_cte_ref(3, false, 0, 0));

    assert!(cte_needs_materialization(
        CTE_MAT_HAS_QUERY | CTE_MAT_HAS_LIMIT,
        &[],
        false
    ));
    assert!(!cte_needs_materialization(
        CTE_MAT_HAS_QUERY | CTE_MAT_CORR_AGG_SUBLINK,
        &[],
        false
    ));
    assert!(cte_needs_materialization(
        CTE_MAT_HAS_QUERY,
        &[CTE_MAT_HAS_QUERY | CTE_MAT_IS_INLINED | CTE_MAT_CORR_AGG_SUBLINK],
        true
    ));

    let base_hoist = HOIST_IS_ANY_SUBLINK
        | HOIST_IS_SELECT
        | HOIST_NO_ROWMARKS
        | HOIST_NO_MOD_CTE
        | HOIST_NO_CTES
        | HOIST_NON_VOLATILE
        | HOIST_NO_OUTER_REF;
    assert!(!cte_sublink_hoistable(base_hoist, false));
    assert!(cte_sublink_hoistable(base_hoist, true));
    assert!(cte_sublink_hoistable(
        base_hoist | HOIST_HAS_AGG_OR_WIN,
        false
    ));
    assert_eq!(alloc_next_hoisted_id(&[1, 2, 4], 0), 3);
    assert_eq!(alloc_next_hoisted_id(&[1, 2, 4], 3), 5);

    // Transitive unnullable forwarder CTE chain: body -> mid (forwarder) -> leaf (raising WHERE).
    let sg = CteSafeQueryGraph {
        body_has_aggs_or_group: false,
        body_refs: vec![CteUnnullableRef {
            name: "mid".to_owned(),
            levelsup: 1,
        }],
        deps: vec![
            SafeQueryDep {
                name: "leaf".to_owned(),
                owner_dist: 0,
                already_safe: false,
                may_raise: true,
                is_inlined: true,
                has_query: true,
                is_plain_select: true,
                is_plain_forwarder: false,
                has_aggs_or_group: false,
                non_where_raises: false,
                where_raises: true,
                unnullable_refs: Vec::new(),
            },
            SafeQueryDep {
                name: "mid".to_owned(),
                owner_dist: 0,
                already_safe: true,
                may_raise: false,
                is_inlined: true,
                has_query: true,
                is_plain_select: true,
                is_plain_forwarder: true,
                has_aggs_or_group: false,
                non_where_raises: false,
                where_raises: false,
                unnullable_refs: vec![CteUnnullableRef {
                    name: "leaf".to_owned(),
                    levelsup: 1,
                }],
            },
        ],
    };
    assert!(sg.body_reads_dep_unnullable(0));
    let plan = sg.solve(true);
    assert!(plan.ok);
    assert!(plan.force_where_raises);
    assert_eq!(plan.accepted_dep_indices, vec![0]);

    // Unconditional barrier chain resolution: 10 (uncond) -> 20 -> 30, group needs {30}.
    let barriers =
        resolve_uncond_reach_ctes(&[10], &[20, 30], &[0, 1, 2], &[10, 20], &[0, 1], &[30])
            .expect("chain must resolve");
    assert_eq!(barriers, vec![30, 20, 10]);
    assert!(resolve_uncond_reach_ctes(&[10], &[], &[0], &[], &[0, 1], &[99]).is_none());

    // Deferred fence tag/hit round-trip.
    let loc = deferred_fence_tag_loc(3);
    assert_eq!(loc, DEFERRED_LOC_BASE - 3);
    assert_eq!(deferred_fence_hit_index(loc, 5, true, true), Some(3));
    assert_eq!(deferred_fence_hit_index(loc, 3, true, true), None);
    assert_eq!(deferred_fence_hit_index(loc, 5, false, true), None);
}

#[test]
fn union_collapse_partition_branches_ranges_guarded_and_merge() {
    assert_eq!(range_type_for_type(OID_DATE), OID_DATERANGE);
    assert_eq!(range_type_for_type(OID_INT4), OID_INT4RANGE);
    assert_eq!(range_type_for_type(OID_INT8), OID_INT8RANGE);
    assert_eq!(range_type_for_type(OID_TIMESTAMP), OID_TSRANGE);
    assert_eq!(range_type_for_type(TIMESTAMPTZOID), OID_TSTZRANGE);
    assert_eq!(range_type_for_type(25), 0);

    // Discrete range emptiness: (5, 6) in int4 is empty, [5, 6) is non-empty, (5, 6] is non-empty.
    assert!(const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type: OID_INT4,
        has_lo: true,
        lo_inc: false,
        lo_val: 5,
        has_hi: true,
        hi_inc: false,
        hi_val: 6,
        cmp_result: 0
    }));
    assert!(!const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type: OID_INT4,
        has_lo: true,
        lo_inc: true,
        lo_val: 5,
        has_hi: true,
        hi_inc: false,
        hi_val: 6,
        cmp_result: 0
    }));
    assert!(const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type: OID_INT8,
        has_lo: true,
        lo_inc: true,
        lo_val: i64::MAX,
        has_hi: true,
        hi_inc: false,
        hi_val: i64::MAX,
        cmp_result: 0
    }));
    assert!(const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type: OID_TIMESTAMP,
        has_lo: true,
        lo_inc: true,
        lo_val: 0,
        has_hi: true,
        hi_inc: false,
        hi_val: 0,
        cmp_result: 0
    }));
    assert!(!const_range_is_empty(ConstRangeIsEmptyArgs {
        key_type: OID_TIMESTAMP,
        has_lo: true,
        lo_inc: true,
        lo_val: 0,
        has_hi: true,
        hi_inc: true,
        hi_val: 0,
        cmp_result: 0
    }));

    let (common, resids) = partition_common_quals(&[vec![1, 2, 3], vec![2, 4, 1]]);
    assert_eq!(common, vec![1, 2]);
    assert_eq!(resids, vec![vec![2], vec![1]]);

    let eq_q = BranchQualInput {
        is_valid_op: true,
        key_ok: true,
        is_range_contained: false,
        rhs_kind: 1,
        rhs_type: OID_INT4,
        btree_strat: BT_EQ,
        eq_op_match: true,
    };
    let b0 = parse_arm_branch(&[eq_q], OID_INT4, OID_INT4RANGE).expect("eq branch");
    assert!(b0.is_eq);
    assert_eq!(
        select_collapse_mode(&[b0, b0], true, true, true, true, true),
        CollapseMode::AllEq
    );

    let lo_p = BranchQualInput {
        is_valid_op: true,
        key_ok: true,
        is_range_contained: false,
        rhs_kind: 2,
        rhs_type: OID_DATE,
        btree_strat: BT_GE,
        eq_op_match: false,
    };
    let hi_p = BranchQualInput {
        btree_strat: BT_LT,
        ..lo_p
    };
    let bp = parse_arm_branch(&[lo_p, hi_p], OID_DATE, OID_DATERANGE).expect("bound branch");
    assert_eq!(
        select_collapse_mode(&[bp, bp], true, true, true, true, true),
        CollapseMode::ParamUniformBounds {
            lo_inc: true,
            hi_inc: false
        }
    );
    let hi_le = BranchQualInput {
        btree_strat: BT_LE,
        ..lo_p
    };
    let bp2 = parse_arm_branch(&[lo_p, hi_le], OID_DATE, OID_DATERANGE).expect("bound branch 2");
    assert_eq!(
        select_collapse_mode(&[bp, bp2], true, true, true, true, true),
        CollapseMode::Reject
    );
    let _ = BT_GT;

    let gp = plan_guarded_quals(
        &[
            CommonQualFlags {
                may_raise: false,
                is_fact_plain_or_nulltest: true,
                ..CommonQualFlags::default()
            },
            CommonQualFlags {
                may_raise: true,
                has_fact_rel: true,
                raises_at_join_ok: true,
                ..CommonQualFlags::default()
            },
        ],
        false,
    );
    assert!(gp.ok && gp.has_raising && gp.raising_idx == 1 && gp.guard_indices == vec![0]);
    assert_eq!(eval_raising_filter_safe(false, false, false), (true, false));
    assert_eq!(eval_raising_filter_safe(true, false, true), (true, true));
    assert_eq!(eval_raising_filter_safe(true, false, false), (false, false));

    let same_arm = MergeArmColFlags {
        type_ok: true,
        eq_to_arm0: true,
        ..MergeArmColFlags::default()
    };
    assert_eq!(
        plan_merge_column(&[same_arm, same_arm], true, true, false, false),
        MergeColStrategy::CaseWhenGuardExpr0
    );
    assert_eq!(
        plan_merge_column(&[same_arm, same_arm], true, false, false, false),
        MergeColStrategy::KeepExpr0
    );

    // qual_raises_last: [false, true] is safe; [true, false] is unsafe.
    assert!(!union_scan_is_unsafe(
        true,
        false,
        true,
        true,
        false,
        &[false, true]
    ));
    assert!(union_scan_is_unsafe(
        true,
        false,
        true,
        true,
        false,
        &[true, false]
    ));
    assert!(!union_scan_is_unsafe(
        true,
        true,
        true,
        false,
        false,
        &[true, false]
    ));
}

#[test]
fn flat_rewrite_and_cte_read_eval_decisions() {
    assert_eq!(
        classify_agg_empty("sum", true, 0, true, false),
        AggEmptyKind::NullOnEmpty
    );
    assert_eq!(
        classify_agg_empty("count", true, 0, true, false),
        AggEmptyKind::CountZero
    );
    assert_eq!(
        classify_agg_empty("sum", false, 0, true, false),
        AggEmptyKind::Other
    );

    let ke = KeyEqInput {
        is_op_2args: true,
        l_is_var: true,
        r_is_var: true,
        l_levelsup: 0,
        l_varno: 1,
        l_attno: 2,
        l_collid: 0,
        r_levelsup: 1,
        r_varno: 1,
        r_attno: 3,
        r_collid: 0,
        opno: 416,
        inputcollid: 0,
        op_strict: true,
        l_type: OID_INT4,
        r_type: OID_INT8,
        lt_opr_valid: true,
        eq_opr: 96,
        cross_eq_opr: 416,
    };
    assert_eq!(check_key_equality(&ke), Some(true));
    assert!(is_topk_tie_type(INT2OID) && is_topk_tie_type(OID_INT4) && is_topk_tie_type(OID_INT8));
    assert!(!is_topk_tie_type(25));
    assert!(is_one_table_query(PG_Q_SELECT, 1, true, true, false, false));
    assert!(is_flat_level(PG_Q_SELECT, true));
    assert!(decor_level_eligible(PG_Q_SELECT | PG_Q_HAS_SUBLINKS, true));
    assert!(decor_from_eligible(PG_Q_SELECT, true));
    assert_eq!(
        classify_subselect(ClassifySubselectArgs {
            is_expr_sublink: true,
            is_exists_sublink: false,
            topk_limit_1: false,
            n_nonjunk_tlist: 1,
            topk_ties_ok: false,
            one_table: true,
            has_group_clause: false,
            has_aggs: true,
            n_tlist: 1,
            split_ties_ok: true,
            unique_lookup_ok: false,
            tlist_may_raise: false,
            null_on_empty_tlist: false,
            count_on_empty_tlist: true
        }),
        SubselectDecorKind::CountZeroAgg
    );
    assert_eq!(choose_lateral_wrap(true, true), LateralWrapKind::Coalesce);
    assert_eq!(
        choose_lateral_wrap(true, false),
        LateralWrapKind::CaseIsNull
    );
    assert_eq!(choose_lateral_wrap(false, true), LateralWrapKind::None);

    // cte_read_eval OIDs & policies.
    assert!(is_float_arith_oid(218) && !is_float_arith_oid(9999));
    assert!(is_float_sum_avg_agg_oid(2111) && !is_float_sum_avg_agg_oid(2108));
    assert!(
        is_jsonb_srf_oid(3491, false) && is_jsonb_srf_oid(1, true) && !is_jsonb_srf_oid(1, false)
    );
    assert!(float_agg_ok(true, false, false, 2105, true));
    assert!(cte_inlined_ok(
        PG_CTE_MAT_DEFAULT,
        1,
        false,
        false,
        false,
        false
    ));
    assert!(!cte_inlined_ok(
        PG_CTE_MAT_DEFAULT,
        2,
        false,
        false,
        false,
        false
    ));
    assert!(cte_inlined_ok(
        PG_CTE_MAT_NEVER,
        2,
        false,
        false,
        false,
        false
    ));
    assert!(!cte_inlined_ok(
        PG_CTE_MAT_ALWAYS,
        1,
        false,
        false,
        false,
        false
    ));
    assert!(!cte_body_filters(PG_Q_SELECT, true, false, true, true));
    assert!(cte_body_filters(
        PG_Q_SELECT | PG_Q_HAS_LIMIT,
        true,
        false,
        true,
        true
    ));
    assert!(lat_fence_needed(
        PG_Q_SELECT | PG_Q_HAS_HAVING,
        false,
        true,
        true,
        true
    ));
    assert!(is_passthrough_wrapper(PG_Q_SELECT, true, false, true));
    assert!(query_keeps_rows(QueryKeepsRowsArgs {
        q_flags: PG_Q_SELECT,
        grouped_bounds_ok: true,
        has_jointree: true,
        jt_has_quals: false,
        jt_from_len: 1,
        jt_first_is_rtr: true,
        having_folded_ok: true,
        having_has_non_agg_clause: false
    }));
    assert!(postagg_mat_dep_eligible(
        PG_Q_SELECT | PG_Q_HAS_AGGS,
        false,
        true
    ));
    assert!(quiet_own_raises_eligible(PG_Q_SELECT, true));
    assert!(eval_exact_reader_update(1, true, true, false).set_owner);
    assert!(eval_exact_reader_update(2, true, false, false).set_mixed);

    let vnos: BTreeSet<u32> = [2].into_iter().collect();
    let reach: BTreeSet<u32> = [1, 2].into_iter().collect();
    let jsonb: BTreeSet<u32> = [2].into_iter().collect();
    assert_eq!(
        eval_expr_refs_rtis(&vnos, &reach, &jsonb, false, false),
        (true, true)
    );
    let outcome = eval_tlist_raising(
        &[TlistRaiseEntry {
            expr_may_raise: true,
            raw_has_preagg_raise: true,
            refs_reach: true,
            only_jsonb_ok: true,
            ..TlistRaiseEntry::default()
        }],
        false,
        true,
        false,
        true,
        true,
    );
    assert_eq!(
        outcome,
        TlistRaiseOutcome {
            ok: true,
            need_fence: true,
            only_jsonb: true,
        }
    );
    let _ = PG_Q_HAS_GROUP_CLAUSE;
}
