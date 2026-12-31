use crate::server::{PID, Queue, req};
use sift_host::pg_consts::{
    SIFT_KICK_SPAWNED, SIFT_MAINT_MODE_DYNAMIC, SIFT_MAINT_MODE_LAUNCHER, SIFT_MK_COMPACT_PART,
    SIFT_MK_DERIVED_REFRESH, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_DONE,
};
use sift_maint::maint_shm_consts::{SIFT_ENQ_QUEUED, SIFT_KICK_DEFERRED};
use sift_maint::sched::Worker;
use sift_maint::sched::request::{TIER_P0, TIER_P1, TIER_P2};
use sift_maint::shm_defer::{
    SIFT_MAINT_DEFER_DBS_MAX, SIFT_MAINT_FAIR_EVERY, SIFT_MK_COMPACT_L2_UINT as SIFT_MK_COMPACT_L2,
    SIFT_MK_PEND_DEL_FOLD, SIFT_MK_TAIL_SHRINK,
};
use sift_maint::types::{MAINT_DEFER_STARVE_US, STARVED_NAPS};

const SPLIT_PART: u32 = 6;
const STARVED_US: i64 = (STARVED_NAPS as i64 + 2) * 1_000_000;
const DEFERRED_MAX: u32 = SIFT_MAINT_DEFER_DBS_MAX as u32;

