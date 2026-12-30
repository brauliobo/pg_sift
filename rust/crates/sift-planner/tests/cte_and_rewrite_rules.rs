use sift_planner::{
    ArithBound, RewriteApplyRoleArgs, advice_trunc_unit, agg_members_again, arith_const_bound, arith_div,
    const_key_all_sets_have, const_key_same_set_presence, cte_alt_agg_ok, cte_alt_order_ok, cte_lateral_beats,
    cut_decode, cut_encode, fuse_finalize_spans, fuse_narrow_bound, hybrid_par_scale, hybrid_par_shape_ok,
    int_width_max_abs, path_cost_at_k, rewrite_apply_role, rewrite_pass_at, semi_rel_too_small, truth_apply_op,
    truth_passes_mask,
};

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn a_quotient_of_constants_is_bounded() {
    let bound = |v| arith_const_bound(v).unwrap_or(ArithBound { max_abs: f64::NAN, min_nz: 0.0, nonzero: false });
    let quotient = arith_div(bound(100.0), bound(4.0), true);
    assert!(quotient.is_some_and(|q| near(q.max_abs, 25.0)));
    assert!(near(int_width_max_abs(32), 2_147_483_648.0));
}

#[test]
fn cte_alternatives_follow_order_and_cost() {
    assert_eq!(advice_trunc_unit(-3), Some("quarter"));
    assert!(cte_alt_order_ok(false, false, false, 0, false, false));
    assert!(cte_alt_agg_ok(true, true, false, false, false, false));
    assert!(cte_lateral_beats(true, 0, 0, 50.0, 10.0, 100.0, 1.01));
    assert!(!cte_lateral_beats(true, 0, 0, 95.0, 10.0, 100.0, 1.01));
    assert!(agg_members_again(true, true, true, false, false, true, true));
    assert!(semi_rel_too_small(false, 1.0, 50.0));
}

#[test]
fn a_negated_truth_table_passes_only_false() {
    let mut truth = [0, 1, 2];
    truth_apply_op(true, 0, &mut truth);
    assert_eq!(truth_passes_mask(truth), 1 << 1);
}

#[test]
fn rewrite_passes_end_after_the_last_one_and_set_their_role() {
    assert!(rewrite_pass_at(0).is_some() && rewrite_pass_at(22).is_some() && rewrite_pass_at(23).is_none());
    let (mut rows, mut priced, mut keyed, mut scoped, mut left_partials) = (false, false, false, false, false);
    rewrite_apply_role(RewriteApplyRoleArgs {
        pass_id: 12,
        role: 1,
        scope_keys: 0,
        rows: &mut rows,
        priced: &mut priced,
        keyed: &mut keyed,
        scoped: &mut scoped,
        left_partials: &mut left_partials,
    });
    assert!(priced && left_partials && !rows && !keyed);
}

#[test]
fn a_cut_survives_its_encoding() {
    for (kind, count) in [(0, 0), (1, 5), (1, 0)] {
        assert_eq!(cut_decode(cut_encode(kind, count)), (kind, count));
    }
}

#[test]
fn hybrid_workers_share_rows_and_cost() {
    assert!(hybrid_par_shape_ok(true, true, true, false, true, true));
    assert!(near(hybrid_par_scale(2, true, 240.0, 2400.0).2, 100.0));
    assert!(near(path_cost_at_k(10.0, 110.0, 100.0, 25.0), 35.0));
}

#[test]
fn fused_bounds_narrow_to_one_span() {
    let (mut lo, mut hi) = (i64::MIN, i64::MAX);
    assert!(fuse_narrow_bound(4, 10, &mut lo, &mut hi) && fuse_narrow_bound(1, 20, &mut lo, &mut hi));
    let (mut spans_lo, mut spans_hi) = ([0; 4], [0; 4]);
    let spans = fuse_finalize_spans(false, lo, hi, &mut spans_lo, &mut spans_hi, 0);
    assert_eq!((spans, spans_lo[0], spans_hi[0]), (1, 10, 20));
}

#[test]
fn constant_keys_are_compared_across_grouping_sets() {
    let masks = [0b11, 0b01];
    assert!(const_key_all_sets_have(&masks, 0) && !const_key_all_sets_have(&masks, 1));
    assert!(!const_key_same_set_presence(&masks, 0, 1));
}
