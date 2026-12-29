use sift_maint::step_policy::{
    BackendRelHold, BackendRelHoldTable, CapacityBlockerMessageArgs, DrainHoldStack, RssTrimAction,
    StepLockWatch, capacity_blocker_message, classify_pg_step_error,
    decide_rss_trim, derived_trigger_name, format_rebuild_reasons, kind_backoff_ms,
    maint_pool_name, pacer_mode_name, pg_sqlstate, step_uses_row_exclusive_lock,
    worker_blocker_message,
};
use sift_maint::types::{MaintMode, SkipReason, StepOutcome};
use sift_planner::runtime_layout::{
    FoundShapeEligibleArgs, found_shape_eligible, is_int_key_oid, lazy_grow_exceeds_budget,
    lazy_range_can_extend, lazy_should_reset_budget, unnest_month_hash_slot,
};
use sift_quarantine::inspection::{rel_file_matches, summarize_active};
use sift_scope_plan::scan_routing::{
    ScopeWeightMode, classify_scope_weight_mode, hop_journal_attrs, join_i64_hi_lo,
    journal_rank_score, scope_parallel_body_cost, sort_dedup_i64, split_i64_hi_lo,
};

#[test]
fn test_maint_rss_trim_policy() {
    let budget = 256 * 1024 * 1024;
    assert_eq!(
        decide_rss_trim(budget, 75, 200 * 1024 * 1024, 0, 0),
        RssTrimAction::FullTrim
    );
    assert_eq!(
        decide_rss_trim(budget, 75, 10 * 1024 * 1024, 70 * 1024 * 1024, 0),
        RssTrimAction::FullTrim
    );
    assert_eq!(
        decide_rss_trim(budget, 75, 10 * 1024 * 1024, 1024, 40 * 1024 * 1024),
        RssTrimAction::HeapTrim
    );
    assert_eq!(
        decide_rss_trim(budget, 75, 10 * 1024 * 1024, 1024, 1024),
        RssTrimAction::None
    );
}

#[test]
fn test_maint_step_error_classification_and_locks() {
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"55P03"), false, false, false),
        (SkipReason::LockBusy, StepOutcome::Busy, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"40P01"), false, false, false),
        (SkipReason::LockBusy, StepOutcome::Busy, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"57014"), false, false, false),
        (SkipReason::LockBusy, StepOutcome::Busy, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"72000"), false, false, false),
        (SkipReason::SnapshotHeld, StepOutcome::Deferred, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"0A000"), false, false, false),
        (SkipReason::UnsupportedCap, StepOutcome::Deferred, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"55000"), true, false, false),
        (SkipReason::DepQuarantined, StepOutcome::Deferred, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"55000"), false, false, true),
        (SkipReason::UnsupportedCap, StepOutcome::Deferred, true)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"53000"), false, true, false),
        (
            SkipReason::InsufficientRelocSpace,
            StepOutcome::Deferred,
            true
        )
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"XX000"), false, false, false),
        (SkipReason::Error, StepOutcome::Failed, false)
    );
    assert_eq!(
        classify_pg_step_error(pg_sqlstate(b"55000"), false, false, false),
        (SkipReason::Error, StepOutcome::Failed, false)
    );
    #[cfg(feature = "host-pg")]
    {
        let mut skip_out = 0u32;
        let mut step_out = 0u32;
        let mismatch_msg =
            c"pg_sift build a of this worker differs from build b of the process that started it";
        // SAFETY: valid NUL-terminated C string and stack output pointers.
        let mismatch_transient = unsafe {
            sift_pg_agg_plan_cold::plan::maint::step::sift_rs_maint_classify_pg_error(
                pg_sqlstate(b"55000"),
                mismatch_msg.as_ptr(),
                &mut skip_out,
                &mut step_out,
            )
        };
        assert!(mismatch_transient);
        assert_eq!(skip_out, SkipReason::UnsupportedCap as u32);
        assert_eq!(step_out, StepOutcome::Deferred as u32);

        let generic_msg = c"generic prereq error";
        // SAFETY: valid NUL-terminated C string and stack output pointers.
        let generic_transient = unsafe {
            sift_pg_agg_plan_cold::plan::maint::step::sift_rs_maint_classify_pg_error(
                pg_sqlstate(b"55000"),
                generic_msg.as_ptr(),
                &mut skip_out,
                &mut step_out,
            )
        };
        assert!(!generic_transient);
        assert_eq!(skip_out, SkipReason::Error as u32);
        assert_eq!(step_out, StepOutcome::Failed as u32);
    }
    assert!(step_uses_row_exclusive_lock(0, 0));
    assert!(step_uses_row_exclusive_lock(5, 0));
    assert!(step_uses_row_exclusive_lock(3, 42));
    assert!(!step_uses_row_exclusive_lock(3, 0));
    assert_eq!(kind_backoff_ms(0, 1000, false, 60_000), 1000);
    assert_eq!(kind_backoff_ms(10, 1000, true, 60_000), 30_000);
}

