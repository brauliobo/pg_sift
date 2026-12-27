//! Unit tests for `sift_agg_two::plan_helpers`.

use sift_agg_two::plan::TwoGenKeyMeta;
use sift_agg_two::plan::star_keeps_fact;
use sift_agg_two::plan::two_arm_raw_cost;
use sift_agg_two::plan::two_arm_scope_cost;
use sift_agg_two::plan::two_arm_stored_blend;
use sift_agg_two::plan::two_arm_stored_fallback_cost;
use sift_agg_two::plan::two_bin_op_of_name;
use sift_agg_two::plan::two_common_key_mask;
use sift_agg_two::plan::two_const_bitwise_ok;
use sift_agg_two::plan::two_covers_all;
use sift_agg_two::plan::two_explain_has_nonzero;
use sift_agg_two::plan::two_ext_preserves_any_dim;
use sift_agg_two::plan::two_gen_avail_mem;
use sift_agg_two::plan::two_gen_fits_generic_keys;
use sift_agg_two::plan::two_gen_unkeyed_fits;
use sift_agg_two::plan::two_guard_blocks_dim;
use sift_agg_two::plan::two_inner_spec_header_ok;
use sift_agg_two::plan::two_map_inner_elem_agg;
use sift_agg_two::plan::two_mapping_entity_dim;
use sift_agg_two::plan::two_plan_header_ok;

#[test]
fn generic_fits_and_avail_mem() {
    let avail = two_gen_avail_mem(64 << 20, 4096, true);
    assert_eq!(avail, (64u64 << 20) as f64 - 4096.0 * 1024.0);
    assert!(two_gen_unkeyed_fits(0, 1, avail));
    let keys = [
        TwoGenKeyMeta {
            is_generic: true,
            is_text: false,
            typbyval: false,
            avg_width: 32,
        },
        TwoGenKeyMeta {
            is_generic: false,
            is_text: true,
            typbyval: false,
            avg_width: 20,
        },
    ];
    assert!(two_gen_fits_generic_keys(
        1, 2, 0, 100.0, 100.0, avail, &keys
    ));
    assert!(!two_gen_fits_generic_keys(
        1, 2, 0, 100.0, 100.0, 1024.0, &keys
    ));
}

#[test]
fn masks_costs_and_bin_ops() {
    assert_eq!(two_common_key_mask(3, &[]), 0b111);
    assert_eq!(two_common_key_mask(3, &[0b111, 0b101, 0b011]), 0b001);
    assert!(two_const_bitwise_ok(23, false));
    assert!(!two_const_bitwise_ok(25, false));
    assert!(two_const_bitwise_ok(25, true));

    assert_eq!(two_arm_stored_blend(0.5, 10.0, 20.0, 4.0), 17.0);
    let (fc, cost) = two_arm_scope_cost(100.0, 0.75, 4.0, 40.0);
    assert!((fc - 25.75).abs() < 1e-9);
    assert!((cost - 13.0).abs() < 1e-9);
    assert_eq!(two_arm_stored_fallback_cost(100.0, 10.0, 1.0, 1.0), 90.0);
    assert_eq!(two_arm_raw_cost(100.0, 10.0, 1.0), 95.0);

    assert_eq!(two_bin_op_of_name(b"<", false), Some(2));
    assert_eq!(two_bin_op_of_name(b"<", true), Some(6));
    assert_eq!(two_bin_op_of_name(b"<>", true), Some(7));
    assert_eq!(two_bin_op_of_name(b"~", false), None);
}

#[test]
fn dim_helpers_and_two_cells_checks() {
    assert_eq!(two_mapping_entity_dim(0b11, &[1, 0], &[2, 0], 16, 0b100), 2);
    assert_eq!(
        two_mapping_entity_dim(0b11, &[1, 1], &[2, 3], 16, 0b1100),
        -1
    );
    assert!(two_ext_preserves_any_dim(&[1, 6]));
    assert!(!two_ext_preserves_any_dim(&[1, 2]));
    assert!(star_keeps_fact(2));
    assert!(!star_keeps_fact(1));
    assert!(two_guard_blocks_dim(&[0b0100, 0], 2));
    assert!(!two_guard_blocks_dim(&[0b0100, 0], 1));

    assert!(!two_explain_has_nonzero(0, 0, 0, 0, 0, 0, 0, 0, 0, 0));
    assert!(two_explain_has_nonzero(0, 0, 0, 0, 0, 0, 1, 0, 0, 0));

    assert!(two_inner_spec_header_ok(
        true, true, true, 1, 1, 0, 2, 0, false, false, true, false, false, 0, false, false, false,
        false
    ));
    assert!(!two_inner_spec_header_ok(
        false, false, false, 1, 0, 0, 0, 0, false, false, false, false, false, 0, false, false,
        false, false
    ));
    assert!(two_plan_header_ok(true, 4, 2, 3, 0, 0, 1, 2, 0, false, 0));
    assert!(!two_plan_header_ok(false, 4, 2, 3, 0, 0, 1, 0, 0, false, 0));
    assert_eq!(two_map_inner_elem_agg(3, 701, 3, 3, 2, 5), (4, 5));
    assert_eq!(two_map_inner_elem_agg(2, 20, 2, 1, 2, 1), (9, 1));
    assert_eq!(two_map_inner_elem_agg(2, 23, 1, 1, 2, 1), (0, 0));
    assert!(two_covers_all(
        0b11,
        0b11,
        0b1,
        0b1,
        true,
        true,
        false,
        0,
        &[0b1],
        &[0b11]
    ));
    assert!(!two_covers_all(
        0b11,
        0b01,
        0,
        0,
        false,
        false,
        false,
        0,
        &[],
        &[]
    ));
}
