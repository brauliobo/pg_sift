use sift_host::lru_cache::{LruByteCache, LruEntry, LruOrderMap};

#[derive(Clone, Debug, Eq, PartialEq)]
struct DummyEntry {
    used: u64,
    bytes: usize,
    pinned: bool,
}

impl LruEntry for DummyEntry {
    fn used(&self) -> u64 {
        self.used
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn evictable(&self) -> bool {
        !self.pinned
    }
}

#[test]
fn lru_byte_cache_eviction_and_budget() {
    let mut c: LruByteCache<u32, DummyEntry> = LruByteCache::new();
    assert_eq!(c.oldest_tick(), u64::MAX);
    assert!(!c.evict_one());

    c.insert_entry(
        1,
        DummyEntry {
            used: 10,
            bytes: 100,
            pinned: true,
        },
    );
    c.insert_entry(
        2,
        DummyEntry {
            used: 20,
            bytes: 150,
            pinned: false,
        },
    );
    c.insert_entry(
        3,
        DummyEntry {
            used: 15,
            bytes: 200,
            pinned: false,
        },
    );
    assert_eq!(c.total_bytes, 450);
    assert_eq!(c.oldest_tick(), 15);
    assert_eq!(c.oldest_evictable_key(), Some(3));

    assert!(c.ensure_room(300, 100, false));
    assert!(c.get(&3).is_none());
    assert!(c.get(&2).is_none());
    assert!(c.get(&1).is_some());
    assert_eq!(c.total_bytes, 100);
}

#[test]
fn lru_order_map_ordering_and_removal() {
    let mut m: LruOrderMap<u32, (u64, bool)> = LruOrderMap::new();
    assert!(m.is_empty());
    assert_eq!(m.oldest(), None);

    m.insert(1, (10, false));
    m.insert(2, (20, true));
    m.insert(3, (30, true));
    assert_eq!(m.len(), 3);
    assert_eq!(m.oldest(), Some(&(10, false)));
    assert_eq!(m.oldest_key_matching(|v| v.1), Some(2));

    m.touch(&1);
    assert_eq!(m.oldest(), Some(&(20, true)));
    assert_eq!(m.pop_oldest(), Some((20, true)));

    let removed = m.remove_where(|v| v.1);
    assert_eq!(removed, vec![(30, true)]);
    assert_eq!(m.len(), 1);
    assert_eq!(m.get(&1), Some(&(10, false)));
}
