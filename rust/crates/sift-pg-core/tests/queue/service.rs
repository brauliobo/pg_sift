//! Every request that was let in is served within a bound, although urgent work arrives all the time.

use crate::server::{PID, Queue, req};
use sift_host::pg_consts::{
    SIFT_MK_COMPACT_PART, SIFT_MK_DERIVED_REFRESH, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_BUSY, SIFT_MSTEP_DONE,
    SIFT_MSTEP_MORE, SIFT_SKIP_NONE,
};
use sift_maint::maint_shm_consts::{SIFT_ENQ_FULL, SIFT_ENQ_QUEUED};
use sift_maint::sched::Progress;
use sift_maint::sched::request::{CMaintReq, CRefreshPolicy, TIER_P0, TIER_P1};
use sift_maint::sched_abi_types::CMaintLive;
use sift_maint::shm_defer::{
    SIFT_MAINT_FAIR_EVERY, SIFT_MK_COMPACT_L2_UINT as SIFT_MK_COMPACT_L2, SIFT_MK_PEND_DEL_FOLD, SIFT_MK_TAIL_SHRINK,
};

const SECOND: i64 = 1_000_000;
const PREAGG: u32 = 7;

/// A refresh with little to do, which may wait for half an hour.
fn slow_refresh(rel: u32) -> CMaintReq {
    let mut r = req(5, rel, SIFT_MK_DERIVED_REFRESH);
    r.part_key.set_refresh(CRefreshPolicy { dirty: 1, trigger: 100.0, delay_ms: 1_800_000, ..Default::default() });
    r
}

#[test]
fn a_refresh_that_waits_always_says_why() {
    let q = Queue::new(2);
    q.server.busy_dbs.set((5, 5));
    assert_eq!(q.table().enqueue(&slow_refresh(100)), SIFT_ENQ_QUEUED);
    q.wait(1800 * SECOND);
    let mut left = 4;
    let mut run = || {
        let step = |claim: &_| {
            let live = CMaintLive { wal_bytes: 8192, ..CMaintLive::default() };
            q.shared.write().progress(claim, &Progress { phase: PREAGG, done: 1, total: left, bytes: 4096, live });
            left -= 1;
            Ok::<_, ()>(if left > 0 { SIFT_MSTEP_MORE } else { SIFT_MSTEP_DONE })
        };
        let ran = q.table().run(5, 1, step, |_| Ok(false)).map(|(steps, _)| steps);
        (ran, left)
    };
    assert_eq!(run().0, Ok(1));
    let rows = q.table().snapshot().0;
    assert_eq!((rows.len(), rows[0].done, rows[0].bytes_written), (1, 1, 4096));
    let (mut probes, mut left) = (0, 3);
    while left > 0 {
        q.wait(30 * SECOND);
        probes += 1;
        assert!(probes <= 15, "three more steps need at most five probes each");
        let (ran, now_left) = run();
        left = now_left;
        if ran == Ok(0) {
            let rows = q.table().snapshot().0;
            assert_eq!(rows.len(), 1);
            assert!(
                rows[0].last_skip != SIFT_SKIP_NONE || rows[0].not_before != 0 || rows[0].blocker != SIFT_SKIP_NONE
            );
        }
    }
    assert_eq!(q.table().status().stats.claimed, 4);
}

fn claimed_refreshes(q: &Queue) -> usize {
    q.table().snapshot().0.iter().filter(|r| !r.queued && r.kind == SIFT_MK_DERIVED_REFRESH).count()
}

/// Workers of database 5: the first for a P1 request, the second for a P0 one and the third for P1.
fn with_workers(n: usize) -> Queue {
    let q = Queue::new(n as u32);
    for (w, tier) in [TIER_P1, TIER_P0, TIER_P1].into_iter().enumerate().take(n) {
        q.start_worker(5, tier, PID + w as i32);
    }
    q
}

#[test]
fn a_heavy_refresh_keeps_a_second_one_out() {
    let q = with_workers(2);
    (100..108).for_each(|rel| assert_eq!(q.enq(5, rel, SIFT_MK_DERIVED_REFRESH), SIFT_ENQ_QUEUED));
    let first = q.must_claim(5);
    let live = CMaintLive::default();
    q.shared.write().progress(&first, &Progress { phase: PREAGG, done: 0, total: 256, bytes: 0, live });
    q.server.pid.set(PID + 1);
    assert!(q.claim(5).is_none());
    assert_eq!(claimed_refreshes(&q), 1);
}

#[derive(Clone, Copy, Default)]
struct Case {
    workers: usize,
    refreshes: usize,
    /// Steps of each refresh.
    steps: u32,
    tick_ms: i64,
    tail: bool,
    other_db: bool,
    delayed_p0: bool,
    urgent_after_write: bool,
}

