use core::sync::atomic::{AtomicUsize, Ordering};
use sift_bm25::parallel::{Slot, Stored};
type Board = sift_bm25::parallel::Board<()>;
use std::thread;

#[test]
fn work_is_handed_out_once() {
    let board = Board::new(2, 100);
    let ranges: Vec<_> = core::iter::from_fn(|| board.next_range()).collect();
    assert_eq!((ranges[0].clone(), ranges.last().cloned()), (0..12, Some(96..100)));
    assert!(ranges.windows(2).all(|pair| pair[0].end == pair[1].start));

    let board = Board::new(2, 0);
    assert_eq!(board.next_range(), None);
    let board = Board::new(3, 0);
    assert_eq!((board.next_units(10), board.units_claimed(10)), (Some(0..1), 1));
    let board = Board::new(3, 0);
    assert_eq!((board.next_task(1), board.next_task(1)), (Some(0), None));
}

#[test]
fn threads_share_all_the_work() {
    let (board, done) = (Board::new(4, 5000), AtomicUsize::new(0));
    let emitters: usize = thread::scope(|scope| {
        let work = || {
            board.attach();
            while let Some(range) = board.next_range() {
                board.raise_theta(range.end as f32);
                done.fetch_add(range.len(), Ordering::Relaxed);
            }
            usize::from(board.finish())
        };
        let threads: Vec<_> = (0..4).map(|_| scope.spawn(work)).collect();
        threads.into_iter().filter_map(|thread| thread.join().ok()).sum()
    });
    assert_eq!((done.into_inner(), board.theta(), emitters), (5000, 5000.0, 1));
}

#[test]
fn a_late_participant_has_no_slot() {
    let board = Board::new(2, 0);
    assert_eq!((board.attach(), board.finish()), (Some(0), true));
    assert_eq!((board.attach(), board.attached()), (None, 1));
}

#[test]
fn the_last_participant_emits() {
    let board = Board::new(2, 0);
    assert_eq!((board.attach(), board.attach()), (Some(0), Some(1)));
    assert_eq!((board.finish(), board.finish()), (false, true));
}

#[test]
fn the_threshold_only_rises() {
    let board = Board::new(1, 0);
    assert_eq!(board.theta(), f32::NEG_INFINITY);
    for (raised, theta) in [(-2.5, -2.5), (-3.0, -2.5), (0.0, 0.0), (1.5, 1.5), (1.25, 1.5)] {
        board.raise_theta(raised);
        assert_eq!(board.theta(), theta);
    }
}

#[test]
fn one_participant_makes_a_shared_value() {
    let board = Board::new(2, 0);
    assert_eq!((board.units.claim(), board.units.claim()), (true, false));
    assert!(board.units.get().is_none());
    board.units.publish(Stored::new(64, 3));
    assert_eq!(board.units.get().map(|units| (units.at, units.len)), Some((64, 3)));
}

#[test]
fn a_chunk_stays_until_it_is_taken() {
    let slot = Slot::default();
    assert!(slot.offered().is_none());
    slot.offer(Stored::new(8, 2));
    assert_eq!(slot.offered().flatten().map(|chunk| chunk.len), Some(2));
    assert!(slot.waits_for_emitter());
    slot.take();
    assert!(!slot.waits_for_emitter() && slot.offered().is_none());
    slot.offer(Stored::new(8, 1));
    slot.end();
    slot.take();
    assert!(slot.offered().is_some_and(|chunk| chunk.is_none()));
}
