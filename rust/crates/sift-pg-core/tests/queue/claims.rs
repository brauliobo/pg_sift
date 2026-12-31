use crate::server::{PID, Queue, req};
use sift_host::pg_consts::{
    SIFT_MAINT_REL_HOLDS, SIFT_MK_COMPACT_PART, SIFT_MK_DERIVED_REFRESH, SIFT_MK_SLAB_FLUSH, SIFT_MSTEP_DEFERRED,
    SIFT_MSTEP_DONE, SIFT_MSTEP_MORE, SIFT_SKIP_PACER_OLTP,
};
use sift_maint::maint_shm_consts::{
    SIFT_ENQ_COALESCED, SIFT_ENQ_QUEUED, SIFT_ENQ_UPGRADED, SIFT_PHASE_SCOPE_REFRESH, SIFT_SKIP_UNSETTLED_DV,
};
use sift_maint::sched::request::{REFRESH_BUILDING_FAST, TIER_P0, TIER_P1, TIER_P2, aged_score};
use sift_maint::sched::{Progress, Settled};
use sift_maint::shm_defer::{
    SIFT_MAINT_AGED_MAX, SIFT_MAINT_BUSY_US, SIFT_MAINT_FAIR_EVERY, SIFT_MK_PEND_DEL_FOLD, SIFT_MK_TAIL_SHRINK,
};

#[test]
fn a_request_for_a_higher_tier_is_an_upgrade() {
    let (q, mut r) = (Queue::new(4), req(5, 1, SIFT_MK_TAIL_SHRINK));
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_QUEUED);
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_COALESCED);
    r.tier = TIER_P0 as i32;
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_UPGRADED);
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_COALESCED);
}

#[test]
fn a_relation_has_other_work_only_beside_the_claimed_partition() {
    let q = Queue::new(4);
    let other = |part| q.shared.read().rel_has_other(5, 200, SIFT_MK_COMPACT_PART, part);
    assert!(!other(1));
    for part_id in [1, 2] {
        let r = sift_maint::sched::request::CMaintReq { part_id, ..req(5, 200, SIFT_MK_COMPACT_PART) };
        assert_eq!(q.table().enqueue(&r), SIFT_ENQ_QUEUED);
    }
    let first = q.must_claim(5);
    assert!(other(first.part_id));
    q.end(&first, SIFT_MSTEP_DONE);
    let second = q.must_claim(5);
    assert!(!other(second.part_id));
}

#[test]
fn heavy_claims_of_one_relation_follow_each_other() {
    let (q, mut r) = (Queue::new(4), req(5, 1, SIFT_MK_COMPACT_PART));
    for part_id in [1, 2] {
        r.part_id = part_id;
        assert_eq!(q.table().enqueue(&r), SIFT_ENQ_QUEUED);
    }
    let first = q.must_claim(5);
    assert!(q.claim(5).is_none());
    (r.part_id, r.tier) = (first.part_id, TIER_P0 as i32);
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_UPGRADED);
    assert!(q.claim(5).is_none());
    (r.rel, r.tier) = (2, TIER_P1 as i32);
    assert_eq!(q.table().enqueue(&r), SIFT_ENQ_QUEUED);
    assert_eq!(q.must_claim(5).rel, 2);
    q.end(&first, SIFT_MSTEP_DONE);
    let again = q.must_claim(5);
    assert_eq!((again.rel, again.tier, again.part_id), (1, TIER_P0, first.part_id));
    let rest = q.must_claim(5);
    assert_eq!(rest.rel, 1);
    assert_ne!(rest.part_id, first.part_id);
}

