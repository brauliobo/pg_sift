//! Unit tests for `sift-f2-derived::dir_codec`: V3/V4 directory root/branch
//! codecs, record & fence validation, dirty-range bisection, claim scheduling,
//! idle-tail relocation helpers, refresh resume cursor, and superseded retention.

use sift_f2_derived::dir_codec::{
    BatchTailMetaNeedArgs, ComputeRefreshResumeArgs, ComputeStepCapArgs, EncodeV3RootArgs,
    RawRootV3, TailExtent, V3BranchReusableArgs, batch_tail_meta_need, check_dir_record,
    check_v3_branch, claim_worker_cap, compute_refresh_resume, compute_step_cap,
    compute_tree_shape_levels, compute_unchanged_source_gens, dirty_range_bisect_mid,
    encode_v3_root, fence_compare, filter_retained_previous_gens, is_budget_hit,
    least_loaded_worker, next_tail_shrink_cut, part_hi_block, plan_split_claims, range_count_dirty,
    range_has_dirty, summarize_v3_branch, take_tail_extents, v3_branch_bsearch, v3_branch_reusable,
    validate_v3_root_fields, validate_v3_root_header, validate_v4_root, wants_v4_dir,
};
use sift_f2_derived::record::{DerivedRecord, INVALID_BLOCK_NUMBER, PartDesc};
use sift_f2_wire::caps::{
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PAYLOAD_SLICE, SiftDerivedLinkMode, SiftDerivedState,
};
use sift_f2_wire::epoch_wire::{
    DERIVED_ROOT_V3_DIAG_VERSION, DERIVED_ROOT_V3_HAS_DIAG, DERIVED_ROOT_V3_HAS_RESUME,
    DERIVED_ROOT_V3_HAS_VALIDATED, DerivedBranchEntry, SiftConnStamp, SiftDerivedEpoch,
    SiftDerivedResumeCursor, SiftDerivedWatermark,
};

#[test]
fn budget_step_cap_and_v4_selection() {
    assert_eq!(
        compute_step_cap(ComputeStepCapArgs {
            budget: 1000,
            building: true,
            has_build: false,
            budgeted: false,
            vac_cap: 500,
            step_active: true,
            step_budget: 200,
            step_spent: 50
        }),
        0
    );
    assert_eq!(
        compute_step_cap(ComputeStepCapArgs {
            budget: 1000,
            building: true,
            has_build: false,
            budgeted: true,
            vac_cap: 500,
            step_active: false,
            step_budget: 0,
            step_spent: 0
        }),
        1000
    );
    assert_eq!(
        compute_step_cap(ComputeStepCapArgs {
            budget: 1000,
            building: false,
            has_build: false,
            budgeted: true,
            vac_cap: 500,
            step_active: false,
            step_budget: 0,
            step_spent: 0
        }),
        500
    );
    assert_eq!(
        compute_step_cap(ComputeStepCapArgs {
            budget: 1000,
            building: false,
            has_build: false,
            budgeted: true,
            vac_cap: 500,
            step_active: true,
            step_budget: 200,
            step_spent: 50
        }),
        150
    );
    assert_eq!(
        compute_step_cap(ComputeStepCapArgs {
            budget: 1000,
            building: false,
            has_build: false,
            budgeted: true,
            vac_cap: 500,
            step_active: true,
            step_budget: 200,
            step_spent: 250
        }),
        1
    );

    assert!(!is_budget_hit(0, 999, false, false));
    assert!(is_budget_hit(100, 100, false, false));
    assert!(is_budget_hit(u64::MAX, 100, true, true));
    assert!(!is_budget_hit(u64::MAX, 100, true, false));

    assert!(!wants_v4_dir(false, true, 500, 500));
    assert!(wants_v4_dir(true, true, 1, 0));
    assert!(!wants_v4_dir(true, false, 254, 254));
    assert!(wants_v4_dir(true, false, 255, 0));
    assert!(wants_v4_dir(true, false, 0, 255));
}

