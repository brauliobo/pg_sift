//! Contribution tree nodes: section codec, change plans, level layout and column-delta states.

use sift_f2_preagg::cd_stamp::*;
use sift_f2_preagg::contrib_cd_abi_types::SiftGranuleStateC;
use sift_f2_preagg::contrib_tree::*;
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS};

fn child(id: u64, generation: u64) -> ContribChild {
    let key = |k| ContribKeyBound { dim_null_mask: 1, ndims: 2, keys: [k; SIFT_PREAGG_MAX_DIMS] };
    ContribChild {
        logical_id: id,
        derived_gen: generation,
        src_gen_lo: id * 10,
        src_gen_hi: id * 10 + 5,
        block_ref: id as u32,
        stream_caps: 1,
        key_lo: key(-(id as i64)),
        key_hi: key(id as i64),
    }
}

fn children(ids: impl IntoIterator<Item = u64>) -> Vec<ContribChild> {
    ids.into_iter().map(|id| child(id, id + 100)).collect()
}

fn section(children: &[ContribChild]) -> Vec<u8> {
    let mut raw = vec![0xff; contrib_sec_len(children.len())];
    let args = SerializeContribSecArgs {
        level: 3,
        logical_id: 999,
        derived_gen: 500,
        block_ref: u32::MAX,
        nbytes: 0,
        ncubes: 2,
        nmeasures: 4,
        cube_mask: 3,
        stream_caps: 9,
        meas_caps: &[6; SIFT_PREAGG_MAX_MEAS],
        key_lo: &ContribKeyBound::default(),
        key_hi: &ContribKeyBound::default(),
        children,
    };
    serialize_contrib_sec(args, &mut raw);
    raw
}

#[test]
fn section_keeps_its_stored_layout() {
    let raw = section(&children([1, 2]));
    let u32_at = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().unwrap());
    assert_eq!(raw.len(), 424 + 2 * 312);
    assert_eq!(raw[..8], *b"1TCP\x01\0\x10\0");
    assert_eq!([8, 12, 16, 20, 24].map(u32_at), [3, 2, 2, 4, 9]);
    assert!((28..92).step_by(4).all(|at| u32_at(at) == 6));
    assert_eq!(u32_at(92), 0);
    assert_eq!([96, 104, 112, 120].map(u64_at), [999, 500, 10, 25]);
    assert_eq!([128, 132, 136, 140, 144, 148].map(u32_at), [3, 9, 2, 3, u32::MAX, 0]);
    assert!(raw[152..424].iter().all(|&b| b == 0));
    assert_eq!([424, 432, 440, 448].map(u64_at), [1, 101, 10, 15]);
    assert_eq!([456, 460, 464, 468].map(u32_at), [1, 1, 1, 2]);
    assert_eq!([472, 608].map(|at| u64_at(at) as i64), [-1, 1]);
}

#[test]
fn section_round_trips_and_rejects_other_sizes() {
    for n in [0, 1, SIFT_CONTRIB_FANOUT as u64] {
        let nodes = children(1..=n);
        let raw = section(&nodes);
        let mut out = [ContribChild::default(); SIFT_CONTRIB_FANOUT];
        assert_eq!(decode_contrib_children(&raw, &mut out), Some(nodes.len()));
        assert_eq!(out[..nodes.len()], nodes);
        assert_eq!(decode_contrib_children(&raw[..raw.len() - 1], &mut out), None);
        assert_eq!(decode_contrib_children(&[&raw[..], &[0]].concat(), &mut out), None);
    }
    let too_many = section(&children(1..=SIFT_CONTRIB_FANOUT as u64 + 1));
    assert_eq!(decode_contrib_children(&too_many, &mut [ContribChild::default(); SIFT_CONTRIB_FANOUT]), None);
}

#[test]
fn node_is_reused_only_for_the_same_children() {
    let nodes = children([1, 2]);
    let hash = contrib_children_hash(&nodes);
    assert!(prev_node_matches_bucket(2, 10, 25, hash, &nodes));
    assert!(!prev_node_matches_bucket(2, 10, 25, hash, &[nodes[0], child(2, 7)]));
    assert!(!prev_node_matches_bucket(2, 10, 25, hash, &[nodes[1], nodes[0]]));
    assert!(!prev_node_matches_bucket(2, 11, 25, hash, &nodes));
    assert!(!prev_node_matches_bucket(3, 10, 25, hash, &nodes));
}

#[test]
fn change_plan_does_the_least_work() {
    let plan = |prior: &[ContribChild], cur: &[ContribChild], caps| match plan_contrib_node_diff(prior, cur, caps) {
        ContribNodeStrategy::FullRebuild => None,
        ContribNodeStrategy::AppendMerge { added } => Some((vec![], added.iter().collect::<Vec<_>>())),
        ContribNodeStrategy::RetractPatch { retired, added } => {
            Some((retired.iter().collect(), added.iter().collect()))
        }
    };
    let prior = children(1..=3);
    assert_eq!(plan(&prior, &children(1..=4), SIFT_PSTREAM_MERGE_ONLY), Some((vec![], vec![3])));
    let changed = [prior[0], child(2, 7), prior[2]];
    assert_eq!(plan(&prior, &changed, 0), Some((vec![1], vec![1])));
    assert_eq!(plan(&prior, &changed, SIFT_PSTREAM_MERGE_ONLY), None);
    assert_eq!(plan(&prior, &prior, 0), None);
    assert_eq!(plan(&prior, &children(4..=6), 0), None);
    assert_eq!(plan(&[], &prior, 0), None);
    assert_eq!(plan(&prior, &[], 0), None);
    let full = children(1..=16);
    assert_eq!(plan(&full[..15], &full, 0), Some((vec![], vec![15])));
}

