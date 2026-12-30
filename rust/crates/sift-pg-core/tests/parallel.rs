use sift_pg_core::sys::runtime::shm_morsel::*;
use sift_pg_core::sys::runtime::shm_par::*;
use std::mem::{MaybeUninit, offset_of};
use std::sync::atomic::{AtomicPtr, Ordering};

#[test]
fn compact_queue_claims_only_nonempty_parts() {
    const LEN: usize = offset_of!(CMorselQueue, part_start) + 6 * 4;
    #[repr(align(256))]
    struct Storage([MaybeUninit<u8>; 128 + LEN]);
    let mut storage = Storage([MaybeUninit::uninit(); 128 + LEN]);
    let queue = storage.0[128..].as_mut_ptr().cast();
    let parts = [0, 5, 0, 3, 0];
    let weights = [0, 1, 0, 9, 0];
    let mut claimed = Vec::new();
    unsafe {
        assert!(sift_rs_morsel_init_weighted(
            queue,
            5,
            parts.as_ptr(),
            weights.as_ptr(),
            4
        ));
        let mut out = MaybeUninit::uninit();
        while sift_morsel_claim(queue, 0, out.as_mut_ptr()) {
            let m = out.assume_init();
            claimed.extend((m.first..m.first + m.n).map(|i| (m.part, i)));
        }
        assert_eq!(sift_morsel_drain(queue), 0);
        sift_morsel_theta_raise(queue, 10);
        sift_morsel_theta_raise(queue, 9);
        assert_eq!(sift_morsel_theta_load(queue), 10);
    }
    claimed.sort_unstable();
    assert_eq!(
        claimed,
        [
            (1, 0),
            (1, 1),
            (1, 2),
            (1, 3),
            (1, 4),
            (3, 0),
            (3, 1),
            (3, 2)
        ]
    );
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
                    let err = CShmErr {
                        code: id,
                        arg0: id,
                        arg1: id,
                        hint: std::ptr::null(),
                        msg: [id as u8; 96],
                    };
                    barrier.wait();
                    unsafe { sift_errlatch_post(shared.load(Ordering::Relaxed), &err) }
                        .then_some(id)
                })
            })
            .collect();
        let winners: Vec<_> = handles
            .into_iter()
            .filter_map(|h| h.join().unwrap())
            .collect();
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
    #[repr(align(256))]
    struct Storage([MaybeUninit<u8>; 4608]);
    let mut storage = Storage([MaybeUninit::uninit(); 4608]);
    let queue = storage.0.as_mut_ptr().cast();
    let parts = [0, 123, 1, 0, 391, 65, 0];
    let weights = [0, 1000, 1, 0, 30, 0, 0];
    for participants in [1, 2, 7, 32, 65] {
        for work in [std::ptr::null(), weights.as_ptr()] {
            unsafe {
                assert!(sift_rs_morsel_init_weighted(
                    queue,
                    parts.len() as u32,
                    parts.as_ptr(),
                    work,
                    participants
                ));
                with_morsel_queue(queue, |q| {
                    let counts = [const { std::sync::atomic::AtomicU32::new(0) }; 580];
                    std::thread::scope(|scope| {
                        for worker in 0..4 {
                            let (q, counts) = (&q, &counts);
                            scope.spawn(move || {
                                while let Some(m) = q.claim(worker) {
                                    let part = m.part as usize;
                                    assert!(m.n > 0 && m.first + m.n <= parts[part]);
                                    let start = (q.part_start[part] + m.first) as usize;
                                    for count in &counts[start..start + m.n as usize] {
                                        count.fetch_add(1, Ordering::Relaxed);
                                    }
                                }
                            });
                        }
                    });
                    assert!(counts.iter().all(|c| c.load(Ordering::Relaxed) == 1));
                });
            }
        }
    }
}

#[test]
fn drain_and_claims_split_every_granule_once() {
    #[repr(align(256))]
    struct Storage([MaybeUninit<u8>; 4608]);
    let mut storage = Storage([MaybeUninit::uninit(); 4608]);
    let queue = storage.0.as_mut_ptr().cast();
    let parts = [4096, 0, 8192, 1];
    for _ in 0..50 {
        unsafe {
            assert!(sift_rs_morsel_init_weighted(
                queue,
                parts.len() as u32,
                parts.as_ptr(),
                std::ptr::null(),
                4
            ));
            with_morsel_queue(queue, |q| {
                let barrier = std::sync::Barrier::new(4);
                let taken: u32 = std::thread::scope(|scope| {
                    let (q, barrier) = (&q, &barrier);
                    let handles: Vec<_> = (0..4)
                        .map(|worker| {
                            scope.spawn(move || {
                                barrier.wait();
                                if worker == 0 {
                                    return q.claim(0).map_or(0, |m| m.n) + q.drain();
                                }
                                std::iter::from_fn(|| q.claim(worker)).map(|m| m.n).sum()
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().unwrap()).sum()
                });
                assert_eq!(taken, parts.iter().sum::<u32>());
                assert_eq!(q.claim(0), None);
            });
        }
    }
}

#[test]
fn queue_rejects_more_granules_than_a_cursor_holds() {
    #[repr(align(256))]
    struct Storage([MaybeUninit<u8>; 4608]);
    let mut storage = Storage([MaybeUninit::uninit(); 4608]);
    let parts = [u32::MAX, 1];
    let queue = storage.0.as_mut_ptr().cast();
    assert!(!unsafe {
        sift_rs_morsel_init_weighted(queue, 2, parts.as_ptr(), std::ptr::null(), 2)
    });
}
