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
use sift_agg_two::plan::two_ext_preserves_any_dim;
use sift_agg_two::plan::two_gen_avail_mem;
use sift_agg_two::plan::two_gen_fits_generic_keys;
use sift_agg_two::plan::two_gen_unkeyed_fits;
use sift_agg_two::plan::two_guard_blocks_dim;
use sift_agg_two::plan::two_map_inner_elem_agg;
use sift_agg_two::plan::two_mapping_entity_dim;
use sift_agg_two::plan::{TwoCoversAllArgs, two_covers_all};
use sift_agg_two::plan::{TwoExplainHasNonzeroArgs, two_explain_has_nonzero};
use sift_agg_two::plan::{TwoInnerSpecHeaderOkArgs, two_inner_spec_header_ok};
use sift_agg_two::plan::{TwoPlanHeaderOkArgs, two_plan_header_ok};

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

    assert!(!two_explain_has_nonzero(TwoExplainHasNonzeroArgs {
        grans_scanned: 0,
        grans_pruned_zone: 0,
        grans_pruned_skip: 0,
        grans_pruned_search: 0,
        grans_pruned_dict: 0,
        grans_pruned_router: 0,
        grans_preagg: 0,
        spill_count: 0,
        peak_mem_bytes: 0,
        budget_mem_bytes: 0
    }));
    assert!(two_explain_has_nonzero(TwoExplainHasNonzeroArgs {
        grans_scanned: 0,
        grans_pruned_zone: 0,
        grans_pruned_skip: 0,
        grans_pruned_search: 0,
        grans_pruned_dict: 0,
        grans_pruned_router: 0,
        grans_preagg: 1,
        spill_count: 0,
        peak_mem_bytes: 0,
        budget_mem_bytes: 0
    }));

    assert!(two_inner_spec_header_ok(TwoInnerSpecHeaderOkArgs {
        allow_ext: true,
        allow_month: true,
        allow_vqual: true,
        nfilters: 1,
        nbins: 1,
        nfuncs: 0,
        nderive: 2,
        nsets: 0,
        has_text_queries: false,
        has_jsonqual: false,
        has_vqual: true,
        has_genref: false,
        constant_groups: false,
        lock_k: 0,
        rows: false,
        affine: false,
        tid_range: false,
        has_indexqual: false
    }));
    assert!(!two_inner_spec_header_ok(TwoInnerSpecHeaderOkArgs {
        allow_ext: false,
        allow_month: false,
        allow_vqual: false,
        nfilters: 1,
        nbins: 0,
        nfuncs: 0,
        nderive: 0,
        nsets: 0,
        has_text_queries: false,
        has_jsonqual: false,
        has_vqual: false,
        has_genref: false,
        constant_groups: false,
        lock_k: 0,
        rows: false,
        affine: false,
        tid_range: false,
        has_indexqual: false
    }));
    assert!(two_plan_header_ok(TwoPlanHeaderOkArgs {
        allow_ext: true,
        outer_naggs: 4,
        outer_nkeys: 2,
        inner_nkeys: 3,
        outer_nfilters: 0,
        outer_nbins: 0,
        outer_nfuncs: 1,
        outer_nsets: 2,
        outer_nderive: 0,
        outer_constant_groups: false,
        outer_lock_k: 0
    }));
    assert!(!two_plan_header_ok(TwoPlanHeaderOkArgs {
        allow_ext: false,
        outer_naggs: 4,
        outer_nkeys: 2,
        inner_nkeys: 3,
        outer_nfilters: 0,
        outer_nbins: 0,
        outer_nfuncs: 1,
        outer_nsets: 0,
        outer_nderive: 0,
        outer_constant_groups: false,
        outer_lock_k: 0
    }));
    assert_eq!(two_map_inner_elem_agg(3, 701, 3, 3, 2, 5), (4, 5));
    assert_eq!(two_map_inner_elem_agg(2, 20, 2, 1, 2, 1), (9, 1));
    assert_eq!(two_map_inner_elem_agg(2, 23, 1, 1, 2, 1), (0, 0));
    assert!(two_covers_all(TwoCoversAllArgs {
        inner_elem: 0b11,
        common_elem: 0b11,
        inner_rdim: 0b1,
        common_rdim: 0b1,
        inner_month: true,
        common_month: true,
        multi_in_collapses: false,
        outer_nsets: 0,
        lookup_group_pay: &[0b1],
        outer_lookup_pay: &[0b11]
    }));
    assert!(!two_covers_all(TwoCoversAllArgs {
        inner_elem: 0b11,
        common_elem: 0b01,
        inner_rdim: 0,
        common_rdim: 0,
        inner_month: false,
        common_month: false,
        multi_in_collapses: false,
        outer_nsets: 0,
        lookup_group_pay: &[],
        outer_lookup_pay: &[]
    }));
}
