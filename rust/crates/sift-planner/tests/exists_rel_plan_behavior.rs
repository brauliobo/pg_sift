//! Unit tests for `sift_planner::exists_rel_plan`.

use sift_planner::exists_rel_plan::{
    ClassifyExistsRelClauseArgs, EXISTS_REL_ACT_ADD_ON, EXISTS_REL_ACT_EQUI_A,
    EXISTS_REL_ACT_EQUI_B, EXISTS_REL_ACT_PUSH_BASE, EXISTS_REL_ACT_REJECT,
    EXISTS_REL_ACT_SKIP_LATER_DIM, ROLE_NONE, classify_exists_rel_clause, exists_rel_has_later_dim,
    exists_rel_match_or_resid, exists_rel_probe_ok, exists_rel_subquery_cost,
};

#[test]
fn exists_rel_clause_classification_and_helpers() {
    assert_eq!(
        classify_exists_rel_clause(ClassifyExistsRelClauseArgs {
            is_singleton_rel: true,
            may_raise: false,
            is_volatile: false,
            is_op_expr: false,
            nargs: 0,
            opno: 0,
            opretset: false,
            coll_det: false,
            hashjoinable: false,
            a_key_ok: false,
            b_key_ok: false,
            is_left: true,
            has_later_dim: false
        }),
        EXISTS_REL_ACT_PUSH_BASE
    );
    assert_eq!(
        classify_exists_rel_clause(ClassifyExistsRelClauseArgs {
            is_singleton_rel: false,
            may_raise: false,
            is_volatile: false,
            is_op_expr: true,
            nargs: 2,
            opno: 96,
            opretset: false,
            coll_det: true,
            hashjoinable: true,
            a_key_ok: true,
            b_key_ok: false,
            is_left: true,
            has_later_dim: false
        }),
        EXISTS_REL_ACT_EQUI_A
    );
    assert_eq!(
        classify_exists_rel_clause(ClassifyExistsRelClauseArgs {
            is_singleton_rel: false,
            may_raise: false,
            is_volatile: false,
            is_op_expr: true,
            nargs: 2,
            opno: 96,
            opretset: false,
            coll_det: true,
            hashjoinable: true,
            a_key_ok: false,
            b_key_ok: true,
            is_left: true,
            has_later_dim: false
        }),
        EXISTS_REL_ACT_EQUI_B
    );
    // User-defined operator (>= 16384) falls back to match_or_resid
    assert_eq!(
        classify_exists_rel_clause(ClassifyExistsRelClauseArgs {
            is_singleton_rel: false,
            may_raise: false,
            is_volatile: false,
            is_op_expr: true,
            nargs: 2,
            opno: 20_000,
            opretset: false,
            coll_det: true,
            hashjoinable: true,
            a_key_ok: true,
            b_key_ok: false,
            is_left: true,
            has_later_dim: false
        }),
        EXISTS_REL_ACT_ADD_ON
    );
    assert_eq!(
        classify_exists_rel_clause(ClassifyExistsRelClauseArgs {
            is_singleton_rel: false,
            may_raise: false,
            is_volatile: false,
            is_op_expr: false,
            nargs: 0,
            opno: 0,
            opretset: false,
            coll_det: false,
            hashjoinable: false,
            a_key_ok: false,
            b_key_ok: false,
            is_left: false,
            has_later_dim: true
        }),
        EXISTS_REL_ACT_SKIP_LATER_DIM
    );
    assert_eq!(
        exists_rel_match_or_resid(true, false, true, false),
        EXISTS_REL_ACT_REJECT
    );

    assert!(exists_rel_probe_ok(96, 0, 1, true, false));
    assert!(!exists_rel_probe_ok(96, ROLE_NONE, 1, true, true));
    assert!(!exists_rel_probe_ok(96, 1, 1, true, true));
    assert!(!exists_rel_probe_ok(96, 0, 1, false, false));

    assert!(!exists_rel_has_later_dim(&[0, 1], 1));
    assert!(exists_rel_has_later_dim(&[0, 2], 1));
    assert!(exists_rel_has_later_dim(&[ROLE_NONE], 1));
    assert!((exists_rel_subquery_cost(12.5, 100.0, 0.01) - 13.5).abs() < 1e-9);
}
