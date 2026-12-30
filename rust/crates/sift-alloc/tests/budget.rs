use std::sync::{Arc, Barrier};
use std::thread;

use sift_alloc::{Budget, BudgetVec, Charge, Full, SharedBudget, Source};

const KB: usize = 1024;

fn random(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed as usize
}

#[test]
fn charge_grows_shrinks_and_gives_back() {
    let budget = Budget::new(100);
    let mut a = budget.charge(60).unwrap();
    assert_eq!(budget.charge(41).unwrap_err(), Full { needed: 41, free: 40 });
    assert_eq!(a.grow(41), Err(Full { needed: 41, free: 40 }));
    assert_eq!((a.bytes(), budget.used()), (60, 60));
    a.grow(40).unwrap();
    a.shrink_to(10);
    a.shrink_to(50);
    assert_eq!((a.bytes(), budget.used(), budget.peak()), (10, 10, 100));
    drop(a);
    assert_eq!((budget.used(), budget.peak(), budget.limit()), (0, 100, 100));
}

#[test]
fn sizes_near_the_end_of_the_address_space_are_full() {
    let budget = Budget::new(usize::MAX);
    let _held = budget.charge(1).unwrap();
    assert_eq!(budget.charge(usize::MAX).unwrap_err(), Full { needed: usize::MAX, free: usize::MAX - 1 });
    let mut values = BudgetVec::<u64>::new(&budget).unwrap();
    assert!(values.reserve(usize::MAX).is_err());
    assert_eq!(budget.used(), 1);
}

#[test]
fn a_share_keeps_its_minimum_and_uses_what_others_leave_free() {
    let query = Budget::new(1000 * KB);
    let (groups, spill) = (query.share(100 * KB).unwrap(), query.share(200 * KB).unwrap());
    assert_eq!(query.used(), 300 * KB);
    let held = groups.charge(800 * KB).unwrap();
    assert_eq!(groups.charge(1).unwrap_err().free, 0);
    let mut buffer = spill.charge(200 * KB).unwrap();
    assert!(buffer.grow(1).is_err());
    assert_eq!([&groups, &spill].into_iter().max_by_key(|share| share.used()).unwrap().used(), 800 * KB);
    drop(held);
    buffer.grow(600 * KB).unwrap();
    assert!(query.share(300 * KB).is_err());
    drop((buffer, groups, spill));
    assert_eq!((query.used(), query.peak()), (0, 1000 * KB));
}

/// An error of PostgreSQL jumps over the destructors of the frames it leaves.
#[test]
fn dropping_a_budget_gives_back_what_forgotten_charges_hold() {
    let shared = Arc::new(SharedBudget::new(1000 * KB));
    let query = Budget::drawing(1000 * KB, 0, shared.clone()).unwrap();
    let share = query.share(10 * KB).unwrap();
    std::mem::forget(share.charge(300 * KB).unwrap());
    let mut late = query.charge(100 * KB).unwrap();
    std::mem::forget(share);
    assert!(shared.used() >= 400 * KB);
    drop(query);
    assert_eq!(shared.used(), 0);
    assert_eq!(late.grow(1), Err(Full { needed: 1, free: 0 }));
    drop(late);
    assert_eq!(shared.used(), 0);
}

#[derive(Debug, Default)]
struct Counting(std::sync::atomic::AtomicUsize);