/// How many claims it takes until each peer of a job that never ends was served.
fn claims_until_all_served(peers: u32) -> u32 {
    let q = Queue::new(2);
    q.enq(5, 1, SIFT_MK_COMPACT_PART);
    q.enq(5, 2, SIFT_MK_TAIL_SHRINK);
    (0..peers).for_each(|p| assert_eq!(q.enq(5, 10 + p, SIFT_MK_COMPACT_PART), SIFT_ENQ_QUEUED));
    let (mut left, mut claims) = (peers + 1, 0);
    while left > 0 {
        let claim = q.must_claim(5);
        claims += 1;
        assert!(claims < 256, "{left} peers of {peers} were never served");
        if claim.rel == 1 {
            q.wait(1_000_000);
            q.end(&claim, SIFT_MSTEP_MORE);
            let (s, now) = (q.slot(&claim), q.server.now.get());
            assert_eq!(s.enqueued_at, now);
            assert!(u64::from(aged_score(s.score, TIER_P1, s.enqueued_at, now)) < SIFT_MAINT_AGED_MAX);
        } else {
            left -= 1;
            q.end(&claim, SIFT_MSTEP_DONE);
        }
    }
    claims
}

#[test]
fn a_job_of_many_steps_lets_the_others_pass() {
    assert!(claims_until_all_served(1) <= SIFT_MAINT_FAIR_EVERY + 2);
    assert!(claims_until_all_served(20) <= 20 + SIFT_MAINT_FAIR_EVERY + 2);
}

#[test]
fn a_vacuum_drops_only_the_requests_from_before_it() {
    let q = Queue::new(4);
    let mut part = req(7, 1, SIFT_MK_COMPACT_PART);
    let mut fold = req(7, 1, SIFT_MK_PEND_DEL_FOLD);
    (part.part_id, fold.part_id) = (1, 1);
    assert_eq!(q.table().enqueue(&part), SIFT_ENQ_QUEUED);
    assert_eq!(q.table().enqueue(&fold), SIFT_ENQ_QUEUED);
    assert!(q.shared.write().rel_hold(7, 1, PID, 0));
    let seq = q.shared.read().request_seq();
    assert_eq!(q.table().enqueue(&fold), SIFT_ENQ_COALESCED);
    part.part_id = 2;
    assert_eq!(q.table().enqueue(&part), SIFT_ENQ_QUEUED);
    q.table().purge_rel(7, 1, Some(Settled { seq, parts: None }));
    q.shared.write().rel_release(7, 1, PID);
    for wanted in [fold, part] {
        let claim = q.must_claim(7);
        assert_eq!((claim.kind, claim.part_id), (wanted.kind, wanted.part_id));
        q.end(&claim, SIFT_MSTEP_DONE);
    }
    assert!(q.claim(7).is_none());
}

#[test]
fn a_relation_can_be_paused_again_and_the_number_of_pauses_is_limited() {
    const LIMIT: u32 = SIFT_MAINT_REL_HOLDS as u32;
    let q = Queue::new(2);
    let hold = |rel| q.shared.write().rel_hold(5, rel, PID, 1);
    let release = |rel| q.shared.write().rel_release(5, rel, PID);
    assert!(!q.shared.write().rel_hold(0, 1, PID, 0));
    assert!(!hold(0));
    assert!((1..=LIMIT).all(hold));
    assert!(!hold(LIMIT + 1));
    assert!(hold(1));
    release(1);
    assert!(q.shared.read().rel_held(5, 1));
    assert!(!hold(LIMIT + 1));
    release(1);
    assert!(!q.shared.read().rel_held(5, 1));
    assert!(hold(LIMIT + 1));
}

#[test]
fn a_wait_for_the_pacer_is_shorter_than_one_for_the_storage() {
    for (why, runs) in [(SIFT_SKIP_PACER_OLTP, true), (SIFT_SKIP_UNSETTLED_DV, false)] {
        let q = Queue::new(4);
        q.enq(5, 1, SIFT_MK_COMPACT_PART);
        let claim = q.must_claim(5);
        q.shared.write().note_skip(&claim, PID, why, 0);
        q.end(&claim, SIFT_MSTEP_DEFERRED);
        assert!(!q.table().has_work(5, true));
        q.wait(SIFT_MAINT_BUSY_US);
        assert_eq!(q.table().has_work(5, true), runs);
    }
}