#[test]
fn dirty_bitmap_and_balanced_bisection() {
    let bits = [0b1010_0001u64, 0b0010u64]; // granules 0, 5, 7, 65
    assert!(range_has_dirty(Some(&bits), 0, 1));
    assert!(!range_has_dirty(Some(&bits), 1, 4));
    assert!(range_has_dirty(Some(&bits), 4, 4));
    assert_eq!(range_count_dirty(Some(&bits), 0, 70), 4);
    assert_eq!(range_count_dirty(None, 10, 5), 5);
    assert!(!range_has_dirty(None, 0, 0));
    assert!(range_has_dirty(None, 0, 1));

    // Half of 4 dirty bits is 2 -> after 2nd dirty granule (index 5), mid = 6.
    assert_eq!(dirty_range_bisect_mid(Some(&bits), 0, 70, 4), 6);
    assert_eq!(dirty_range_bisect_mid(None, 10, 20, 10), 15);
}

#[test]
fn tree_shape_v3_v4_root_and_branch_validation() {
    let (cnt, off, levels, npages) = compute_tree_shape_levels(4, 4, 10).unwrap();
    assert_eq!(levels, 3);
    assert_eq!(&cnt[..3], &[10, 3, 1]);
    assert_eq!(&off[..3], &[0, 10, 13]);
    assert_eq!(npages, 14);
    assert!(compute_tree_shape_levels(0, 4, 10).is_err());

    let wm = SiftDerivedWatermark {
        version: 42,
        head: INVALID_BLOCK_NUMBER,
        count: 5,
    };
    let res = SiftDerivedResumeCursor::default();
    let stamps = [
        SiftConnStamp {
            lineage: 7,
            xmin: 100,
            reserved: 2,
        },
        SiftConnStamp::default(),
    ];
    let enc = encode_v3_root(EncodeV3RootArgs {
        validated: &wm,
        resume: &res,
        lookup_certified: true,
        certified_lookup: &stamps,
        has_dv: true,
        next_slice_id: 9,
        corr_ack_seq: 123,
        has_diag: true,
        total_slack_bytes: 4096,
        diag_flags: 1,
        diag_dirty_granules: 3,
        ext_write_allowed: true,
    });
    assert!(
        validate_v3_root_header(
            SiftDerivedLinkMode::GranuleLinks as u8,
            SiftDerivedState::Ready as u8,
            1,
            5,
            enc.flags,
        )
        .is_ok()
    );
    let dec = validate_v3_root_fields(&enc, SiftDerivedState::Ready as u8, 42, 5).unwrap();
    assert!(dec.has_diag && dec.has_dv && dec.lookup_certified);
    assert_eq!(dec.total_slack_bytes, 4096);
    assert_eq!(dec.diag_dirty_granules, 3);
    assert_eq!(dec.corr_ack_seq, 123);

    // Reject unknown flags & invalid diag version & empty resume src_gen.
    let mut bad = enc;
    bad.diag_version = DERIVED_ROOT_V3_DIAG_VERSION + 1;
    assert!(validate_v3_root_fields(&bad, SiftDerivedState::Ready as u8, 42, 5).is_err());

    let bad_resume = RawRootV3 {
        flags: DERIVED_ROOT_V3_HAS_RESUME | DERIVED_ROOT_V3_HAS_DIAG,
        diag_version: DERIVED_ROOT_V3_DIAG_VERSION,
        ..RawRootV3::default()
    };
    assert!(validate_v3_root_fields(&bad_resume, SiftDerivedState::Ready as u8, 42, 5).is_err());

    // V4 EpochTree validation.
    let wm_out = SiftDerivedWatermark {
        version: 10,
        head: 55,
        count: 300,
    };
    assert!(
        validate_v4_root(
            SiftDerivedLinkMode::GranuleLinks as u8,
            SiftDerivedState::Ready as u8,
            2,
            300,
            DERIVED_ROOT_V3_HAS_VALIDATED,
            0,
            2,
            4,
            &wm_out,
        )
        .is_ok()
    );
    assert!(
        validate_v4_root(
            SiftDerivedLinkMode::GranuleLinks as u8,
            SiftDerivedState::Ready as u8,
            2,
            300,
            DERIVED_ROOT_V3_HAS_VALIDATED,
            0,
            0, // invalid: head is valid so epoch_levels must be 1..=3
            4,
            &wm_out,
        )
        .is_err()
    );

    // Branch validation, summary, reuse, and bsearch.
    let branches = [
        DerivedBranchEntry {
            max_src_gen: 10,
            max_subkey: 3,
            child_blk: 5,
            subtree_records: 4,
        },
        DerivedBranchEntry {
            max_src_gen: 10,
            max_subkey: 7,
            child_blk: 6,
            subtree_records: 4,
        },
        DerivedBranchEntry {
            max_src_gen: 20,
            max_subkey: 1,
            child_blk: 9,
            subtree_records: 2,
        },
    ];
    assert!(check_v3_branch(&branches, true, 10).is_ok());
    assert!(check_v3_branch(&branches, true, 9).is_err());
    let sum = summarize_v3_branch(&branches, 99);
    assert_eq!(sum.max_src_gen, 20);
    assert_eq!(sum.max_subkey, 1);
    assert_eq!(sum.child_blk, 99);
    assert_eq!(sum.subtree_records, 10);

    assert_eq!(v3_branch_bsearch(&branches, 10, 0), Some(0));
    assert_eq!(v3_branch_bsearch(&branches, 10, 4), Some(1));
    assert_eq!(v3_branch_bsearch(&branches, 20, 1), Some(2));
    assert_eq!(v3_branch_bsearch(&branches, 20, 2), None);

    let pages = [5, 6, 9, 100];
    let old_blocks = [5, 6, 9, 88];
    assert!(v3_branch_reusable(V3BranchReusableArgs {
        shape_levels: 3,
        shape_fan: 3,
        shape_offset_prev: 0,
        old_v3: true,
        old_levels: 3,
        old_fan: 3,
        old_count_level: 1,
        old_count_prev: 3,
        old_offset_prev: 0,
        pages: &pages,
        old_blocks: &old_blocks,
        level: 1,
        at: 0,
        n: 3
    }));
    assert!(!v3_branch_reusable(V3BranchReusableArgs {
        shape_levels: 3,
        shape_fan: 3,
        shape_offset_prev: 0,
        old_v3: true,
        old_levels: 3,
        old_fan: 3,
        old_count_level: 1,
        old_count_prev: 3,
        old_offset_prev: 0,
        pages: &[5, 7, 9, 100],
        old_blocks: &old_blocks,
        level: 1,
        at: 0,
        n: 3
    }));
}

