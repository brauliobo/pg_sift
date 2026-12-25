//! Multi-threaded stress tests for `MetaLeaseTable` (proving zero lost/double-freed pages
//! under concurrent take/fill/evict/drain — the `f3d10e71c0` regression) and `TidLeaseTable`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use sift_shm::{
    BlockNumber, LEASE_PAGES, LeaseKind, LockToken, MetaLeaseTable, RelFileLocator,
    SIFT_TID_PER_SHARD, TidLeaseTable, lease_slot_count,
};

#[test]
fn lease_slot_scaling_matches_c_formula() {
    assert_eq!(lease_slot_count(100), 4096);
    assert_eq!(lease_slot_count(256), 4096);
    assert_eq!(lease_slot_count(512), 8192);
    assert_eq!(lease_slot_count(4096), 32_768);
}

#[test]
fn meta_lease_numbers_monotonic_and_unique_across_threads() {
    let table = Arc::new(MetaLeaseTable::with_slots(256));
    let loc = RelFileLocator::new(1663, 100, 42);
    let owner_counter = Arc::new(AtomicU64::new(1));
    let seen = Arc::new(Mutex::new(HashSet::<u64>::new()));

    let threads = if cfg!(miri) { 4u64 } else { 8 };
    let steps = if cfg!(miri) { 40u64 } else { 500 };
    let mut handles = Vec::new();
    for t in 0..threads {
        let tbl = Arc::clone(&table);
        let owner = Arc::clone(&owner_counter);
        let seen_ref = Arc::clone(&seen);
        handles.push(thread::spawn(move || {
            let mut tok = LockToken::root();
            let mut local = Vec::new();
            for step in 0..steps {
                let (first, got) = tbl.take_numbers(
                    LeaseKind::Gen,
                    loc,
                    3,
                    1,
                    (t * 1000 + step) * 10,
                    &mut tok,
                    |want| {
                        let base = owner.fetch_add(want, Ordering::AcqRel);
                        (base, want)
                    },
                );
                assert!((1..=3).contains(&got));
                for g in first..(first + got) {
                    local.push(g);
                }
            }
            if let Ok(mut guard) = seen_ref.lock() {
                for g in local {
                    assert!(guard.insert(g), "duplicate leased gen {g}");
                }
            }
        }));
    }
    for h in handles {
        assert!(h.join().is_ok());
    }

    let mut tok = LockToken::root();
    let cur = table.cursor(LeaseKind::Gen, loc);
    assert!(cur > 1 && cur < u64::MAX);
    assert!(table.take_try(LeaseKind::Gen, loc, 1).is_some());

    table.invalidate(loc, &mut tok);
    assert_eq!(table.cursor(LeaseKind::Gen, loc), u64::MAX);
}

