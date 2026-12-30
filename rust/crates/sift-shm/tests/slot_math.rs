#![forbid(unsafe_code)]

use sift_shm::RelFileLocator;
use sift_shm::slot_math::{
    DHASH_INIT_BUCKETS, DHASH_MAX_BUCKETS, DHashLayout, LeasePoolWord, RETIRED_SLOTS, dhash_bucket_idx,
    dhash_next_nbuckets, dhash_shard_idx, fast_intent_lock_key, lease_claim_shard, lease_probe_slot, retired_hash64,
    retired_shard_of, retired_slot_index,
};

#[test]
fn dhash_layout_aligns_key_and_val() {
    let l = DHashLayout::new(32, 12, 5, 8);
    assert_eq!(l.key_off(), 32);
    assert_eq!(l.val_off(), 48);
    assert_eq!(l.node_bytes(), 56);

    let l16 = DHashLayout::new(32, 1, 1, 16);
    assert_eq!(l16.key_off(), 32);
    assert_eq!(l16.val_off(), 48);
    assert_eq!(l16.node_bytes(), 64);
}

#[test]
fn dhash_shard_bucket_and_resize_thresholds() {
    assert_eq!(dhash_shard_idx(0x1234_5678_9abc_def5, 16), 5);
    assert_eq!(dhash_bucket_idx(64 << 6, 64), 0);
    assert_eq!(dhash_bucket_idx(7 << 6, 64), 7);

    assert_eq!(dhash_next_nbuckets(false, 0, 0), Some(DHASH_INIT_BUCKETS));
    assert_eq!(dhash_next_nbuckets(true, 127, 64), None);
    assert_eq!(dhash_next_nbuckets(true, 128, 64), Some(128));
    assert_eq!(dhash_next_nbuckets(true, 200_000, DHASH_MAX_BUCKETS), None);
}

#[test]
fn lease_pool_word_roundtrip_and_wrap() {
    let w = LeasePoolWord::pack(0x1234, 42, 0xdead_beef);
    assert_eq!(w.claim(), 0x1234);
    assert_eq!(w.fills(), 42);
    assert_eq!(w.mask(), 0xdead_beef);
    assert_eq!(w.fills_next(), 43);

    let max_fills = LeasePoolWord::pack(1, u16::MAX, 0);
    assert_eq!(max_fills.fills_next(), 1);
    assert_eq!(LeasePoolWord::seq_claim(0x0002_0004), 0x0001_0002u32 as u16);
}

#[test]
fn lease_and_retired_probe_indices_stay_in_shard() {
    let shards = 16u32;
    let nslots = 1024u32;
    let per_shard = nslots / shards;
    for h in [0u32, 1, 0x5a5a_a5a5, u32::MAX] {
        let sh = lease_claim_shard(h, shards);
        for p in 0..32 {
            let idx = lease_probe_slot(h, nslots, shards, p);
            assert!(idx >= sh * per_shard && idx < (sh + 1) * per_shard);
        }
    }

    let r_shards = 16usize;
    let r_per = RETIRED_SLOTS / r_shards;
    for h in [0u32, 17, 0x1234_5678, u32::MAX] {
        let sh = retired_shard_of(h, r_shards);
        for p in 0..32 {
            let idx = retired_slot_index(h, r_shards, p);
            assert!(idx >= sh * r_per && idx < (sh + 1) * r_per);
        }
    }

    let loc1 = RelFileLocator::new(1663, 5, 100);
    let loc2 = RelFileLocator::new(1663, 5, 101);
    assert_ne!(retired_hash64(&loc1), retired_hash64(&loc2));
}

#[test]
fn fast_intent_lock_key_handles_all_and_partition_mod() {
    assert_eq!(fast_intent_lock_key(0, 0, 64), 0);
    assert_eq!(fast_intent_lock_key(1, 0, 64), 2);
    assert_eq!(fast_intent_lock_key(64, 0, 64), 1);
    assert_eq!(fast_intent_lock_key(65, 0, 64), 2);
}
