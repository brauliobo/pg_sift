//! Unit tests for safe Rust cohort helpers drained into `sift-agg-two`.

use sift_agg_two::cohort::{
    ExplainRouteKey, XdimKeysMatchArgs, build_pair_elem_map, dedup_explain_routes,
    format_two_io_memory, pair_elem_mask_equal, partition_arm_cohorts, remap_coverage_masks,
    xdim_keys_match,
};

#[test]
fn xdim_key_matching_and_coverage_mask_remap() {
    assert!(xdim_keys_match(XdimKeysMatchArgs {
        x_mode: 0,
        y_mode: 0,
        x_null_safe: 0,
        y_null_safe: 0,
        keeps_fact: false,
        require_plain_attr: true,
        x_kx: &[0, 0],
        y_kx: &[0, 0],
        x_fsrc: &[0, 0],
        y_fsrc: &[0, 0],
        x_fatt: &[1, 2],
        y_fatt: &[1, 2],
        x_ftype: &[23, 20],
        y_ftype: &[23, 20]
    }));
    assert!(!xdim_keys_match(XdimKeysMatchArgs {
        x_mode: 0,
        y_mode: 0,
        x_null_safe: 0,
        y_null_safe: 0,
        keeps_fact: false,
        require_plain_attr: true,
        x_kx: &[1, 0],
        y_kx: &[0, 0],
        x_fsrc: &[0, 0],
        y_fsrc: &[0, 0],
        x_fatt: &[1, 2],
        y_fatt: &[1, 2],
        x_ftype: &[23, 20],
        y_ftype: &[23, 20]
    }));
    assert!(xdim_keys_match(XdimKeysMatchArgs {
        x_mode: 2,
        y_mode: 2,
        x_null_safe: 1,
        y_null_safe: 1,
        keeps_fact: true,
        require_plain_attr: false,
        x_kx: &[1],
        y_kx: &[0],
        x_fsrc: &[1],
        y_fsrc: &[0],
        x_fatt: &[1],
        y_fatt: &[2],
        x_ftype: &[23],
        y_ftype: &[20]
    }));

    let mut masks = [0b0101u32, 0b0001u32, 0b0000u32];
    let stream_pos = [0i32, -1, 1, -1];
    let (all_mask, partial) = remap_coverage_masks(&mut masks, &stream_pos, 2);
    assert_eq!(all_mask, 0b11);
    assert!(partial);
    assert_eq!(masks, [0b11, 0b01, 0b00]);

    let mut full_only = [0b0101u32, 0b0000u32];
    let (all_mask2, partial2) = remap_coverage_masks(&mut full_only, &stream_pos, 2);
    assert_eq!(all_mask2, 0b11);
    assert!(!partial2);
    assert_eq!(full_only, [0b11, 0b00]);
}

#[test]
fn two_explain_routes_io_mem_cohorts_and_pair_elem_map() {
    let keys = [
        ExplainRouteKey {
            eff_oid: 10,
            ord: 0,
            once: false,
            has_router: false,
            kept: 1,
            total: 2,
        },
        ExplainRouteKey {
            eff_oid: 10,
            ord: 0,
            once: false,
            has_router: false,
            kept: 1,
            total: 2,
        },
        ExplainRouteKey {
            eff_oid: 20,
            ord: 1,
            once: true,
            has_router: true,
            kept: 5,
            total: 10,
        },
    ];
    let sel = dedup_explain_routes(&keys, true, 16);
    assert_eq!(sel, vec![2, 0]);

    let s = format_two_io_memory(2 << 20, 4 << 20, 1, 1 << 20, 3);
    assert_eq!(s, "peak 2.0 MB of 4.0 MB, 1 spill (1.0 MB), 3 partitions");

    let mut cof = [0i32; 3];
    let mut csz = [0i32; 3];
    let nc = partition_arm_cohorts(
        &[0, 1, 2],
        3,
        &[true, true, true],
        false,
        -1,
        -1,
        &mut cof,
        &mut csz,
        |r, a| (r % 2) == (a % 2),
    );
    assert_eq!(nc, 2);
    assert_eq!(cof, [0, 1, 0]);
    assert_eq!(&csz[..2], &[2, 1]);

    let mut map = [-1i32; 2];
    let id = build_pair_elem_map(&[10, 20], &[20, 10], &mut map);
    assert!(!id);
    assert_eq!(map, [1, 0]);
    assert!(pair_elem_mask_equal(0b01, 0b10, &map));
    assert!(!pair_elem_mask_equal(0b01, 0b01, &map));
}
