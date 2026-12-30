//! Reservation of chunk space by concurrent participants.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_agg_exec::par::chunk_pool::{ChunkPool, NO_CHUNK, head_chunk, head_word, reserve};

#[test]
fn reserve_fills_a_chunk_and_reports_the_full_one() {
    let head = AtomicU64::new(head_word(NO_CHUNK, 0));
    assert_eq!(reserve(&head, 8, 64), Err(NO_CHUNK));
    head.store(head_word(3, 0), Ordering::Relaxed);
    assert_eq!(reserve(&head, 40, 64), Ok((3, 0)));
    assert_eq!(reserve(&head, 24, 64), Ok((3, 40)));
    assert_eq!(reserve(&head, 1, 64), Err(3));
    assert_eq!(head_chunk(head.load(Ordering::Relaxed)), 3);
}

#[test]
fn concurrent_reservations_never_overlap() {
    let head = AtomicU64::new(head_word(0, 0));
    let mut taken: Vec<u32> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..4)
            .map(|_| s.spawn(|| core::iter::from_fn(|| reserve(&head, 8, 800).ok()).collect::<Vec<_>>()))
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap()).map(|(_, at)| at).collect()
    });
    taken.sort_unstable();
    assert_eq!(taken, (0..100).map(|i| i * 8).collect::<Vec<_>>());
}

#[test]
fn participants_take_every_chunk_once() {
    for (max, participants) in [(10, 3), (128, 4), (131, 4), (1, 1), (0, 2)] {
        let next_free = AtomicU32::new(0);
        let mut pools: Vec<_> = (0..participants).map(|_| ChunkPool::default()).collect();
        let mut taken = Vec::new();
        loop {
            let before = taken.len();
            taken.extend(pools.iter_mut().filter_map(|p| p.take(&next_free, max, participants)));
            if taken.len() == before {
                break;
            }
        }
        taken.sort_unstable();
        assert_eq!(taken, (0..max).collect::<Vec<_>>());
    }
}
