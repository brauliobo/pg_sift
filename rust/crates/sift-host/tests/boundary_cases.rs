use sift_host::{StackVec, lru_cache::LruOrderMap};

#[test]
fn touching_absent_keys_does_not_hide_live_entries() {
    let mut cache = LruOrderMap::new();
    cache.touch(&0);
    cache.insert(1, 10);
    assert_eq!(cache.oldest(), Some(&10));
    assert_eq!(cache.insert(1, 11), Some(10));
    assert_eq!(cache.pop_oldest(), Some(11));
    assert!(cache.is_empty());
}

#[test]
fn zero_inline_capacity_preserves_insertion_order() {
    let mut values = StackVec::<u32, 0>::new();
    assert_eq!(values.pop(), None);
    values.push(u32::MAX);
    values.insert(0, 1);
    assert_eq!(values.remove(1), u32::MAX);
    assert_eq!(values.into_vec(), [1]);
}
