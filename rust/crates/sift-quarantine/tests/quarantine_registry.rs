//! Behavioral & concurrency tests for `QuarRegistry`, `QuarBackendCache`, overflow-to-spill,
//! `gen` cache invalidation, zero-cost empty fast path, standby disambiguation, and FSM.

use sift_quarantine::{
    DamageDisposition, OnCorruption, QUAR_ASK_RETRY_US, QuarBackendCache, QuarGuardDecision,
    QuarKey, QuarPersistAction, QuarPersistState, QuarRegistry, QuarSet, QuarSetBackendCache,
    QuarSkip, disambiguate_damage, evaluate_guard, evaluate_persistence,
};
use sift_shm::{LockToken, RelFileLocator};

#[test]
fn zero_cost_empty_fast_path_and_gen_cached_invalidation() {
    let reg = QuarRegistry::new();
    let mut cache = QuarBackendCache::new();
    let mut tok = LockToken::root();
    let key = QuarKey::new(10, 1663, 100);

    // Steady-state empty fast path: zero refreshes even across thousands of checks.
    for _ in 0..1_000 {
        assert!(!cache.is_known_out(&reg, key, &tok));
    }
    assert_eq!(cache.refresh_count(), 0);
    assert_eq!(reg.active_count(), 0);

    let gen_before = reg.generation();
    assert!(reg.record_confirmed(key, 5001, 42, "bad header", 1_000, false, &mut tok));
    assert_eq!(reg.active_count(), 1);
    assert!(reg.generation() > gen_before);

    // First lookup triggers exactly 1 refresh; subsequent lookups hit local mirror with 0 extra refreshes.
    assert!(cache.is_known_out(&reg, key, &tok));
    assert!(!cache.is_known_out(&reg, QuarKey::new(10, 1663, 101), &tok));
    assert_eq!(cache.refresh_count(), 1);
    for _ in 0..500 {
        assert!(cache.is_known_out(&reg, key, &tok));
    }
    assert_eq!(cache.refresh_count(), 1);

    // Reap (e.g., REINDEX) advances generation and clears active_count -> back to empty fast path.
    assert_eq!(reg.reap(&[(key, 5001)], &mut tok), 1);
    assert_eq!(reg.active_count(), 0);
    assert!(!cache.is_known_out(&reg, key, &tok));
    assert_eq!(cache.refresh_count(), 1);
}

#[test]
fn overflow_to_spill_and_strict_persisted_eviction_rule() {
    let reg = QuarRegistry::with_entry_limit(3);
    let mut tok = LockToken::root();

    let k1 = QuarKey::new(1, 1663, 10);
    let k2 = QuarKey::new(1, 1663, 20);
    let k3 = QuarKey::new(1, 1663, 30);
    let k4 = QuarKey::new(1, 1663, 40);
    let k5 = QuarKey::new(1, 1663, 50);

    assert!(reg.record_confirmed(k1, 101, 1, "c1", 100, false, &mut tok));
    assert!(reg.record_confirmed(k2, 102, 1, "c2", 200, false, &mut tok));
    assert!(reg.record_confirmed(k3, 103, 1, "c3", 300, false, &mut tok));

    // All 3 slots are unpersisted -> k4 MUST spill instead of evicting any unpersisted slot!
    assert!(!reg.record_confirmed(k4, 104, 1, "c4", 400, false, &mut tok));
    assert_eq!(reg.overflowed(), 1);
    assert_eq!(reg.spill_count(), 1);
    assert!(reg.is_spilled(k4, &tok));
    assert!(reg.is_active(k4, &tok));
    assert!(reg.is_active(k1, &tok));
    assert!(reg.is_active(k2, &tok));
    assert!(reg.is_active(k3, &tok));

    // Marking k1 unflaggable STILL prevents eviction even if persisted!
    assert!(reg.mark_persisted(k1, &mut tok));
    assert!(reg.mark_unflaggable(k1, &mut tok));
    assert!(!reg.record_confirmed(k5, 105, 1, "c5", 500, false, &mut tok));
    assert_eq!(reg.spill_count(), 2);
    assert!(reg.is_spilled(k5, &tok));

    // Marking k2 persisted (and flaggable) allows k5 to claim k2's slot and leave spill!
    assert!(reg.mark_persisted(k2, &mut tok));
    assert!(reg.record_confirmed(k5, 105, 1, "c5", 600, false, &mut tok));
    assert!(!reg.is_spilled(k5, &tok));
    assert!(reg.is_active(k5, &tok));
    assert_eq!(reg.spill_count(), 1);

    let snap = reg.snapshot(&tok);
    assert_eq!(snap.stats.spill_count, 1);
    assert!(snap.rows.iter().any(|r| r.file == k4 && r.spilled));
    assert!(snap.rows.iter().any(|r| r.file == k5 && !r.spilled));
}

