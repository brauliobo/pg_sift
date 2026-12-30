use sift_bm25::lru_cache::{LruByteCache, LruEntry, lock_unpoison};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct TestEntry {
    tick: u64,
    bytes: usize,
    pinned: bool,
}

impl LruEntry for TestEntry {
    fn used(&self) -> u64 {
        self.tick
    }
    fn bytes(&self) -> usize {
        self.bytes
    }
    fn evictable(&self) -> bool {
        !self.pinned
    }
}

#[test]
fn lru_eviction_order_and_pinning() {
    let mut cache: LruByteCache<u32, TestEntry> = LruByteCache::new();
    assert_eq!(cache.oldest_tick(), u64::MAX);
    assert!(!cache.evict_one());

    for (k, tick, bytes, pinned) in [
        (1, 10, 100, true),
        (2, 20, 150, false),
        (3, 5, 200, false),
        (4, 30, 50, false),
    ] {
        cache.map.insert(
            k,
            TestEntry {
                tick,
                bytes,
                pinned,
            },
        );
        cache.total_bytes += bytes;
    }

    assert_eq!(cache.oldest_tick(), 5);
    assert_eq!(cache.total_bytes, 500);

    let mut evicted_ticks = Vec::new();
    assert!(cache.ensure_room_with(300, 300, 100, false, |e| evicted_ticks.push(e.tick)));
    assert_eq!(evicted_ticks, vec![5, 20]);
    assert_eq!(cache.total_bytes, 150);
    assert!(cache.map.contains_key(&1));
    assert!(cache.map.contains_key(&4));

    // Stress mode evicts all evictable entries, leaving pinned ones.
    assert!(cache.ensure_room_with(300, 300, 100, true, |e| evicted_ticks.push(e.tick)));
    assert_eq!(evicted_ticks, vec![5, 20, 30]);
    assert_eq!(cache.total_bytes, 100);
    assert_eq!(cache.oldest_tick(), u64::MAX);

    // Need exceeding remaining room when only pinned entry remains fails.
    assert!(!cache.ensure_room_with(150, 150, 60, false, |_| {}));
    // Need exceeding max_single or zero limit fails.
    assert!(!cache.ensure_room_with(0, 100, 10, false, |_| {}));
    assert!(!cache.ensure_room_with(500, 50, 60, false, |_| {}));
}

#[test]
fn lru_retain_and_remove_update_bytes() {
    let mut cache: LruByteCache<u32, TestEntry> = LruByteCache::default();
    for k in 1..=4u32 {
        cache.map.insert(
            k,
            TestEntry {
                tick: u64::from(k),
                bytes: (k as usize) * 10,
                pinned: false,
            },
        );
        cache.total_bytes += (k as usize) * 10;
    }
    assert_eq!(cache.total_bytes, 100);

    assert!(cache.remove_entry(&2).is_some());
    assert_eq!(cache.total_bytes, 80);

    cache.retain_entries(|&k, _| k % 2 == 1);
    assert_eq!(cache.total_bytes, 40);
    assert_eq!(cache.map.len(), 2);

    assert!(cache.ensure_room(50, 30, true));
    assert_eq!(cache.total_bytes, 0);
    assert!(cache.map.is_empty());
}

#[test]
fn lock_unpoison_recovers_after_panic() {
    let m = Arc::new(Mutex::new(41u32));
    let m2 = Arc::clone(&m);
    let _ = std::thread::spawn(move || {
        let mut g = m2.lock().unwrap();
        *g = 42;
        panic!("intentional poison");
    })
    .join();
    assert!(m.is_poisoned());
    let g = lock_unpoison(&m);
    assert_eq!(*g, 42);
}