#[test]
fn refreshes_keep_their_limit_and_their_order() {
    let q = Queue::new(2);
    q.start_worker(5, TIER_P2, PID);
    q.enq(5, 100, SIFT_MK_DERIVED_REFRESH);
    let rebuild = q.must_claim(5);
    let scope =
        Progress { phase: u32::from(SIFT_PHASE_SCOPE_REFRESH), done: 0, total: 0, bytes: 0, live: Default::default() };
    q.shared.write().progress(&rebuild, &scope);
    (201..=207).for_each(|rel| assert_eq!(q.enq(5, rel, SIFT_MK_DERIVED_REFRESH), SIFT_ENQ_QUEUED));
    assert!(q.claim(5).is_none(), "a second refresh runs");
    q.enq(5, 300, SIFT_MK_SLAB_FLUSH);
    let urgent = q.must_claim(5);
    assert_eq!((urgent.tier, urgent.rel), (TIER_P0, 300));
    q.end(&urgent, SIFT_MSTEP_DONE);
    q.wait(1_000_000);
    q.end(&rebuild, SIFT_MSTEP_MORE);
    assert_eq!(q.slot(&rebuild).quanta, 1);
    for rel in (201..=207).chain([100]) {
        let claim = q.must_claim(5);
        assert_eq!(claim.rel, rel);
        q.end(&claim, SIFT_MSTEP_DONE);
    }

    let off = Queue::new(2);
    off.server.max_derived.set(0);
    off.enq(5, 201, SIFT_MK_DERIVED_REFRESH);
    assert!(off.claim(5).is_none());
}

#[test]
fn a_refresh_that_builds_goes_first_only_before_its_first_step() {
    let q = Queue::new(4);
    q.enq(5, 102, SIFT_MK_DERIVED_REFRESH);
    q.wait(1000);
    q.enq(5, 101, SIFT_MK_DERIVED_REFRESH);
    q.shared.write().note_building(5, 101, REFRESH_BUILDING_FAST);
    let building = q.must_claim(5);
    assert_eq!(building.rel, 101);
    q.end(&building, SIFT_MSTEP_MORE);
    assert_eq!(q.must_claim(5).rel, 102);
}

#[test]
fn the_state_of_a_relation_tells_that_a_job_runs() {
    let q = Queue::new(4);
    let running = || q.shared.read().rel_state(5, 1).running;
    q.enq(5, 1, SIFT_MK_COMPACT_PART);
    assert!(!running());
    let claim = q.must_claim(5);
    assert!(running());
    q.end(&claim, SIFT_MSTEP_DONE);
    assert!(!running());
}

#[test]
fn a_delayed_job_shows_when_it_runs() {
    let q = Queue::new(4);
    let mut r = req(5, 1, SIFT_MK_COMPACT_PART);
    r.not_before = q.server.now.get() + 7000;
    q.table().enqueue(&r);
    assert_eq!(q.shared.read().next_run(5, 1), Some(r.not_before));
    assert_eq!(q.shared.read().next_run(5, 2), None);
}

#[test]
fn jobs_have_names_tiers_and_scores_that_rise_with_their_age() {
    use sift_host::pg_consts::{SIFT_MK_N, SIFT_MK_QUARANTINE_MARK};
    use sift_maint::sched::request::{TIER_P3, kind_of_name, score};
    for (kind, tier) in [
        (SIFT_MK_QUARANTINE_MARK, TIER_P0),
        (SIFT_MK_SLAB_FLUSH, TIER_P0),
        (SIFT_MK_COMPACT_PART, TIER_P1),
        (SIFT_MK_TAIL_SHRINK, TIER_P3),
    ] {
        assert_eq!(req(5, 1, kind).tier(), tier);
    }
    assert_eq!(kind_of_name(c"compact_l1"), SIFT_MK_COMPACT_PART);
    assert_eq!(kind_of_name(c"does_not_exist"), SIFT_MK_N);
    assert_eq!((score(TIER_P0, 0), score(TIER_P0, 99_999), score(TIER_P2, 100)), (10_000, 29_999, 300));
    let minutes = |n: i64| n * 60_000_000;
    assert_eq!(aged_score(10_000, TIER_P0, 0, minutes(2)), 10_000);
    assert_eq!(aged_score(200, TIER_P2, 0, minutes(2)), 2200);
    assert_eq!(aged_score(200, TIER_P2, 0, minutes(1000)), 9999);
}

