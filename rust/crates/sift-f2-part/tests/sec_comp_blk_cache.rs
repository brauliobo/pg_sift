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
    assert_eq!(sfbs_blk_cache_budget(512 * 1024), 256 * 1024);
    assert_eq!(sfbs_blk_cache_budget(4 * 1024 * 1024), 2 * 1024 * 1024);
    assert_eq!(sfbs_blk_cache_budget(8 * 1024 * 1024), 4 * 1024 * 1024);
    assert_eq!(sfbs_blk_cache_budget(16 * 1024 * 1024), 8 * 1024 * 1024);
    assert_eq!(sfbs_blk_cache_budget(32 * 1024 * 1024), 28 * 1024 * 1024);
    assert_eq!(SIFT_SFBS_BLK_CACHE_MAX_BYTES, 48 * 1024 * 1024);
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

#[test]
fn sfbs_cache_scan_resistant_repeated_320_over_256() {
    let mut cache = SfbsBlockCache::new();
    let blk_sz = 64usize;
    let cap_blks = 256u32;
    let scan_blks = 320u32;
    let budget = (cap_blks as usize) * blk_sz;
    let mut out = [0u8; 8];

    let mut pass_hits = [0u32; 4];
    for (pass, hits) in pass_hits.iter_mut().enumerate() {
        for b in 0..scan_blks {
            let k = key(1, 1, b);
            if cache.get_slice(&k, 0, &mut out, budget) {
                assert_eq!(out, [(b & 0xFF) as u8; 8]);
                *hits += 1;
            } else {
                cache.insert(k, 101, vec![(b & 0xFF) as u8; blk_sz].into_boxed_slice(), budget);
            }
        }
        assert!(cache.total_bytes() <= budget);
        if pass > 0 {
            assert!(
                *hits >= 240,
                "pass {pass} hit rate too low: {hits}/{scan_blks} (< 75%)"
            );
        }
    }
    // Pass 1 is cold (0 hits); passes 2..4 must sustain >= 75% (actually ~79.7%).
    assert_eq!(pass_hits[0], 0);
}

#[test]
fn sfbs_cache_protects_hot_set_from_sequential_scan() {
    let mut cache = SfbsBlockCache::new();
    let blk_sz = 64usize;
    let budget = 256 * blk_sz;
    let mut out = [0u8; 4];

    // Insert and touch 64 hot blocks so they are promoted to the protected queue.
    for b in 0..64u32 {
        let k = key(1, 1, b);
        cache.insert(k, 101, vec![(b as u8).wrapping_add(1); blk_sz].into_boxed_slice(), budget);
        assert!(cache.get_slice(&k, 0, &mut out, budget));
    }

    // Stream 320 cold blocks (> cache capacity) sequentially.
    for b in 1000..1320u32 {
        let k = key(2, 1, b);
        assert!(!cache.get_slice(&k, 0, &mut out, budget));
        cache.insert(k, 202, vec![0xEE; blk_sz].into_boxed_slice(), budget);
    }

    // Every hot block must survive the sequential scan.
    for b in 0..64u32 {
        let k = key(1, 1, b);
        assert!(
            cache.get_slice(&k, 0, &mut out, budget),
            "hot block {b} was evicted by sequential scan"
        );
        assert_eq!(out, [(b as u8).wrapping_add(1); 4]);
    }
}