#[test]
fn test_maint_hold_tables_and_formatting() {
    let mut holds = BackendRelHoldTable::new();
    let Some(idx) = holds.push(BackendRelHold {
        db: 10,
        rel: 20,
        subxid: 2,
        sweep_seq: 0,
        settled: false,
    }) else {
        panic!("expected free hold slot");
    };
    holds.set_sweep_seq(idx, 99);
    holds.promote_subxact(2, 1);
    assert_eq!(holds.get(idx).map(|h| h.subxid), Some(1));
    assert_eq!(holds.end_rel(10, 20, true, true), None);
    assert_eq!(holds.get(idx).map(|h| h.settled), Some(true));
    let mut drained = [BackendRelHold::default(); 16];
    assert_eq!(holds.drain_matching(0, &mut drained), 1);
    assert_eq!(drained[0].sweep_seq, 99);

    let mut stack = DrainHoldStack::new();
    assert!(stack.push(42));
    assert_eq!(stack.pop(), Some(42));
    assert!(stack.is_empty());

    let mut watch = StepLockWatch::new();
    watch.watch(100);
    watch.watch(100);
    watch.watch(200);
    assert_eq!(watch.nrels, 2);

    assert_eq!(
        format_rebuild_reasons(0b10101).as_deref(),
        Some("new_part,unsettled_dv,lookup")
    );
    assert_eq!(format_rebuild_reasons(0), None);
    assert_eq!(derived_trigger_name(3), Some("lookup_journal"));
    assert_eq!(pacer_mode_name(2), "throttled");
    assert_eq!(maint_pool_name(0, 1, 0), "fast");
    assert_eq!(maint_pool_name(123, 1, 0), "heavy");
    assert!(
        capacity_blocker_message(CapacityBlockerMessageArgs {
            configured_max: 0,
            effective_max: 0,
            mode: MaintMode::Dynamic,
            async_on: true,
            in_recovery: false,
            legacy_workers: 0,
            other_bgworkers: 0,
            max_worker_processes: 8
        })
        .is_some_and(|m| m.contains("max_maint_workers is 0"))
    );
    assert_eq!(
        worker_blocker_message(CapacityBlockerMessageArgs {
            configured_max: 4,
            effective_max: 4,
            mode: MaintMode::Dynamic,
            async_on: false,
            in_recovery: false,
            legacy_workers: 0,
            other_bgworkers: 0,
            max_worker_processes: 8
        })
        .as_deref(),
        Some("sift.async_maintenance is off")
    );
}

#[test]
fn test_quarantine_sql_helpers() {
    let s = summarize_active(2, 5, 5);
    assert_eq!(s.here, 2);
    assert!(s.matches_atomic);
    assert!(!summarize_active(1, 3, 2).matches_atomic);
    assert!(rel_file_matches(100, 0, 1663, 100, 1663));
    assert!(rel_file_matches(100, 5000, 1663, 100, 5000));
    assert!(!rel_file_matches(101, 0, 1663, 100, 1663));
}

