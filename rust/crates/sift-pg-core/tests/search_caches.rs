//! The caches of the text search: which object is found, kept and handed back to be freed.

use core::ptr;
use sift_pg_core::sys::shm::bm25_cache::*;
use sift_shm::RelFileLocator;

fn key(rel: u32, id: u64) -> SegKey {
    SegKey { file: RelFileLocator::new(1663, 5, rel), generation: 7, id, size: 128, kind: 1 }
}

#[test]
fn hits_sort_by_falling_score_and_come_back_unchanged() {
    let scores = [f32::INFINITY, 3.25, 1.5, 0.0, -0.0, -1.5, f32::NEG_INFINITY];
    let raw = scores.map(|score| hit_to_bytes(u64::MAX - 10, 20, score));
    assert!(raw.is_sorted());
    for (raw, score) in raw.iter().zip(scores) {
        let (key, root, found) = hit_from_bytes(raw);
        assert_eq!((key, root, found.to_bits()), (u64::MAX - 10, 20, score.to_bits()));
    }
}

#[test]
fn an_object_is_kept_until_it_is_evicted() {
    let obj = ptr::dangling_mut();
    let handle = sift_rs_segcache_insert_pin(key(1, 1), obj, 100).handle;
    assert!(handle > 0 && sift_rs_segcache_bytes() == 128);
    assert!(!sift_rs_segcache_has(&key(1, 1)));
    sift_rs_segcache_ready(handle);
    assert!(sift_rs_segcache_has(&key(1, 1)) && !sift_rs_segcache_has(&key(1, 2)));
    let found = sift_rs_segcache_lookup_pin(&key(1, 1), 101);
    assert!(found.is_some_and(|found| found.handle == handle && found.obj == obj && found.ready));
    assert_eq!(sift_rs_segcache_unpin(handle, 102), None);
    assert_eq!((sift_rs_segcache_oldest(), sift_rs_segcache_evict_one()), (u64::MAX, None));
    assert_eq!(sift_rs_segcache_unpin(handle, 103), None);
    assert_eq!((sift_rs_segcache_oldest(), sift_rs_segcache_evict_one()), (103, Some(obj)));
    assert_eq!(sift_rs_segcache_bytes(), 0);
}

#[test]
fn a_dropped_file_gives_back_each_object_once() {
    let objects = [1, 2, 3].map(|id| ptr::without_provenance_mut(id));
    let handles = [(1, 1), (1, 2), (2, 3)].map(|(rel, id)| {
        let handle = sift_rs_segcache_insert_pin(key(rel, id), objects[id as usize - 1], id).handle;
        sift_rs_segcache_ready(handle);
        handle
    });
    assert_eq!(sift_rs_segcache_unpin(handles[0], 4), None);
    assert_eq!(sift_rs_segcache_drop_file(key(1, 0).file), [objects[0]]);
    assert!(!sift_rs_segcache_has(&key(1, 2)) && sift_rs_segcache_has(&key(2, 3)));
    assert_eq!(sift_rs_segcache_unpin(handles[1], 5), Some(objects[1]));
    assert_eq!(sift_rs_segcache_abort_new(handles[2]), Some(objects[2]));
    assert_eq!(sift_rs_segcache_bytes(), 0);
}

#[test]
fn a_full_set_cache_makes_room_for_one_more() {
    let sets: Vec<Vec<i64>> = (0..17).map(|n| vec![n]).collect();
    let key = |n: usize| SemiKey::new(n as u32, 1, b"a", 9);
    let slot = |n: usize| SemiSlot {
        key: key(n),
        cx: ptr::without_provenance_mut(n + 1),
        vis: ptr::null_mut(),
        set: sets[n].as_slice(),
        used: n as u64,
    };
    for n in 0..16 {
        assert_eq!(sift_rs_semi_insert(slot(n)).ok(), Some(n));
    }
    assert!(sift_rs_semi_insert(slot(16)).is_err_and(|slot| slot.key == key(16)));
    assert_eq!(sift_rs_semi_find(&key(0), Some(60), |_| false), None);
    assert!(sift_rs_semi_find(&key(0), Some(50), |_| true).is_some());
    assert_eq!((sift_rs_semi_oldest(), sift_rs_semi_evict_one()), (1, Some(slot(1).cx)));
    assert_eq!(sift_rs_semi_insert(slot(16)).ok(), Some(1));
    sift_rs_semi_clear_slot(1);
    assert_eq!(sift_rs_semi_find(&key(16), None, |_| true), None);
}