/// Regression stress test for commit `f3d10e71c0` (drain-vs-retire race):
/// Concurrent threads continuously allocate unique page IDs into `MetaLeaseTable`,
/// pop pages (`page_take`), force slot evictions (`evict_and_retire`), and run
/// orphan-sweep drains (`drain_leased_pages` + `drain_retired_pages`).
///
/// Every allocated page MUST be observed **exactly once** across all popped, drained,
/// and retired pages — proving zero double-frees and zero leaked/dropped pages!
#[test]
fn meta_lease_concurrent_take_retire_drain_zero_double_free_or_loss() {
    // 64 slots = 1 slot per claim shard, maximizing contention and eviction races.
    let table = Arc::new(MetaLeaseTable::with_slots(64));
    let next_blk = Arc::new(AtomicU32::new(1));
    let allocated = Arc::new(Mutex::new(HashSet::<BlockNumber>::new()));
    let recovered = Arc::new(Mutex::new(Vec::<BlockNumber>::new()));
    let stop = Arc::new(AtomicBool::new(false));

    let loc_a = RelFileLocator::new(1663, 10, 1001);
    let loc_b = RelFileLocator::new(1663, 10, 1002);
    let locs = [loc_a, loc_b];

    let mut handles = Vec::new();

    let writers = if cfg!(miri) { 2usize } else { 4 };
    let helpers = if cfg!(miri) { 1usize } else { 2 };
    let iters = if cfg!(miri) { 8u64 } else { 400 };
    // filler/consumer writer threads
    for tid in 0..writers as u64 {
        let tbl = Arc::clone(&table);
        let nb = Arc::clone(&next_blk);
        let alloc_set = Arc::clone(&allocated);
        let rec_vec = Arc::clone(&recovered);
        handles.push(thread::spawn(move || {
            let mut tok = LockToken::root();
            let mut local_rec = Vec::new();
            for iter in 0..iters {
                let loc = locs[((tid + iter) as usize) % locs.len()];
                if let Some(ticket) = tbl.page_room(loc, iter * 100 + tid, &mut tok) {
                    let mut batch = [0u32; 8];
                    for slot in &mut batch {
                        *slot = nb.fetch_add(1, Ordering::AcqRel);
                    }
                    let kept = tbl.page_fill(ticket, &batch, iter * 100 + tid, &mut tok);
                    if let Ok(mut aset) = alloc_set.lock() {
                        for &b in &batch[..kept] {
                            assert!(aset.insert(b));
                        }
                    }
                }
                if let Some(blk) = tbl.page_pop(loc) {
                    local_rec.push(blk);
                }
            }
            if let Ok(mut r) = rec_vec.lock() {
                r.extend(local_rec);
            }
        }));
    }

    // evictor threads hammering `evict_and_retire`
    for _ in 0..helpers {
        let tbl = Arc::clone(&table);
        let stop_flag = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let mut tok = LockToken::root();
            let mut i = 0usize;
            while !stop_flag.load(Ordering::Acquire) {
                let loc = locs[i % locs.len()];
                let _ = tbl.evict_and_retire(loc, &mut tok);
                i += 1;
                thread::yield_now();
            }
        }));
    }

    // orphan-sweep drainer threads hammering `drain_leased_pages` + `drain_retired_pages`
    for _ in 0..helpers {
        let tbl = Arc::clone(&table);
        let rec_vec = Arc::clone(&recovered);
        let stop_flag = Arc::clone(&stop);
        handles.push(thread::spawn(move || {
            let mut tok = LockToken::root();
            let mut local_rec = Vec::new();
            let mut i = 0usize;
            while !stop_flag.load(Ordering::Acquire) {
                let loc = locs[i % locs.len()];
                let mut buf = [0u32; LEASE_PAGES];
                let n = tbl.drain_leased_pages(loc, &mut buf, &mut tok);
                local_rec.extend_from_slice(&buf[..n]);
                while let Some(rn) = tbl.drain_retired_pages(loc, &mut buf, &mut tok) {
                    local_rec.extend_from_slice(&buf[..rn]);
                }
                i += 1;
                thread::yield_now();
            }
            if let Ok(mut r) = rec_vec.lock() {
                r.extend(local_rec);
            }
        }));
    }

    // Wait for writers to finish, then stop evictors/drainers.
    for h in handles.drain(..writers) {
        assert!(h.join().is_ok());
    }
    stop.store(true, Ordering::Release);
    for h in handles {
        assert!(h.join().is_ok());
    }

    // Final quiescent drain of both locators.
    let mut tok = LockToken::root();
    let mut final_rec = Vec::new();
    for loc in locs {
        let mut buf = [0u32; LEASE_PAGES];
        let n = table.drain_leased_pages(loc, &mut buf, &mut tok);
        final_rec.extend_from_slice(&buf[..n]);
        while let Some(rn) = table.drain_retired_pages(loc, &mut buf, &mut tok) {
            final_rec.extend_from_slice(&buf[..rn]);
        }
    }

    let alloc_set = match allocated.lock() {
        Ok(g) => g.clone(),
        Err(e) => panic!("allocated lock poisoned: {e}"),
    };
    let mut all_rec = match recovered.lock() {
        Ok(g) => g.clone(),
        Err(e) => panic!("recovered lock poisoned: {e}"),
    };
    all_rec.extend(final_rec);

    // Every allocated page must be recovered ONCE AND ONLY ONCE!
    let mut seen_rec = HashSet::with_capacity(all_rec.len());
    for blk in all_rec {
        assert!(
            seen_rec.insert(blk),
            "DOUBLE FREE detected: block {blk} recovered twice!"
        );
    }
    assert_eq!(
        seen_rec,
        alloc_set,
        "page accounting mismatch: allocated={} recovered={}",
        alloc_set.len(),
        seen_rec.len()
    );
}

#[test]
fn tid_lease_dynamic_overflow_and_floor_tracking() {
    let tid = TidLeaseTable::new();
    let loc = RelFileLocator::new(1663, 7, 777);
    let mut tok = LockToken::root();

    // Acquire more than SIFT_TID_PER_SHARD (32) leases on the SAME locator to force dynamic overflow.
    let mut handles = Vec::new();
    for i in 0..(SIFT_TID_PER_SHARD + 20) {
        let Some(h) = tid.acquire(i as u32, loc) else {
            panic!("failed to acquire TID lease #{i}");
        };
        tid.set_lo(h, 100 + i as u64);
        handles.push(h);
    }
    assert!(tid.dynamic_chunk_count() >= 1);
    assert!(handles.iter().any(|h| h.is_dynamic()));

    // Floor must equal minimum `lo` (100) across both inline and dynamic chunks.
    assert_eq!(tid.floor(loc, 500, u64::MAX, &tok), 100);

    // Mark the lowest handle (lo = 100) idle -> floor scan reclaims it and advances floor to 101!
    let lowest = handles.remove(0);
    tid.mark_idle(lowest);
    assert_eq!(tid.floor(loc, 500, u64::MAX, &tok), 101);
    assert!(!tid.wake(lowest));

    // Unleased writer forces floor to 0 until it leaves.
    tid.unleased_delta(loc, 1, &mut tok);
    assert_eq!(tid.floor(loc, 500, u64::MAX, &tok), 0);
    tid.unleased_delta(loc, -1, &mut tok);
    assert_eq!(tid.floor(loc, 500, u64::MAX, &tok), 101);

    // Release all leases -> floor reaches next_vblock.
    for h in handles {
        tid.release(h);
    }
    assert_eq!(tid.floor(loc, 500, u64::MAX, &tok), 500);
}