#[test]
fn dir_record_and_fence_validation() {
    let mut r0 = DerivedRecord::default();
    r0.link.src_gen = 100;
    r0.link.derived_gen = 200;
    r0.part = PartDesc {
        part_gen: 200,
        ngranules: 4,
        ..PartDesc::default()
    };
    r0.granule = 0;

    let mut r1 = r0;
    r1.granule = 4;
    r1.link.flags = SIFT_DERIVED_PAYLOAD_SLICE;
    r1.payload_slice = (2 << 16) | 1; // span=2, slot_off=1 within ngranules=4

    let mode = SiftDerivedLinkMode::GranuleLinks as u8;
    assert!(check_dir_record(mode, &r0, None, true, true, false));
    assert!(check_dir_record(mode, &r1, Some(&r0), true, true, false));
    // Reject slice when slices compat flag is false.
    assert!(!check_dir_record(mode, &r1, Some(&r0), true, false, false));
    // Reject non-contiguous granule without continuation.
    let mut r_gap = r1;
    r_gap.granule = 5;
    assert!(!check_dir_record(
        mode,
        &r_gap,
        Some(&r0),
        true,
        true,
        false
    ));
    assert!(check_dir_record(mode, &r_gap, Some(&r0), true, true, true));
    // Reject single-granule payload with ngranules != 1.
    let mut r_bad_single = r0;
    r_bad_single.link.flags = SIFT_DERIVED_GRANULE_PAYLOAD;
    assert!(!check_dir_record(
        mode,
        &r_bad_single,
        None,
        true,
        true,
        false
    ));

    assert_eq!(fence_compare(10, 2, 20, 5, 9, 0), -1);
    assert_eq!(fence_compare(10, 2, 20, 5, 10, 1), -1);
    assert_eq!(fence_compare(10, 2, 20, 5, 10, 2), 0);
    assert_eq!(fence_compare(10, 2, 20, 5, 20, 4), 0);
    assert_eq!(fence_compare(10, 2, 20, 5, 20, 5), 1);
}

