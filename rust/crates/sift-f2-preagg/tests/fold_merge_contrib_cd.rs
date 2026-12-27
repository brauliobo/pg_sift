#![forbid(unsafe_code)]

use sift_f2_preagg::cd_stamp::{
    CdDigest, SIFT_GSTATE_EXACT_DIGEST, SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV,
    SIFT_PREAGG_CD_MAGIC, build_cd_state_entries, cd_folded_gran_matches, cd_folded_header_check,
    decode_legacy_cd_sec, dicts_bytes_equal, sorted_u16_subset,
};
use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_PSTREAM_MERGE_ONLY,
    contrib_children_hash, contrib_node_within_budget, decode_contrib_children,
    plan_contrib_level_buckets, plan_contrib_node_diff, prev_node_matches_bucket, record_mergeable,
    serialize_contrib_sec,
};
use sift_f2_preagg::fold::{
    FoldCol, FoldCubeOpts, FoldDict, SIFT_CELL_F8, SIFT_CELL_INT, StreamFoldState, StreamFoldStep,
    fold_cube_granule,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::merge_exec::{MergeGroupsState, pack_subtracted_cells};
use sift_f2_preagg::merge_runs_exec::{
    DerivedRecMeta, LineageGranMeta, LineageSrcMeta, MergeRunHost, MergeRunPlanOpts,
    SIFT_CLNG_GRAN_EXACT, build_gran_runs,
};
use sift_f2_preagg::spec_parse::{
    build_concat_lineage_gmap, build_dict_remap, build_grouping_set_cubes, build_per_fact_rollups,
    compute_rem_want, find_missing_corr_dict_strings, parse_grouping_sets,
    synopsis_may_carry_forward,
};
use sift_f2_preagg::wire::{
    DimKind, MeasKind, PreaggCell, PreaggCubeDesc, PreaggDistRef, SIFT_PCUBE_PER_FACT,
    SIFT_PREAGG_MAX_MEAS, WireLayout,
};
use sift_host::{MemHost, SiftError};

fn simple_cube() -> PreaggCubeDesc {
    let mut cd = PreaggCubeDesc {
        ndims: 1,
        nmeasures: 2,
        ndistinct: 1,
        max_groups_per_gran: 1024,
        ..PreaggCubeDesc::default()
    };
    cd.dim_leaf[0] = 0;
    cd.dim_kind[0] = DimKind::Int64 as u8;
    cd.meas_leaf[0] = 1;
    cd.meas_kind[0] = MeasKind::Int64 as u8;
    cd.meas_leaf[1] = 2;
    cd.meas_kind[1] = MeasKind::F8 as u8;
    cd.dist_leaf[0] = 3;
    cd
}

#[test]
fn image_dict_intern_sort_and_varlena() {
    let mut imgs = PreaggImageSet::new(2, &[1]);
    assert_eq!(imgs.intern(1, b"zebra"), Some(0));
    assert_eq!(imgs.intern(1, b"apple"), Some(1));
    assert_eq!(imgs.intern(1, b"zebra"), Some(0));
    let (bytes, offs, remap) = imgs.leaves[1].as_ref().expect("leaf 1").into_sorted();
    assert_eq!(&bytes[offs[0] as usize..offs[1] as usize], b"apple");
    assert_eq!(&bytes[offs[1] as usize..offs[2] as usize], b"zebra");
    assert_eq!(remap, vec![1, 0]);
    assert_eq!(dict_find_sorted(&[b"apple", b"zebra"], b"zebra"), Some(1));
    assert_eq!(strip_pg_varlena(&[0x05, b'a', b'b'], true), b"ab");
    assert_eq!(strip_pg_varlena(&[0x00, 0, 0, 0, b'x'], true), b"x");
}

#[test]
fn contrib_tree_codec_diff_and_buckets() {
    let ch = vec![
        ContribChild {
            logical_id: 10,
            derived_gen: 100,
            src_gen_lo: 10,
            src_gen_hi: 10,
            block_ref: 5,
            stream_caps: 1,
            key_lo: ContribKeyBound::default(),
            key_hi: ContribKeyBound::default(),
        },
        ContribChild {
            logical_id: 20,
            derived_gen: 200,
            src_gen_lo: 20,
            src_gen_hi: 20,
            block_ref: 6,
            stream_caps: 1,
            key_lo: ContribKeyBound::default(),
            key_hi: ContribKeyBound::default(),
        },
    ];
    let raw = serialize_contrib_sec(
        1,
        999,
        500,
        u32::MAX,
        0,
        1,
        1,
        1,
        1,
        &[0u32; SIFT_PREAGG_MAX_MEAS],
        &ContribKeyBound::default(),
        &ContribKeyBound::default(),
        &ch,
    );
    let dec = decode_contrib_children(&raw).expect("decode");
    assert_eq!(dec, ch);
    let h = contrib_children_hash(&[(10, 100), (20, 200)]);
    assert!(prev_node_matches_bucket(
        2,
        10,
        20,
        h,
        &[(10, 100), (20, 200)],
        10,
        20
    ));
    assert!(record_mergeable(100, 0));
    assert!(!record_mergeable(100, 1 << 12));
    assert!(contrib_node_within_budget(
        1 << 24,
        4,
        &[4096; 4],
        128,
        8192
    ));

    let prior = vec![(1, 10), (2, 20), (3, 30)];
    let cur_append = vec![(1, 10), (2, 20), (3, 30), (4, 40)];
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_append, 1),
        ContribNodeStrategy::AppendMerge {
            added_indices: vec![3]
        }
    );
    let cur_patch = vec![(1, 10), (2, 21), (3, 30)];
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_patch, 1),
        ContribNodeStrategy::RetractPatch {
            retired_prior_indices: vec![1],
            added_indices: vec![1],
        }
    );
    assert_eq!(
        plan_contrib_node_diff(&prior, &cur_patch, SIFT_PSTREAM_MERGE_ONLY),
        ContribNodeStrategy::FullRebuild
    );

    let bounds: Vec<(u64, u64)> = (1..=20).map(|i| (i * 10, i * 10)).collect();
    let buckets = plan_contrib_level_buckets(&bounds, &[100, 200], false);
    assert_eq!(buckets.len(), 2);
    assert_eq!(
        (buckets[0].start, buckets[0].len, buckets[0].prev_idx),
        (0, 10, 0)
    );
    assert_eq!(
        (buckets[1].start, buckets[1].len, buckets[1].prev_idx),
        (10, 10, 1)
    );
}
