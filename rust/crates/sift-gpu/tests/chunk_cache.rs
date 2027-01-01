//! Which chunks stay on a device whose memory is full.
use sift_gpu::chunk_cache::ChunkCache;
use sift_gpu::vk_consts::SLAB_WORDS;
use sift_gpu::vk_types::SiftVkKey;

fn key(granule_id: u32) -> SiftVkKey {
    SiftVkKey { rel: 7, granule_id, ..SiftVkKey::default() }
}
fn put(cache: &mut ChunkCache, granule: u32, words: u32) -> Option<u32> {
    cache.insert(&key(granule), words, |at| [at, 0, 0, 0, 0, 0, 0, 0]).map(|descriptor| descriptor[0])
}

#[test]
fn a_full_cache_empties_its_oldest_slab() {
    let mut cache = ChunkCache::new(2);
    cache.next_batch();
    assert_eq!(put(&mut cache, 1, SLAB_WORDS), Some(0));
    assert_eq!(put(&mut cache, 2, SLAB_WORDS / 2), Some(SLAB_WORDS));
    assert_eq!(put(&mut cache, 3, SLAB_WORDS), None, "the batch still reads both slabs");
    cache.all_done();
    cache.next_batch();
    assert!(cache.read(&key(1)).is_some());
    assert_eq!(put(&mut cache, 4, SLAB_WORDS), Some(SLAB_WORDS), "the batch reads the other slab");
    assert!(cache.find(&key(2)).is_none() && cache.find(&key(1)).is_some());
    assert_eq!((cache.evictions(), cache.generation(1), cache.generation(0)), (1, Some(1), Some(0)));
}

#[test]
fn a_held_slab_stays() {
    let mut cache = ChunkCache::new(1);
    cache.next_batch();
    assert!(put(&mut cache, 1, SLAB_WORDS).is_some());
    cache.all_done();
    assert!(cache.hold(&key(1)) && !cache.hold(&key(2)));
    assert_eq!(put(&mut cache, 2, 8), None);
    cache.release();
    assert_eq!(put(&mut cache, 2, 8), Some(0));
}

#[test]
fn a_smaller_cache_keeps_the_first_slabs() {
    let mut cache = ChunkCache::new(3);
    cache.next_batch();
    (0..3).for_each(|granule| assert!(put(&mut cache, granule, SLAB_WORDS).is_some()));
    cache.resize(1);
    let kept: Vec<bool> = (0..3).map(|granule| cache.find(&key(granule)).is_some()).collect();
    assert_eq!((kept, cache.used(3).collect()), (vec![true, false, false], vec![(0, SLAB_WORDS)]));
    cache.remove(&key(0));
    assert!(cache.find(&key(0)).is_none());
}
