use sift_plan_ir::{
    StepRunsGroupArgs, agg_kind_from_catalog_name, agg_kind_takes, arm_cost_within_fuzz, bin_step_gcd,
    calendar_values_count, json_float_to_int, plan_arm_from_name, refusal_cat_name, step_runs_group, step_unit_lookup,
    text_qual_op_classify, tid_column_first, tid_narrow,
};

#[test]
fn names_of_arms_and_refusals_are_stable() {
    assert_eq!(refusal_cat_name(2), "budget");
    assert_eq!(plan_arm_from_name("topn"), 2);
    assert!(arm_cost_within_fuzz(100.0, 100.5));
    assert!(agg_kind_takes(2, 2, false, false, false, false, false));
}

#[test]
fn row_address_bounds_narrow_from_both_sides() {
    assert_eq!(tid_column_first(2, false), 4);
    let (mut lo, mut hi) = (0, u64::MAX);
    tid_narrow(5, 100, &mut lo, &mut hi);
    tid_narrow(2, 200, &mut lo, &mut hi);
    assert_eq!((lo, hi), (100, 200));
}

#[test]
fn calendar_steps_count_their_values() {
    let month = step_unit_lookup(true, "month");
    assert!(month.is_some_and(|unit| {
        let values = calendar_values_count(86_400_000_000.0 * 400.0, unit.len, unit.cycle, 1);
        unit.cycle == 12 && (values - 12.0).abs() < 1e-9
    }));
    assert_eq!(bin_step_gcd(0, 0, 60_000_000, 30_000_000), 30_000_000);
}

#[test]
fn rows_of_one_step_share_a_head() {
    let mut head_of = [0; 4];
    let heads = step_runs_group(StepRunsGroupArgs {
        n_raw: 4,
        us: 1_000_000,
        data: &[0, 500_000, 1_000_000, 1_500_000],
        valid: None,
        in_mask: &[0b1111],
        offsets: None,
        heads_mask: &mut [0],
        head_of: &mut head_of,
    });
    assert_eq!((heads, head_of), (2, [0, 0, 2, 2]));
}

#[test]
fn whole_json_numbers_convert_to_integers() {
    assert_eq!(json_float_to_int(32, 42.0), (0, 42));
}

#[test]
fn catalog_names_select_aggregates_and_pattern_operators() {
    assert_eq!(agg_kind_from_catalog_name("count", true, false), Some(0));
    assert_eq!(agg_kind_from_catalog_name("mode", false, false), None);
    assert_eq!((text_qual_op_classify("!~~"), text_qual_op_classify("+")), (4, 0));
}