#[test]
fn test_planner_and_scope_runtime_helpers() {
    assert!(lazy_range_can_extend(100, 120, 150));
    assert!(!lazy_range_can_extend(100, 120, 153));
    assert!(!lazy_range_can_extend(100, 600, 620));
    assert!(lazy_should_reset_budget(
        100_000, 64, 144, 1024, 150_000, 64
    ));
    assert!(!lazy_grow_exceeds_budget(1000, 64, 144, 1024, 1_000_000));
    assert!(is_int_key_oid(23));
    assert!(!is_int_key_oid(25));
    assert!(found_shape_eligible(FoundShapeEligibleArgs {
        mode: 1,
        nkeys: 1,
        null_safe: 0,
        fsrc0: 0,
        kx0: 0,
        kres0: 0,
        kvarno0: 0,
        has_on_quals: false,
        ftype0: 23,
        ktype0: 20
    }));
    assert!(!found_shape_eligible(FoundShapeEligibleArgs {
        mode: 2,
        nkeys: 1,
        null_safe: 0,
        fsrc0: 0,
        kx0: 0,
        kres0: 0,
        kvarno0: 0,
        has_on_quals: false,
        ftype0: 23,
        ktype0: 20
    }));
    assert!(unnest_month_hash_slot(19_000) < 4096);

    let mut keys = [5, 1, 5, 3, 1, 2];
    let n = sort_dedup_i64(&mut keys);
    assert_eq!(&keys[..n], &[1, 2, 3, 5]);
    assert_eq!(journal_rank_score(4, 4), 2);
    assert_eq!(journal_rank_score(0, 4), 1);
    assert_eq!(journal_rank_score(2, 4), 0);
    assert_eq!(hop_journal_attrs(2, 1, 3), (3, 1));
    assert_eq!(hop_journal_attrs(1, 1, 3), (1, 3));
    assert_eq!(
        classify_scope_weight_mode(4, false, false),
        ScopeWeightMode::Idempotent
    );
    assert_eq!(
        classify_scope_weight_mode(2, true, true),
        ScopeWeightMode::Loop
    );
    assert_eq!(
        classify_scope_weight_mode(2, true, false),
        ScopeWeightMode::Scalable
    );
    let (hi, lo) = split_i64_hi_lo(-123_456_789_012_345);
    assert_eq!(join_i64_hi_lo(hi, lo), -123_456_789_012_345);
    assert!(scope_parallel_body_cost(4, false, true, true, 100.0, 10_000.0) < 10_000.0);
}

#[cfg(feature = "host-pg")]
#[test]
fn test_derived_maint_restart_self_heal_and_reclaim_policies() {
    use sift_pg_f2_scope::preagg::derived_maint_api::maint_step::{
        restart_self_heal_needed, should_reclaim_after_step,
    };
    use sift_pg_f2_scope::preagg::derived_maint_api::step::should_defer_to_backpressure;

    // Self-heal on-disk failures_consec > 0 on maintenance restart.
    assert!(restart_self_heal_needed(true, 1));
    assert!(restart_self_heal_needed(true, 5));
    assert!(!restart_self_heal_needed(true, 0));
    assert!(!restart_self_heal_needed(false, 3));

    // Quarantine backpressure must remain active during building.
    assert!(should_defer_to_backpressure(true, true, true, false));
    assert!(should_defer_to_backpressure(true, true, false, true));
    assert!(!should_defer_to_backpressure(true, true, false, false));
    assert!(!should_defer_to_backpressure(false, true, true, true));
    assert!(!should_defer_to_backpressure(true, false, true, true));

    // FSM reclaim must run unconditionally after SIFT_MSTEP_MORE even when spent == true.
    assert!(should_reclaim_after_step(true, true, true, false, false));
    assert!(should_reclaim_after_step(false, true, true, true, false));
    assert!(!should_reclaim_after_step(true, false, true, false, true));
    assert!(should_reclaim_after_step(true, false, false, false, true));
}