#[test]
fn ledger_ops_compat_flags_and_epoch_leaf_codec() {
    use sift_f2_derived::ledger_ops::{
        ComputeLedgerPublishMetaArgs, SIFT_F23_DERIVED_DIR_V3, SIFT_F25_DERIVED_EPOCH_TREE,
        SIFT_ROCOMPAT_PREAGG_EXTREMA, compute_ledger_publish_meta, count_reusable_epoch_pages,
        decode_epoch_leaf_payload, encode_epoch_leaf_payload, merge_settled_epochs,
        plan_epoch_tree_layout,
    };
    use sift_f2_derived::v4::Lz4Codec;
    use sift_host::SiftError;

    struct CopyCodec;
    impl Lz4Codec for CopyCodec {
        fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
            if src.len() > dst.len() {
                return Ok(0);
            }
            dst[..src.len()].copy_from_slice(src);
            Ok(src.len())
        }
        fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
            if src.len() != dst.len() {
                return Err(SiftError::invalid("len"));
            }
            dst.copy_from_slice(src);
            Ok(())
        }
    }

    let meta = compute_ledger_publish_meta(ComputeLedgerPublishMetaArgs {
        compat_flags: 0,
        ro_compat_flags: 0,
        format_minor: 2,
        directory: true,
        v3: true,
        v4: true,
        has_diag: true,
        has_lookup_refs: true,
        has_slices: true,
        has_contrib_node: true,
        link_mode: 2,
        corr_ack_seq: 1,
        next_slice_id: 1,
        links_base_rows: true,
        scope_absorbed: true,
        f25_write_allowed: true,
        f24_write_allowed: true,
    });
    assert_ne!(meta.compat_flags & SIFT_F23_DERIVED_DIR_V3, 0);
    assert_ne!(meta.compat_flags & SIFT_F25_DERIVED_EPOCH_TREE, 0);
    assert_ne!(meta.ro_compat_flags & SIFT_ROCOMPAT_PREAGG_EXTREMA, 0);
    assert_eq!(meta.format_minor, 5);

    let eps = vec![
        SiftDerivedEpoch {
            src_gen: 1,
            dv_gen: 10,
            ndead: 0,
            part_id: 1,
            settled: 1,
        },
        SiftDerivedEpoch {
            src_gen: 2,
            dv_gen: 20,
            ndead: 3,
            part_id: 2,
            settled: 0,
        },
    ];
    let mut raw = Vec::new();
    for e in &eps {
        raw.extend_from_slice(&e.src_gen.to_le_bytes());
        raw.extend_from_slice(&e.dv_gen.to_le_bytes());
        raw.extend_from_slice(&e.ndead.to_le_bytes());
        raw.extend_from_slice(&e.part_id.to_le_bytes());
        raw.extend_from_slice(&e.settled.to_le_bytes());
    }
    let mut dst = vec![0u8; 4096];
    let (nbytes, flags) =
        encode_epoch_leaf_payload(&CopyCodec, &raw, eps.len(), false, &mut dst).unwrap();
    assert_eq!(flags, 0);
    let (dec_raw, last) =
        decode_epoch_leaf_payload(&CopyCodec, &dst[..nbytes], eps.len(), false, None).unwrap();
    assert_eq!(dec_raw, raw);
    assert_eq!(last, eps[1]);

    assert_eq!(count_reusable_epoch_pages(&eps, &eps, &[5], 4, 10), 1);
    let mut settled = eps.clone();
    settled[1].settled = 1;
    let (merged, has_dv) = merge_settled_epochs(&eps, &settled[1..]);
    assert!(has_dv);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[1].settled, 1);

    let (ends, priors) = plan_epoch_tree_layout(&CopyCodec, &eps, &raw, Some(&eps), &[2], 1, false);
    assert_eq!(ends, vec![2]);
    assert_eq!(priors, vec![0]);
}