#[test]
fn standby_disambiguation_local_cache_and_persistence_fsm() {
    assert_eq!(
        disambiguate_damage(true, false, false),
        DamageDisposition::TransientStandbyRead
    );
    assert_eq!(
        disambiguate_damage(true, true, false),
        DamageDisposition::ConfirmQuarantine
    );
    assert_eq!(
        disambiguate_damage(true, false, true),
        DamageDisposition::ConfirmQuarantine
    );
    assert_eq!(
        disambiguate_damage(false, false, false),
        DamageDisposition::ConfirmQuarantine
    );

    let reg = QuarRegistry::new();
    let mut cache = QuarBackendCache::new();
    let mut tok = LockToken::root();
    let key = QuarKey::new(2, 1663, 77);

    // OnCorruption::Error records nothing.
    assert!(!cache.record_damage(key, 700, 500, "err", 10, OnCorruption::Error, false));
    assert!(!cache.has_unpublished());

    // During recovery (standby), an unflagged transient read does not activate quarantine in SHM.
    assert!(cache.record_damage(key, 700, 500, "torn", 20, OnCorruption::Quarantine, true));
    assert!(cache.take_damage_caught(500));
    assert!(!cache.take_damage_caught(500));
    cache.publish(&reg, true, &mut tok);
    assert_eq!(reg.active_count(), 0);
    assert!(!reg.is_active(key, &tok));

    // On primary, damage confirms immediately and requires Block 0 mark with 10s retry window.
    assert!(cache.record_damage(
        key,
        700,
        500,
        "corrupt page",
        1_000,
        OnCorruption::Quarantine,
        false
    ));
    cache.record_skip(key, 700, QuarSkip::Write, 1_100);
    cache.record_skip(key, 700, QuarSkip::Scan, 1_200);
    cache.publish(&reg, false, &mut tok);
    assert!(reg.is_active(key, &tok));
    assert!(reg.needs_mark(key, false, &tok));
    assert!(!reg.needs_mark(key, true, &tok));
    assert_eq!(reg.reason_for(key, &tok).as_deref(), Some("corrupt page"));

    // Rate-limited mark asks (QUAR_ASK_RETRY_US = 10s)
    assert!(reg.should_ask_mark(key, 1_000, &mut tok));
    assert!(!reg.should_ask_mark(key, 1_000 + QUAR_ASK_RETRY_US - 1, &mut tok));
    assert!(reg.should_ask_mark(key, 1_000 + QUAR_ASK_RETRY_US, &mut tok));

    // FSM evaluation
    let snap = reg.snapshot(&tok);
    let Some(row) = snap.rows.iter().find(|r| r.file == key) else {
        panic!("expected row for key");
    };
    assert_eq!(row.skipped_writes, 1);
    assert_eq!(row.refused_scans, 1);

    let (st, act) = evaluate_persistence(None, true, false, false, 5_000);
    assert_eq!(st, QuarPersistState::Spilled);
    assert_eq!(act, QuarPersistAction::ScheduleMark);

    let (_, act_standby) = evaluate_persistence(None, true, false, true, 5_000);
    assert_eq!(act_standby, QuarPersistAction::NoAction);

    // Guard decisions
    assert_eq!(
        evaluate_guard(false, false, QuarSkip::Write),
        QuarGuardDecision::Proceed
    );
    assert_eq!(
        evaluate_guard(true, false, QuarSkip::Write),
        QuarGuardDecision::SkipOperation(QuarSkip::Write)
    );
    assert_eq!(
        evaluate_guard(false, true, QuarSkip::Scan),
        QuarGuardDecision::RefuseScanRetry40001
    );
}

#[test]
fn quar_set_generation_cache_tracks_add_and_remove() {
    let set = QuarSet::new();
    let mut cache = QuarSetBackendCache::new();
    let mut tok = LockToken::root();
    let loc = RelFileLocator::new(1663, 3, 999);

    assert!(!cache.has(&set, loc, &tok));
    assert_eq!(cache.refreshes(), 1);
    assert!(!cache.has(&set, loc, &tok));
    assert_eq!(cache.refreshes(), 1);

    assert!(set.add(loc, &mut tok));
    assert!(cache.has(&set, loc, &tok));
    assert_eq!(cache.refreshes(), 2);

    assert!(set.remove(loc, &mut tok));
    assert!(!cache.has(&set, loc, &tok));
    assert_eq!(cache.refreshes(), 3);
    assert_eq!(set.count(&tok), 0);
}