#[test]
fn a_dead_worker_loses_its_place_and_its_request() {
    let q = Queue::new(4);
    q.start_worker(5, TIER_P0, PID);
    q.enq(5, 1, SIFT_MK_COMPACT_PART);
    let claim = q.must_claim(5);
    q.server.all_dead.set(true);
    assert_eq!(q.table().reap(), 1);
    assert_eq!(q.shared.read().db_workers(5), 0);
    assert_eq!(q.slot(&claim).crashes, 1);
    assert!(q.slot(&claim).not_before > q.server.now.get());
    assert!(!q.table().complete(&claim, SIFT_MSTEP_DONE), "the claim of a dead worker still counts");
}

#[test]
fn often_read_relations_go_first_and_their_reads_fade() {
    let q = Queue::new(4);
    q.enq(5, 1, SIFT_MK_COMPACT_PART);
    q.wait(1);
    (0..64).for_each(|_| q.shared.counters.note_heat(2));
    q.enq(5, 2, SIFT_MK_COMPACT_PART);
    let score_of = |rel| q.table().snapshot().0.iter().find(|r| r.rel == rel).map(|r| r.priority);
    assert!(score_of(2) > score_of(1));
    q.wait(20 * 1_000_000);
    q.enq(5, 3, SIFT_MK_COMPACT_PART);
    q.enq(6, 2, SIFT_MK_COMPACT_PART);
    let cold = |r: &&sift_maint::sched::request::CMaintRow| r.db == 6 || r.rel == 3;
    let rows = q.table().snapshot().0;
    let scores: Vec<_> = rows.iter().filter(cold).map(|r| r.priority).collect();
    assert_eq!(scores[0], scores[1]);
}

#[test]
fn tail_cursors_and_clean_stamps_are_found_again_and_replaced() {
    use sift_maint::sched::stamps::CTailCursor;
    use sift_maint::sched_abi_types::CMaintCleanStamp;
    let q = Queue::new(1);
    let running = CTailCursor { progress: true, cycle_hw: 88, ..CTailCursor::default() };
    q.shared.write().tail.set(5, 100, running);
    assert_eq!(q.shared.read().tail.get(5, 100).cycle_hw, 88);
    q.shared.write().tail.set(5, 100, CTailCursor { progress: false, ..running });
    assert_eq!(q.shared.read().tail.get(5, 100).cycle_hw, 0);
    let stamp = |relnum| CMaintCleanStamp { db: 5, spc: 1663, relnum, high_water: relnum, ..Default::default() };
    (1..=257).for_each(|relnum| q.shared.write().clean.set(stamp(relnum)));
    let high_water = |relnum| q.shared.read().clean.get(5, 1663, relnum).map(|s| s.high_water);
    assert_eq!((high_water(1), high_water(2), high_water(257)), (None, Some(2), Some(257)));
}

#[test]
fn an_error_of_a_job_is_kept_until_the_job_succeeds() {
    let q = Queue::new(4);
    q.enq(5, 1, SIFT_MK_COMPACT_PART);
    let claim = q.must_claim(5);
    q.shared.write().note_job_err(5, 1, SIFT_MK_COMPACT_PART, 77, b"cannot read a page");
    let detail = || q.shared.read().rel_state(5, 1).err_detail;
    assert!(detail().starts_with(b"cannot read a page\0"));
    assert_eq!(q.shared.read().rel_state(5, 1).last_sqlstate, 77);
    q.shared.write().note_skip(&claim, PID, 0, 0);
    assert_eq!(detail()[0], 0);
}
