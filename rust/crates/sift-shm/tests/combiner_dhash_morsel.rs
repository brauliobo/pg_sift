//! Multi-threaded stress & behavioral tests for `WaitListCombiner`, `ShmDHash`,
//! `MorselQueue`, `MemAdmission`, `ExitHookRegistry`, `StructEpochTable`, and `ManifestBus`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use sift_shm::{
    AdmitState, COMB_MAX_SLOTS, CombBatch, CombOps, CombOutcome, ExitHookRegistry, LockToken,
    ManifestBus, MemAdmission, MorselQueue, RelFileLocator, ShmDHash, StdShmHost, StructEpochTable,
    WaitListCombiner, morsel_run,
};

#[derive(Debug)]
struct GroupReq {
    group: u32,
    delta: u64,
}

struct GroupSumOps {
    unlocked: bool,
    group_totals: [AtomicU64; 4],
    batches_applied: AtomicUsize,
}

impl GroupSumOps {
    fn new(unlocked: bool) -> Self {
        Self {
            unlocked,
            group_totals: core::array::from_fn(|_| AtomicU64::new(0)),
            batches_applied: AtomicUsize::new(0),
        }
    }
}

impl CombOps<GroupReq> for GroupSumOps {
    fn same_group(&self, lead: &GroupReq, other: &GroupReq) -> bool {
        lead.group == other.group
    }

    fn apply(&self, batch: CombBatch<'_, GroupReq>) {
        let g = batch[0].req.group as usize;
        let mut sum = 0u64;
        for item in batch {
            assert_eq!(item.req.group as usize, g);
            sum += item.req.delta;
        }
        let prev = self.group_totals[g].fetch_add(sum, Ordering::AcqRel);
        for (i, item) in batch.iter().enumerate() {
            item.hdr
                .set_outcome(batch.len() as u32, prev + i as u64 + 1);
            item.hdr.mark_applied();
        }
        self.batches_applied.fetch_add(1, Ordering::Relaxed);
    }

    fn max_batch(&self) -> usize {
        16
    }

    fn apply_unlocked(&self) -> bool {
        self.unlocked
    }
}

fn run_combiner_stress(unlocked: bool) {
    let comb = Arc::new(WaitListCombiner::<GroupReq>::new(0));
    let host = Arc::new(StdShmHost::new(64));
    let ops = Arc::new(GroupSumOps::new(unlocked));

    let threads = if cfg!(miri) { 4u32 } else { 8 };
    let iters = if cfg!(miri) { 16u32 } else { 200 };
    let mut handles = Vec::new();
    for tid in 0..threads {
        let c = Arc::clone(&comb);
        let h = Arc::clone(&host);
        let o = Arc::clone(&ops);
        handles.push(thread::spawn(move || {
            for i in 0..iters {
                let group = (tid + i) % 4;
                let outcome = c.submit(h.as_ref(), o.as_ref(), GroupReq { group, delta: 1 });
                assert!(matches!(outcome, CombOutcome::Completed { result, .. } if result >= 1));
            }
        }));
    }
    for h in handles {
        assert!(h.join().is_ok());
    }

    let grand_total: u64 = ops
        .group_totals
        .iter()
        .map(|a| a.load(Ordering::Acquire))
        .sum();
    assert_eq!(grand_total, u64::from(threads * iters));
    assert_eq!(comb.pool().free_count(), COMB_MAX_SLOTS);
}

#[test]
fn combiner_multithreaded_stress_locked_and_unlocked() {
    run_combiner_stress(false);
    run_combiner_stress(true);
}