/// A queue whose only worker is busy with a compaction of relation 1.
fn busy_with_compaction(max_workers: u32) -> Queue {
    let q = Queue::new(max_workers);
    q.start_worker(5, TIER_P0, PID);
    assert_eq!(q.enq(5, 1, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED);
    assert_eq!(q.must_claim(5).tier, TIER_P1);
    q
}

#[test]
fn urgent_work_behind_a_busy_worker_is_reported() {
    for (max_workers, rel, kind) in [(1, 2, SIFT_MK_SLAB_FLUSH), (2, 1, SIFT_MK_PEND_DEL_FOLD)] {
        let q = busy_with_compaction(max_workers);
        q.enq(5, rel, kind);
        q.table().kick();
        assert!(q.starved(TIER_P0) > 0, "kind {kind}");
    }
}

#[test]
fn urgent_work_is_reported_also_beside_cold_work_of_a_database_without_worker() {
    let q = busy_with_compaction(1);
    q.enq(6, 1, SIFT_MK_TAIL_SHRINK);
    q.wait(STARVED_US);
    q.enq(6, 2, SIFT_MK_SLAB_FLUSH);
    q.table().kick();
    assert!(q.starved(TIER_P0) > 0);

    let q = busy_with_compaction(1);
    q.enq(7, 1, SIFT_MK_TAIL_SHRINK);
    q.enq(5, 2, SIFT_MK_SLAB_FLUSH);
    q.table().kick();
    assert!(q.starved(TIER_P0) > 0);
}

#[test]
fn cold_work_leaves_a_worker_for_urgent_work() {
    let q = Queue::new(2);
    q.enq(5, 1, SIFT_MK_TAIL_SHRINK);
    q.enq(5, 2, SPLIT_PART);
    q.enq(6, 3, SIFT_MK_TAIL_SHRINK);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_ne!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!(q.spawns(), 1);
    q.enq(5, 10, SIFT_MK_SLAB_FLUSH);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!(q.spawns(), 2);

    let q = Queue::new(2);
    q.start_worker(5, TIER_P0, PID);
    q.enq(5, 1, SIFT_MK_TAIL_SHRINK);
    q.enq(5, 2, SPLIT_PART);
    assert!(q.must_claim(5).tier >= TIER_P2);
    assert!(q.claim(5).is_none(), "a second cold job took the last worker");
    q.enq(5, 3, SIFT_MK_SLAB_FLUSH);
    assert_eq!(q.must_claim(5).tier, TIER_P0);
}

#[test]
fn a_busy_database_does_not_hold_up_the_cold_work_of_another() {
    let q = Queue::new(2);
    q.server.busy_dbs.set((5, 5));
    q.enq(5, 1, SIFT_MK_TAIL_SHRINK);
    assert_eq!(q.table().kick(), SIFT_KICK_DEFERRED);
    assert_eq!((q.server.asked.borrow().last(), q.spawns()), (Some(&5), 0));
    q.enq(6, 2, SIFT_MK_TAIL_SHRINK);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!((q.server.asked.borrow().last(), q.spawns()), (Some(&6), 1));
}

#[test]
fn without_a_launcher_deferred_work_starts_a_worker_that_waits() {
    let r = req(5, 1, SIFT_MK_TAIL_SHRINK);
    let q = Queue::new(2);
    q.server.busy_dbs.set((5, 5));
    assert_eq!(q.table().request(SIFT_MAINT_MODE_LAUNCHER, &r), SIFT_ENQ_QUEUED);
    assert_eq!(q.spawns(), 0);

    let q = Queue::new(2);
    q.server.busy_dbs.set((5, 5));
    assert_eq!(q.table().request(SIFT_MAINT_MODE_DYNAMIC, &r), SIFT_ENQ_QUEUED);
    assert_eq!(q.spawns(), 1);
    assert!(q.table().due_soon(5));
    assert_eq!(q.table().request(SIFT_MAINT_MODE_DYNAMIC, &req(5, 2, SIFT_MK_TAIL_SHRINK)), SIFT_ENQ_QUEUED);
    assert_eq!(q.spawns(), 1, "a database with a worker got a second one");
}

fn with_busy_dbs(count: u32) -> Queue {
    let q = Queue::new(2);
    q.server.busy_dbs.set((100, 99 + count));
    (100..100 + count).for_each(|db| assert_eq!(q.enq(db, 1, SIFT_MK_TAIL_SHRINK), SIFT_ENQ_QUEUED));
    q
}

#[test]
fn many_busy_databases_are_passed_with_a_limited_number_of_questions() {
    let q = with_busy_dbs(DEFERRED_MAX + 1);
    q.enq(5000, 1, SIFT_MK_TAIL_SHRINK);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!(*q.server.spawned.borrow(), [5000]);

    let q = with_busy_dbs(2 * DEFERRED_MAX + 6);
    assert_eq!(q.table().kick(), SIFT_KICK_DEFERRED);
    assert!(q.server.asked.borrow().len() as u32 <= 2 * DEFERRED_MAX + 16);
    q.wait(MAINT_DEFER_STARVE_US - 10);
    assert_eq!(q.table().kick(), SIFT_KICK_DEFERRED);
    q.wait(20);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!(q.spawns(), 1);
}

#[test]
fn a_worker_yields_to_a_starved_database_only_when_its_successor_starts() {
    let q = Queue::new(1);
    let mut ticket = q.start_worker(5, TIER_P0, PID);
    let who = Worker { db: 5, pid: PID, procno: 1 };
    q.enq(5, 1, SIFT_MK_SLAB_FLUSH);
    q.enq(5, 2, SIFT_MK_SLAB_FLUSH);
    q.enq(6, 1, SIFT_MK_COMPACT_PART);
    q.wait(STARVED_US);
    let ran = q.table().run(5, 16, |_| Ok::<_, ()>(SIFT_MSTEP_DONE), |_| Ok(false));
    assert_eq!(ran, Ok((1, true)));
    assert!(!q.table().hand_over(&mut ticket, who, false));
    q.server.no_room.set(true);
    assert!(!q.table().hand_over(&mut ticket, who, true));
    assert_eq!(q.workers(5), 1);
    q.server.no_room.set(false);
    q.server.spawned.borrow_mut().clear();
    assert!(q.table().hand_over(&mut ticket, who, true));
    assert_eq!(*q.server.spawned.borrow(), [6]);
    assert_eq!((q.workers(5), q.workers(6)), (0, 1));
}

#[test]
fn the_last_claim_of_a_tier_ends_its_starvation() {
    let q = Queue::new(2);
    q.enq(5, 100, SIFT_MK_SLAB_FLUSH);
    q.enq(5, 101, SIFT_MK_SLAB_FLUSH);
    for cleared in [0, 1] {
        assert_eq!(q.must_claim(5).tier, TIER_P0);
        assert_eq!(q.server.cleared.get()[TIER_P0 as usize], cleared);
    }
}

#[test]
fn a_busy_database_keeps_one_worker() {
    let q = Queue::new(3);
    q.server.busy_dbs.set((5, 5));
    q.start_worker(5, TIER_P0, 5100);
    q.enq(5, 1, SIFT_MK_SLAB_FLUSH);
    q.enq(5, 2, SIFT_MK_COMPACT_PART);
    q.must_claim(5);
    assert_ne!(q.table().kick(), SIFT_KICK_SPAWNED);
    q.shared.write().spawn_seq = SIFT_MAINT_FAIR_EVERY - 1;
    q.wait(STARVED_US);
    assert_ne!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!(q.spawns(), 0);
    q.enq(6, 3, SIFT_MK_COMPACT_PART);
    assert_eq!(q.table().kick(), SIFT_KICK_SPAWNED);

    let q = Queue::new(2);
    let first = q.start_worker(5, TIER_P0, 5200);
    let second = q.start_worker(5, TIER_P1, 5201);
    assert_eq!((first.worker, second.worker), (0, 1));
    assert!(!q.shared.read().has_earlier_worker(first.worker, 5));
    assert!(q.shared.read().has_earlier_worker(second.worker, 5));
    assert!(!q.shared.write().retire_later(first.worker, 5200));
    assert!(q.shared.write().retire_later(second.worker, 5201));
    assert_eq!(q.workers(5), 1);
}

#[test]
fn only_urgent_work_interrupts_a_step_and_only_after_progress() {
    let q = Queue::new(1);
    q.start_worker(5, TIER_P2, PID);
    q.enq(5, 100, SIFT_MK_COMPACT_L2);
    let claim = q.must_claim(5);
    let interrupts = |tier, progressed| q.table().interrupts(tier, progressed);
    assert!(!interrupts(claim.tier, true));
    q.enq(5, 101, SIFT_MK_COMPACT_L2);
    q.enq(5, 200, SIFT_MK_DERIVED_REFRESH);
    assert!(!interrupts(claim.tier, true));
    q.enq(5, 300, SIFT_MK_SLAB_FLUSH);
    assert!(!interrupts(claim.tier, false));
    assert!(interrupts(claim.tier, true));
    assert!(!interrupts(TIER_P0, true));
}

#[test]
fn a_small_refresh_uses_the_worker_kept_for_urgent_work() {
    for refresh_db in [5, 6] {
        let q = Queue::new(2);
        q.enq(5, 100, SIFT_MK_COMPACT_PART);
        q.enq(refresh_db, 200, SIFT_MK_DERIVED_REFRESH);
        q.table().dispatch(SIFT_MAINT_MODE_DYNAMIC, 0);
        assert_eq!(q.spawns(), 2, "refresh in database {refresh_db}");
    }
}

#[test]
fn a_table_of_another_build_starts_no_worker() {
    let q = Queue::new(2);
    q.enq(5, 1, SIFT_MK_SLAB_FLUSH);
    q.table().reserve(5, TIER_P0);
    q.shared.counters.incompatible.store(1, std::sync::atomic::Ordering::Relaxed);
    assert_ne!(q.table().kick(), SIFT_KICK_SPAWNED);
    assert_eq!((q.spawns(), q.workers(5)), (0, 0));
}

#[test]
fn the_mode_follows_the_settings_and_the_free_worker_processes() {
    use sift_host::pg_consts::SIFT_MAINT_MODE_OFF;
    use sift_maint::orch::{mode, worker_limit};
    use sift_maint::shm_defer::SIFT_MAINT_MODE_LOCAL;
    let limit = worker_limit(2, 8, 0);
    assert_eq!(limit, 2);
    for (settings, limit, wanted) in [
        ((true, false, true), limit, SIFT_MAINT_MODE_DYNAMIC),
        ((true, true, true), limit, SIFT_MAINT_MODE_LAUNCHER),
        ((true, false, false), limit, SIFT_MAINT_MODE_LOCAL),
        ((false, true, true), limit, SIFT_MAINT_MODE_OFF),
        ((true, true, true), worker_limit(2, 1, 0), SIFT_MAINT_MODE_OFF),
        ((true, false, true), worker_limit(2, 8, 6), SIFT_MAINT_MODE_OFF),
    ] {
        assert_eq!(mode(settings.0, settings.1, settings.2, limit), wanted, "{settings:?} with {limit} workers");
    }
}
