use sift_pg_core::sys::runtime::shm_morsel::*;
use sift_pg_core::sys::runtime::shm_par::*;
use sift_shm::morsel::{MorselHead, atomic_raise_u64};
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

/// A queue in the tail of a segment that ends with its last part start, over bytes of an earlier use.
#[repr(align(256))]
struct Segment<const LEN: usize>([u8; LEN]);

const fn end_of(n_parts: u32) -> usize {
    128 + MorselHead::size_for(n_parts)
}

impl<const LEN: usize> Segment<LEN> {
    const fn dirty() -> Self {
        Self([0xA5; LEN])
    }

    fn head(&mut self) -> *mut MorselHead {
        self.0[128..].as_mut_ptr().cast()
    }
}

#[test]
fn compact_queue_claims_only_nonempty_parts() {
    let mut segment = Segment::<{ end_of(5) }>::dirty();
    let head = segment.head();
    let queue = unsafe { morsel_queue_sized(head, 5) };
    assert!(queue.init(&[0, 5, 0, 3, 0], Some(&[0, 1, 0, 9, 0]), 4));
    let mut claimed = Vec::new();
    let mut out = MaybeUninit::uninit();
    while unsafe { sift_morsel_claim(head, 0, out.as_mut_ptr()) } {
        let m = unsafe { out.assume_init() };
        claimed.extend((m.first..m.first + m.n).map(|i| (m.part, i)));
    }
    assert_eq!(queue.drain(), 0);
    atomic_raise_u64(queue.topn_theta(), 10);
    atomic_raise_u64(queue.topn_theta(), 9);
    assert_eq!(queue.topn_theta().load(Ordering::Relaxed), 10);
    claimed.sort_unstable();
    assert_eq!(claimed, [(1, 0), (1, 1), (1, 2), (1, 3), (1, 4), (3, 0), (3, 1), (3, 2)]);
}

#[test]
fn one_writer_publishes_a_complete_error() {
    let mut latch = MaybeUninit::<CShmErrLatch>::uninit();
    let ptr = latch.as_mut_ptr();
    unsafe { sift_errlatch_init(ptr) };
    let shared = AtomicPtr::new(ptr);
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (1..=8)
            .map(|id| {
                let barrier = &barrier;
                let shared = &shared;
                scope.spawn(move || {
                    let err = CShmErr { code: id, arg0: id, arg1: id, hint: std::ptr::null(), msg: [id as u8; 96] };
                    barrier.wait();
                    unsafe { sift_errlatch_post(shared.load(Ordering::Relaxed), &err) }.then_some(id)
                })
            })
            .collect();
        let winners: Vec<_> = handles.into_iter().filter_map(|h| h.join().unwrap()).collect();
        assert_eq!(winners.len(), 1);
        let mut out = MaybeUninit::uninit();
        let err = unsafe {
            assert!(sift_errlatch_get(ptr, out.as_mut_ptr()));
            out.assume_init()
        };
        assert_eq!(err.code, winners[0]);
        assert_eq!(err.msg, [err.code as u8; 96]);
    });
}

#[test]
fn workers_claim_each_granule_once_across_lane_counts() {
    let parts = [0, 123, 1, 0, 391, 65, 0];
    let mut segment = Segment::<{ end_of(7) }>::dirty();
    let queue = unsafe { morsel_queue_sized(segment.head(), 7) };
    for participants in [1, 2, 7, 32, 65] {
        for work in [None, Some([0, 1000, 1, 0, 30, 0, 0].as_slice())] {
            assert!(queue.init(&parts, work, participants));
            let counts = [const { AtomicU32::new(0) }; 580];
            std::thread::scope(|scope| {
                for worker in 0..4 {
                    let counts = &counts;
                    scope.spawn(move || {
                        while let Some(m) = queue.claim(worker) {
                            assert!(m.n > 0 && m.first + m.n <= parts[m.part as usize]);
                            let start = (queue.start_of(m.part) + m.first) as usize;
                            for count in &counts[start..start + m.n as usize] {
                                count.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    });
                }
            });
            assert!(counts.iter().all(|c| c.load(Ordering::Relaxed) == 1));
        }
    }
}

#[test]
fn drain_and_claims_split_every_granule_once() {
    let parts = [4096, 0, 8192, 1];
    let mut segment = Segment::<{ end_of(4) }>::dirty();
    let queue = unsafe { morsel_queue_sized(segment.head(), 4) };
    for _ in 0..50 {
        assert!(queue.init(&parts, None, 4));
        let barrier = std::sync::Barrier::new(4);
        let taken: u32 = std::thread::scope(|scope| {
            let barrier = &barrier;
            let handles: Vec<_> = (0..4)
                .map(|worker| {
                    scope.spawn(move || {
                        barrier.wait();
                        if worker == 0 {
                            return queue.claim(0).map_or(0, |m| m.n) + queue.drain();
                        }
                        std::iter::from_fn(|| queue.claim(worker)).map(|m| m.n).sum()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert_eq!(taken, parts.iter().sum::<u32>());
        assert_eq!(queue.claim(0), None);
    }
}

#[test]
fn queue_rejects_more_granules_than_a_cursor_holds() {
    let mut segment = Segment::<{ end_of(2) }>::dirty();
    let queue = unsafe { morsel_queue_sized(segment.head(), 2) };
    assert!(!queue.init(&[u32::MAX, 1], None, 2));
}