const fn case(workers: usize, refreshes: usize, steps: u32, tick_ms: i64) -> Case {
    Case {
        workers,
        refreshes,
        steps,
        tick_ms,
        tail: false,
        other_db: false,
        delayed_p0: false,
        urgent_after_write: false,
    }
}

fn assert_served(name: &str, case: Case) {
    let q = with_workers(case.workers);
    let mut left = vec![case.steps; case.refreshes];
    let mut ages = vec![0; case.refreshes];
    let ordinary = case.refreshes + 1 + usize::from(case.tail);
    let work = case.refreshes * case.steps as usize + 1 + usize::from(case.tail);
    let turns_each = if case.workers == 1 { SIFT_MAINT_FAIR_EVERY as usize } else { 1 };
    let (bound, wait_bound) = (work * turns_each, ordinary * turns_each - 1);
    for i in 0..case.refreshes {
        assert_eq!(q.table().enqueue(&slow_refresh(100 + i as u32)), SIFT_ENQ_QUEUED);
    }
    if case.other_db {
        q.enq(6, 300, SIFT_MK_COMPACT_L2);
    }
    q.wait(1800 * SECOND);
    q.table().enqueue(&CMaintReq { urgency: 500, ..req(5, 2, SIFT_MK_COMPACT_PART) });
    if case.tail {
        q.enq(5, 3, SIFT_MK_TAIL_SHRINK);
    }
    let (mut done, mut grants, mut turns, mut longest) = (0, 0, 0, 0);
    while done < ordinary {
        assert!(turns < bound, "{name}: {done} of {ordinary} done after {turns} turns");
        turns += 1;
        q.wait(case.tick_ms * 1000);
        assert_ne!(q.enq(5, 1, SIFT_MK_SLAB_FLUSH), SIFT_ENQ_FULL);
        if case.delayed_p0 {
            let not_before = q.server.now.get() + 3600 * SECOND;
            q.table().enqueue(&CMaintReq { not_before, ..req(5, 4, SIFT_MK_PEND_DEL_FOLD) });
        }
        let as_worker = |w: usize| q.server.pid.set(PID + w as i32);
        let claims: Vec<_> = (0..case.workers).map(|w| (as_worker(w), q.claim(5)).1).collect();
        assert!(claimed_refreshes(&q) <= 1, "{name}");
        ages.iter_mut().for_each(|age| *age += 1);
        let (urgent, slow): (Vec<_>, Vec<_>) =
            claims.iter().enumerate().filter_map(|(w, c)| c.map(|c| (w, c))).partition(|(_, c)| c.tier == TIER_P0);
        for (w, claim) in slow {
            assert!(!q.table().interrupts(claim.tier, false), "{name}: outcome {SIFT_MSTEP_BUSY} before any work");
            grants += 1;
            if case.urgent_after_write {
                q.enq(5, 1, SIFT_MK_SLAB_FLUSH);
            }
            let mut outcome = SIFT_MSTEP_DONE;
            if claim.kind == SIFT_MK_DERIVED_REFRESH {
                let i = claim.rel as usize - 100;
                left[i] -= 1;
                ages[i] = 0;
                outcome = if left[i] > 0 { SIFT_MSTEP_MORE } else { SIFT_MSTEP_DONE };
            }
            done += usize::from(outcome == SIFT_MSTEP_DONE);
            as_worker(w);
            q.end(&claim, outcome);
        }
        for (w, claim) in urgent {
            as_worker(w);
            q.end(&claim, SIFT_MSTEP_DONE);
        }
        let waiting = ages.iter().zip(&left).filter(|(_, left)| **left > 0).map(|(age, _)| *age);
        longest = waiting.max().unwrap_or(0).max(longest);
    }
    assert_eq!(grants, work, "{name}");
    assert!(longest <= wait_bound, "{name}: a refresh waited {longest} turns, the bound is {wait_bound}");
}

#[test]
fn all_work_completes_under_a_stream_of_urgent_requests() {
    for tick_ms in [10, 63, 100, 250] {
        assert_served(&format!("two workers, {tick_ms} ms"), case(2, 8, 1, tick_ms));
    }
    let two = case(2, 8, 2, 100);
    assert_served("urgent after the first write", Case { steps: 3, urgent_after_write: true, ..two });
    assert_served("a tail and another database", Case { tail: true, other_db: true, ..two });
    assert_served("urgent work that is not due", Case { delayed_p0: true, ..two });
    assert_served("many refreshes", Case { tail: true, ..case(2, 140, 1, 63) });
    assert_served("three workers", Case { tail: true, ..case(3, 8, 2, 100) });
    assert_served("one worker", case(1, 4, 1, 10));
    assert_served("one worker, many steps", Case { tail: true, ..case(1, 4, 3, 10) });
}