#[test]
fn sfbs_cache_adapts_to_permanent_working_set_shift() {
    let mut cache = SfbsBlockCache::new();
    let blk_sz = 64usize;
    let budget = 256 * blk_sz;
    let mut out = [0u8; 4];

    // Warm working set A (256 blocks) and promote it.
    for _ in 0..2 {
        for b in 0..256u32 {
            let k = key(1, 1, b);
            if !cache.get_slice(&k, 0, &mut out, budget) {
                cache.insert(k, 101, vec![0xAA; blk_sz].into_boxed_slice(), budget);
            }
        }
    }

    // Permanently shift to working set B (200 blocks); within a few passes B
    // must displace stale A entries and reach 100% hit rate.
    let mut last_hits = 0u32;
    for _ in 0..6 {
        let mut hits = 0u32;
        for b in 1000..1200u32 {
            let k = key(2, 1, b);
            if cache.get_slice(&k, 0, &mut out, budget) {
                assert_eq!(out, [0xBB; 4]);
                hits += 1;
            } else {
                cache.insert(k, 202, vec![0xBB; blk_sz].into_boxed_slice(), budget);
            }
        }
        last_hits = hits;
    }
    assert_eq!(last_hits, 200);
}

#[test]
fn sfbs_cache_get_into_vec_whole_section_sentinel() {
    let mut cache = SfbsBlockCache::new();
    let budget = 4 * 64;
    let k = key(3, 5, u32::MAX);
    let payload: Vec<u8> = (0..53u8).collect();
    cache.insert(k, 303, payload.clone().into_boxed_slice(), budget);

    let mut dst = vec![0xFF; 8];
    assert!(cache.get_into_vec(&k, &mut dst, budget));
    assert_eq!(dst, payload);

    cache.invalidate_rel(303, |rh, hv| hv == 0 || rh == hv);
    assert!(!cache.get_into_vec(&k, &mut dst, budget));
}

fn mock_compress_quarter(raw: &[u8]) -> Option<Box<[u8]>> {
    if raw.len() < 16 {
        return None;
    }
    let b = raw[0];
    if raw.iter().all(|&x| x == b) {
        Some(vec![b; raw.len() / 4].into_boxed_slice())
    } else {
        None
    }
}

fn mock_decompress_quarter(comp: &[u8], dst: &mut [u8]) -> bool {
    if comp.is_empty() || dst.len() != comp.len() * 4 {
        return false;
    }
    dst.fill(comp[0]);
    true
}

#[test]
fn sfbs_cache_compressed_tier_fits_dual_working_set_and_roundtrips() {
    let mut cache = SfbsBlockCache::new();
    let blk_sz = 64usize;
    // Raw budget fits 16 blocks, but dual working set is 32 blocks (2x raw budget).
    let budget = 16 * blk_sz;
    for b in 0..32u32 {
        let k = key(1 + (b / 16), 1, b);
        let fill = (b as u8).wrapping_add(1);
        cache.insert_tick_with(
            k,
            101 + (b / 16),
            vec![fill; blk_sz].into_boxed_slice(),
            budget,
            u64::from(b),
            mock_compress_quarter,
        );
    }
    assert_eq!(cache.len(), 32);
    assert!(cache.total_bytes() <= budget);

    // Every block in both working sets hits on full-block, partial-slice, and get_into_vec reads.
    let mut full = vec![0u8; blk_sz];
    let mut partial = [0u8; 12];
    let mut vec_out = Vec::new();
    for b in 0..32u32 {
        let k = key(1 + (b / 16), 1, b);
        let fill = (b as u8).wrapping_add(1);
        assert!(cache.get_slice_with(&k, 0, &mut full, budget, mock_decompress_quarter));
        assert!(full.iter().all(|&x| x == fill));
        assert!(cache.get_slice_with(&k, 10, &mut partial, budget, mock_decompress_quarter));
        assert_eq!(partial, [fill; 12]);
        assert!(cache.get_into_vec_with(&k, &mut vec_out, budget, mock_decompress_quarter));
        assert_eq!(vec_out.len(), blk_sz);
        assert!(vec_out.iter().all(|&x| x == fill));
    }

    // Failing decompress callback drops the entry cleanly instead of returning bad bytes.
    let k_comp = key(2, 1, 31);
    assert!(!cache.get_slice_with(&k_comp, 0, &mut full, budget, |_, _| false));
    assert_eq!(cache.len(), 31);
}