#[test]
fn dhash_multithreaded_growth_pins_and_delete_if() {
    let map = Arc::new(ShmDHash::<u64, u64>::new());
    let mut handles = Vec::new();

    let threads = if cfg!(miri) { 3u64 } else { 6 };
    let per_thread = if cfg!(miri) { 50u64 } else { 500 };
    let expected = (threads * per_thread) as usize;
    for t in 0..threads {
        let m = Arc::clone(&map);
        handles.push(thread::spawn(move || {
            let mut tok = LockToken::root();
            for i in 0..per_thread {
                let key = t * 1000 + i;
                let _ = m.mutate(
                    key,
                    true,
                    &mut tok,
                    || 0,
                    |v, created| {
                        assert!(created);
                        *v = key * 2;
                    },
                );
                assert_eq!(m.lookup_copy(&key, &tok), Some(key * 2));
            }
        }));
    }
    for h in handles {
        assert!(h.join().is_ok());
    }

    let mut tok = LockToken::root();
    assert_eq!(map.len(&tok), expected);

    // Pin an entry, delete it concurrently from the table, and prove the pin keeps it readable.
    let (pin, created) = map.pin_or_insert(42, &mut tok, || 999);
    assert!(!created);
    assert_eq!(*pin, 84);
    assert_eq!(pin.refcount(), 2);
    assert!(map.delete(&42, &mut tok));
    assert_eq!(map.lookup_copy(&42, &tok), None);
    assert_eq!(*pin, 84);
    assert_eq!(pin.refcount(), 1);
    drop(pin);

    // Delete all odd keys via `delete_if`.
    let removed = map.delete_if(&mut tok, |k, _| k % 2 == 1);
    assert!(removed > 0);
    assert!(map.len(&tok) < expected);

    // Capped insert keeps shard bounded.
    let capped = ShmDHash::<u64, u64>::new();
    let cap_iters = if cfg!(miri) { 100u64 } else { 500 };
    for k in 0..cap_iters {
        capped.insert_capped(k, 4, &mut tok, || k, |v, _| *v = k);
    }
    assert!(capped.len(&tok) <= 64 * 4);
}

#[test]
fn morsel_queue_multithreaded_stealing_and_theta_monotonicity() {
    assert_eq!(morsel_run(1000, 4), 8);
    assert_eq!(morsel_run(16, 4), 1);
    assert_eq!(morsel_run(48, 4), 2);

    let granules = [120u32, 0, 85, 310, 45, 200];
    let work = [1200u64, 0, 8500, 310, 450, 2000];
    let total: u32 = granules.iter().sum();

    let queue = match MorselQueue::new_weighted(&granules, Some(&work), 8) {
        Ok(q) => Arc::new(q),
        Err(e) => panic!("failed to create MorselQueue: {e}"),
    };
    let claimed = Arc::new(Mutex::new(HashSet::<(u32, u32)>::new()));
    let stolen_count = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for p in 0..8u32 {
        let q = Arc::clone(&queue);
        let c = Arc::clone(&claimed);
        let st = Arc::clone(&stolen_count);
        handles.push(thread::spawn(move || {
            let mut local = Vec::new();
            while let Some(m) = q.claim(p) {
                assert!(m.n >= 1);
                if m.stolen {
                    st.fetch_add(1, Ordering::Relaxed);
                }
                q.theta_raise(u64::from(m.part) * 1000 + u64::from(m.first));
                for off in 0..m.n {
                    local.push((m.part, m.first + off));
                }
            }
            if let Ok(mut guard) = c.lock() {
                for pair in local {
                    assert!(guard.insert(pair), "duplicate granule claimed: {pair:?}");
                }
            }
        }));
    }
    for h in handles {
        assert!(h.join().is_ok());
    }

    let seen = match claimed.lock() {
        Ok(g) => g.len(),
        Err(e) => panic!("claimed lock poisoned: {e}"),
    };
    assert_eq!(seen as u32, total);
    assert_eq!(queue.active_mask(), 0);
    assert_eq!(queue.drain(), 0);
    assert!(queue.theta_load() > 0);
}