#[test]
fn levels_keep_the_fences_of_prior_nodes() {
    let bounds: Vec<(u64, u64)> = (1..=40).map(|i| (i * 10, i * 10)).collect();
    let layout = |n: usize, prior_hi: &[u64], root| -> Vec<_> {
        ContribLevelBuckets::new(&bounds[..n], prior_hi, root).map(|b| (b.start, b.len, b.prior)).collect()
    };
    use PriorNode::{At, None, Root};
    assert_eq!(layout(0, &[], true), []);
    assert_eq!(layout(16, &[50], true), [(0, 16, Root)]);
    assert_eq!(layout(16, &[50], false), [(0, 16, None)]);
    assert_eq!(layout(20, &[100, 200], true), [(0, 10, At(0)), (10, 10, At(1))]);
    assert_eq!(layout(20, &[], true), [(0, 16, None), (16, 4, None)]);
    assert_eq!(layout(20, &[5, 100, 105], false), [(0, 10, At(1)), (10, 10, None)]);
    assert_eq!(layout(40, &[100, 200], false), [(0, 10, At(0)), (10, 16, At(1)), (26, 14, None)]);
}

#[test]
fn every_level_covers_its_children_in_order() {
    for n in 0..60u64 {
        let bounds: Vec<(u64, u64)> = (1..=n).map(|i| (i * 10, i * 10 + i % 13)).collect();
        for step in 1..30 {
            let prior_hi: Vec<u64> = (0..=n / step).map(|i| i * step * 10 + step % 7).collect();
            let mut covered = 0;
            for b in ContribLevelBuckets::new(&bounds, &prior_hi, false) {
                assert_eq!(b.start, covered);
                assert!((1..=SIFT_CONTRIB_FANOUT).contains(&b.len));
                covered += b.len;
            }
            assert_eq!(covered, bounds.len());
        }
    }
}

#[test]
fn rebuild_needs_memory_for_the_largest_child_of_each() {
    assert!(contrib_node_within_budget(1 << 24, &[4096; 4], 128, 8192));
    assert!(contrib_node_within_budget(0, &[u64::MAX; 4], 128, 8192));
    assert!(contrib_node_within_budget(8 * 4 * (100_000 + 128), &[1, 100_000, 1, 1], 128, 8192));
    assert!(!contrib_node_within_budget(8 * 4 * (100_000 + 128) - 8, &[1, 100_000, 1, 1], 128, 8192));
    assert!(record_mergeable(100, 0));
    assert!(!record_mergeable(0, 0));
    assert!(!record_mergeable(100, 1 << 12));
}

#[test]
fn states_describe_only_changed_granules() {
    let digests = [CdDigest::default(), CdDigest { delta_cut: 5, h0: 1, h1: 2 }, CdDigest::default()];
    let mut out = [SiftGranuleStateC::default(); 3];
    assert_eq!(build_cd_states(Some(&digests), Some(&[4, 0, 0]), 9, true, &mut out), (2, true));
    let deleted = SiftGranuleStateC { slot: 0, flags: 1 | 4, dv_gen: 9, ndead: 4, dv_slice: 0, ..Default::default() };
    let delta = SiftGranuleStateC {
        slot: 1,
        flags: 2 | 8,
        delta_cut: 5,
        hash_lo: 1,
        hash_hi: 2,
        dv_slice: u32::MAX,
        ..Default::default()
    };
    assert_eq!(out[..2], [deleted, delta]);
    assert_eq!(build_cd_states(None, Some(&[0, 0, 3]), 9, false, &mut out), (1, false));
    assert_eq!((out[0].slot, out[0].flags, out[0].dv_slice), (2, 1, 2));
    assert_eq!(build_cd_states(None, None, 9, false, &mut out), (0, false));
}

#[test]
fn folded_delta_matches_only_an_exact_equal_one() {
    let delta = |flags: u16, delta_cut, h0| {
        Some(CdGranuleDelta { flags: u32::from(flags), digest: CdDigest { delta_cut, h0, h1: 3 } })
    };
    let applied = delta(SIFT_GSTATE_EXACT_DIGEST, 5, 1);
    assert!(cd_folded_gran_matches(None, None));
    assert!(cd_folded_gran_matches(applied, applied));
    assert!(cd_folded_gran_matches(delta(SIFT_GSTATE_EXACT_DIGEST, 6, 1), applied));
    for other in [
        None,
        delta(SIFT_GSTATE_EXACT_DIGEST, 4, 1),
        delta(SIFT_GSTATE_EXACT_DIGEST, 0, 1),
        delta(SIFT_GSTATE_EXACT_DIGEST, 5, 2),
        delta(0, 5, 1),
    ] {
        assert!(!cd_folded_gran_matches(other, applied), "{other:?}");
    }
    assert!(!cd_folded_gran_matches(applied, None));
}
