#![forbid(unsafe_code)]

use sift_f2_preagg::contrib_tree::{
    ContribChild, ContribKeyBound, ContribNodeStrategy, SIFT_PSTREAM_MERGE_ONLY,
    SerializeContribSecArgs, contrib_children_hash, contrib_node_within_budget,
    decode_contrib_children, plan_contrib_level_buckets, plan_contrib_node_diff,
    prev_node_matches_bucket, record_mergeable, serialize_contrib_sec,
};
use sift_f2_preagg::image::{PreaggImageSet, dict_find_sorted, strip_pg_varlena};
use sift_f2_preagg::wire::SIFT_PREAGG_MAX_MEAS;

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
    let raw = serialize_contrib_sec(SerializeContribSecArgs {
        level: 1,
        logical_id: 999,
        derived_gen: 500,
        block_ref: u32::MAX,
        nbytes: 0,
        ncubes: 1,
        nmeasures: 1,
        cube_mask: 1,
        stream_caps: 1,
        meas_caps: &[0u32; SIFT_PREAGG_MAX_MEAS],
        key_lo: &ContribKeyBound::default(),
        key_hi: &ContribKeyBound::default(),
        children: &ch,
    });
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
