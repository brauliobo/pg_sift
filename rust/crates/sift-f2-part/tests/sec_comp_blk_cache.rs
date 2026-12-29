use sift_f2_part::sec_comp::{
    SIFT_SFBS_BLK_CACHE_MAX_BYTES, SfbsBlockCache, SfbsBlockKey, sfbs_blk_cache_budget,
};

fn key(rel_number: u32, part_gen: u64, blk_idx: u32) -> SfbsBlockKey {
    SfbsBlockKey {
        spc_oid: 1663,
        db_oid: 16384,
        rel_number,
        header_blk: 10,
        part_id: 1,
        part_gen,
        sec_off: 4096,
        sec_tag: 0x0201,
        blk_idx,
    }
}

#[test]
fn sfbs_cache_budget_caps_and_disables_cleanly() {
    assert_eq!(sfbs_blk_cache_budget(0), 0);
    assert_eq!(sfbs_blk_cache_budget(256 * 1024), 128 * 1024);
    assert_eq!(
        sfbs_blk_cache_budget(64 * 1024 * 1024),
        SIFT_SFBS_BLK_CACHE_MAX_BYTES
    );
}

#[test]
fn sfbs_cache_lru_eviction_and_slice_reads() {
    let mut cache = SfbsBlockCache::new();
    let budget = 2 * 64;

    cache.insert(key(1, 1, 0), 101, vec![0xAA; 64].into_boxed_slice(), budget);
    cache.insert(key(1, 1, 1), 101, vec![0xBB; 64].into_boxed_slice(), budget);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 128);

    // Touch blk 0 so blk 1 becomes LRU.
    let mut out = [0u8; 16];
    assert!(cache.get_slice(&key(1, 1, 0), 8, &mut out, budget));
    assert_eq!(out, [0xAA; 16]);

    // Inserting blk 2 evicts blk 1, keeping blk 0 and blk 2.
    cache.insert(key(1, 1, 2), 101, vec![0xCC; 40].into_boxed_slice(), budget);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 104);
    assert!(!cache.get_slice(&key(1, 1, 1), 0, &mut out, budget));
    assert!(cache.get_slice(&key(1, 1, 0), 0, &mut out, budget));
    assert_eq!(out, [0xAA; 16]);

    let mut tail = [0u8; 10];
    assert!(cache.get_slice(&key(1, 1, 2), 30, &mut tail, budget));
    assert_eq!(tail, [0xCC; 10]);
    // Out-of-bounds slice returns false cleanly without panicking.
    assert!(!cache.get_slice(&key(1, 1, 2), 35, &mut tail, budget));
}

#[test]
fn sfbs_cache_respects_budget_zero_and_shrink() {
    let mut cache = SfbsBlockCache::new();
    let budget = 3 * 64;
    for b in 0..3 {
        cache.insert(
            key(1, 1, b),
            101,
            vec![b as u8; 64].into_boxed_slice(),
            budget,
        );
    }
    assert_eq!(cache.len(), 3);

    // Shrinking budget on read evicts oldest entries (blk 0, blk 1).
    let mut out = [0u8; 8];
    assert!(cache.get_slice(&key(1, 1, 2), 0, &mut out, 64));
    assert_eq!(out, [2u8; 8]);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.total_bytes(), 64);

    // Budget == 0 clears immediately and bypasses.
    assert!(!cache.get_slice(&key(1, 1, 2), 0, &mut out, 0));
    assert!(cache.is_empty());
    assert_eq!(cache.total_bytes(), 0);
}

#[test]
fn sfbs_cache_invalidates_by_rel_hash_and_part_gen() {
    let mut cache = SfbsBlockCache::new();
    let budget = 4 * 64;
    cache.insert(key(1, 10, 0), 777, vec![1u8; 64].into_boxed_slice(), budget);
    cache.insert(key(1, 11, 0), 777, vec![2u8; 64].into_boxed_slice(), budget);
    cache.insert(key(2, 10, 0), 888, vec![3u8; 64].into_boxed_slice(), budget);

    // Different part_gen does not collide.
    let mut out = [0u8; 4];
    assert!(cache.get_slice(&key(1, 10, 0), 0, &mut out, budget));
    assert_eq!(out, [1u8; 4]);
    assert!(cache.get_slice(&key(1, 11, 0), 0, &mut out, budget));
    assert_eq!(out, [2u8; 4]);

    // Targeted relcache invalidation drops only rel_hash == 777.
    cache.invalidate_rel(777, |rh, hv| hv == 0 || rh == hv);
    assert_eq!(cache.len(), 1);
    assert!(!cache.get_slice(&key(1, 10, 0), 0, &mut out, budget));
    assert!(!cache.get_slice(&key(1, 11, 0), 0, &mut out, budget));
    assert!(cache.get_slice(&key(2, 10, 0), 0, &mut out, budget));
    assert_eq!(out, [3u8; 4]);

    // Global invalidation (hashvalue == 0) clears everything.
    cache.invalidate_rel(0, |rh, hv| hv == 0 || rh == hv);
    assert!(cache.is_empty());
    assert_eq!(cache.total_bytes(), 0);
}

#[test]
fn sfbs_cache_tracks_oldest_tick_and_evict_one() {
    let mut cache = SfbsBlockCache::new();
    let budget = 4 * 64;
    assert_eq!(cache.oldest_tick(), u64::MAX);
    assert!(!cache.evict_one());

    cache.insert_tick(key(1, 1, 0), 101, vec![0xAA; 64].into_boxed_slice(), budget, 10);
    cache.insert_tick(key(1, 1, 1), 101, vec![0xBB; 64].into_boxed_slice(), budget, 20);
    assert_eq!(cache.oldest_tick(), 10);

    // Reading blk 0 moves it to MRU and updating head tick leaves blk 1 as oldest.
    let mut out = [0u8; 4];
    assert!(cache.get_slice(&key(1, 1, 0), 0, &mut out, budget));
    cache.set_head_tick(30);
    assert_eq!(cache.oldest_tick(), 20);

    assert!(cache.evict_one());
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.oldest_tick(), 30);
    assert!(cache.evict_one());
    assert!(cache.is_empty());
    assert_eq!(cache.oldest_tick(), u64::MAX);
}