#[test]
fn budget_exit_hooks_epoch_and_manifest_bus() {
    // Memory admission 80% spill / 100% deny
    let adm = MemAdmission::new(1000);
    assert_eq!(adm.pressure(799), AdmitState::Ok);
    assert_eq!(adm.pressure(800), AdmitState::Spill);
    assert_eq!(adm.pressure(1000), AdmitState::Deny);
    assert!(adm.admit(850));
    assert_eq!(adm.spills(), 1);
    assert!(!adm.admit(200));
    assert_eq!(adm.denials(), 1);
    adm.release(500);
    assert_eq!(adm.used(), 350);

    // Multiplexed LIFO exit hooks: non-DSA LIFO -> exiting=true -> DSA LIFO -> credit return
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let reg = Arc::new(ExitHookRegistry::new());
    let l1 = Arc::clone(&log);
    assert!(reg.register_before_exit(1, move |_| {
        if let Ok(mut g) = l1.lock() {
            g.push("before_1");
        }
    }));
    let l2 = Arc::clone(&log);
    assert!(reg.register_before_exit(2, move |_| {
        if let Ok(mut g) = l2.lock() {
            g.push("before_2");
        }
    }));
    // Duplicate tag ignored
    assert!(!reg.register_before_exit(2, |_| {}));

    let l3 = Arc::clone(&log);
    let r_check = Arc::clone(&reg);
    assert!(reg.register_dsa_exit(10, move |_| {
        assert!(r_check.is_exiting());
        if let Ok(mut g) = l3.lock() {
            g.push("dsa_1");
        }
    }));
    let l4 = Arc::clone(&log);
    assert!(reg.register_dsa_exit(20, move |_| {
        if let Ok(mut g) = l4.lock() {
            g.push("dsa_2");
        }
    }));
    let l5 = Arc::clone(&log);
    reg.set_credit_return(move |_| {
        if let Ok(mut g) = l5.lock() {
            g.push("credits");
        }
    });
    reg.dispatch(0);
    let order = match log.lock() {
        Ok(g) => g.clone(),
        Err(e) => panic!("log lock poisoned: {e}"),
    };
    assert_eq!(
        order,
        vec!["before_2", "before_1", "dsa_2", "dsa_1", "credits"]
    );

    // Structural epoch RAII guard & wide overflow
    let epochs = StructEpochTable::new(8);
    let loc1 = RelFileLocator::new(1663, 1, 1);
    let e1 = epochs.advance(0);
    assert_eq!(e1, 1);
    let Some(g1) = epochs.enter(0, loc1) else {
        panic!("epoch enter failed");
    };
    assert_eq!(epochs.floor(loc1), 2);
    drop(g1);
    assert_eq!(epochs.floor(loc1), u64::MAX);

    // >8 distinct relations trigger wide fallback
    let mut guards = Vec::new();
    for i in 0..10u32 {
        if let Some(g) = epochs.enter(1, RelFileLocator::new(1663, 1, 100 + i)) {
            guards.push(g);
        }
    }
    assert_eq!(epochs.stats().overflows, 1);
    drop(guards);
    assert_eq!(epochs.active_count(1), 0);

    // Manifest invalidation bus: invalidate_rel vs drop_rel vs invalidate_db
    let bus = ManifestBus::new();
    let inv_cnt = Arc::new(AtomicUsize::new(0));
    let drop_cnt = Arc::new(AtomicUsize::new(0));
    let db_cnt = Arc::new(AtomicUsize::new(0));
    let ic = Arc::clone(&inv_cnt);
    let dc = Arc::clone(&drop_cnt);
    let dbc = Arc::clone(&db_cnt);
    assert!(bus.register_invalidator(
        1,
        Some(Arc::new(move |_| {
            ic.fetch_add(1, Ordering::Relaxed);
        })),
        Some(Arc::new(move |_| {
            dbc.fetch_add(1, Ordering::Relaxed);
        })),
    ));
    assert!(bus.register_drop(
        2,
        Some(Arc::new(move |_| {
            dc.fetch_add(1, Ordering::Relaxed);
        })),
        None,
    ));
    bus.invalidate_rel(loc1);
    assert_eq!(inv_cnt.load(Ordering::Relaxed), 1);
    assert_eq!(drop_cnt.load(Ordering::Relaxed), 0);
    bus.drop_rel(loc1);
    assert_eq!(inv_cnt.load(Ordering::Relaxed), 2);
    assert_eq!(drop_cnt.load(Ordering::Relaxed), 1);
    bus.invalidate_db(1);
    assert_eq!(db_cnt.load(Ordering::Relaxed), 1);
}