impl Source for Counting {
    fn take(&self, _: usize) -> Result<(), Full> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn give(&self, _: usize) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn small_changes_reach_the_source_in_steps() {
    let source = Arc::new(Counting::default());
    let budget = Budget::drawing(64 * KB * KB, 0, source.clone()).unwrap();
    let mut charge = budget.charge(0).unwrap();
    for _ in 0..10_000 {
        charge.grow(100).unwrap();
        charge.shrink_to(charge.bytes() - 50);
    }
    drop((charge, budget));
    let calls = source.0.load(std::sync::atomic::Ordering::Relaxed);
    assert!(calls < 25, "{calls} calls for 500 kB");
}

#[test]
fn vector_charges_both_blocks_while_it_grows() {
    let budget = Budget::new(100 * 8);
    let mut values = BudgetVec::new(&budget).unwrap();
    for i in 0..40u64 {
        values.push(i).unwrap();
        assert_eq!(budget.used(), values.capacity() * 8);
    }
    assert_eq!(values.capacity(), 64);
    values.truncate(40);
    assert_eq!(values.extend_from_slice(&[7; 25]), Err(Full { needed: 65 * 8, free: 36 * 8 }));
    assert_eq!((values.len(), values[39], budget.used()), (40, 39, 64 * 8));
    values.release();
    assert_eq!((values.len(), values.capacity(), budget.used()), (0, 0, 0));
    values.resize(100, 3).unwrap();
    assert!(values.iter().all(|&v| v == 3));
    values.clear();
    assert_eq!((values.len(), values.capacity()), (0, 100));
}

#[test]
fn vector_takes_the_exact_size_when_twice_as_much_does_not_fit() {
    let budget = Budget::new(150);
    let mut values = BudgetVec::new(&budget).unwrap();
    values.extend_from_slice(&[1u8; 60]).unwrap();
    values.push(2).unwrap();
    assert_eq!((values.capacity(), budget.used(), budget.peak()), (61, 61, 121));
}

#[test]
fn vector_grows_by_the_exact_size_asked_for() {
    let budget = Budget::new(1000);
    let mut values = BudgetVec::collect(&budget, 10, 0..10u8).unwrap();
    values.reserve_exact(3).unwrap();
    assert_eq!((values.capacity(), budget.used()), (13, 13));
    assert!(BudgetVec::collect(&budget, 1000, 0..1u8).is_err());
    assert!(BudgetVec::collect(&budget, 0, (0..2000).map(|_| 0u8)).is_err());
    assert_eq!(budget.used(), 13);
}

#[test]
fn values_leave_a_vector_without_new_memory() {
    let budget = Budget::new(6);
    let mut values = BudgetVec::collect(&budget, 6, 0..6u8).unwrap();
    values.retain_mask(&[true, false, true, true, false, true]);
    assert_eq!(*values, [0, 2, 3, 5]);
    assert_eq!(values.swap_remove(1), 2);
    assert_eq!((&*values, values.capacity()), (&[0, 5, 3][..], 6));
}

#[test]
fn a_vector_beside_another_draws_from_its_budget() {
    let budget = Budget::new(20);
    let values = BudgetVec::collect(&budget, 4, 0..4u8).unwrap();
    let wide = values.beside(4, values.iter().map(|&value| u32::from(value))).unwrap();
    assert_eq!((&*wide, budget.used()), (&[0, 1, 2, 3][..], 20));
    assert!(values.beside(1, [0u8]).is_err());
}

/// Workers with shares of their own, against a model that only adds up: the limit holds at every moment and all comes back.
#[test]
fn workers_never_exceed_the_shared_budget() {
    const LIMIT: usize = 4 * KB * KB;
    let shared = Arc::new(SharedBudget::new(LIMIT));
    let started = Barrier::new(8);
    let full = thread::scope(|scope| {
        let workers: Vec<_> = (1..=8u64)
            .map(|worker| {
                let (shared, started) = (shared.clone(), &started);
                scope.spawn(move || {
                    let (mut seed, mut full) = (worker.wrapping_mul(0x9E37_79B9_7F4A_7C15), 0);
                    let own = Budget::drawing(LIMIT, 64 * KB, shared.clone()).unwrap();
                    let shares = [own.share(16 * KB).unwrap(), own.share(0).unwrap()];
                    started.wait();
                    let mut held: Vec<Charge> = Vec::new();
                    for _ in 0..20_000 {
                        match random(&mut seed) % 4 {
                            0 if !held.is_empty() => drop(held.swap_remove(random(&mut seed) % held.len())),
                            1 if !held.is_empty() => {
                                let at = random(&mut seed) % held.len();
                                let bytes = held[at].bytes();
                                held[at].shrink_to(bytes / 2);
                            }
                            _ => match shares[random(&mut seed) % 2].charge(random(&mut seed) % (40 * KB)) {
                                Ok(charge) => held.push(charge),
                                Err(_) => {
                                    full += 1;
                                    held.truncate(held.len() / 2);
                                }
                            },
                        }
                        let charged: usize = held.iter().map(Charge::bytes).sum();
                        assert_eq!(charged, shares[0].used() + shares[1].used());
                        assert!(own.used() >= charged && shared.used() >= own.used());
                        assert!(shared.used() <= LIMIT);
                    }
                    full
                })
            })
            .collect();
        workers.into_iter().map(|worker| worker.join().unwrap()).sum::<usize>()
    });
    assert!(full > 0, "the budget was never full");
    assert_eq!(shared.used(), 0);
    assert!(shared.peak() <= LIMIT && shared.peak() > LIMIT / 2);
}
