//! Integration tests for `sift-maint` live C-ABI FFI exports.

use core::sync::atomic::AtomicU64;

use sift_maint::horizon_ring::{horizon_ring_lagged, horizon_ring_record};
use sift_maint::types::{MaintKind, PacerTier};
use sift_maint::wal_budget::WalRateBucket;
use sift_pg_runtime::runtime::maint::policy::{
    CCrashReapEvent, CStandbyHorizon, CStandbyResult, CWalSenderSample, sift_f2_pace_deadline_us, sift_rs_crash_begin,
    sift_rs_crash_count_delete, sift_rs_crash_end, sift_rs_crash_reap_leftovers, sift_rs_crash_walk_rel,
    sift_rs_f2_pace_units, sift_rs_f2_step_budget, sift_rs_horizon_wraparound_urgent, sift_rs_standby_evaluate,
    sift_rs_vacuum_parallel_defer, sift_rs_vacuum_rewrite_budget, sift_rs_vacuum_rewrite_cap,
};
use sift_pg_runtime::runtime::pacer::{
    CPaceLoad, sift_pacer_decide, sift_pacer_delay_ms, sift_rs_pacer_cold_turn, sift_rs_pacer_feed_fg,
    sift_rs_pacer_rel_wal_boost_pct, sift_rs_pacer_should_yield, sift_rs_pacer_wal_rate_kbps,
    sift_rs_pacer_worker_budget_bytes,
};

#[test]
fn maint_pacer_horizon_standby_vacuum_and_crash() {
    // 1. Pacer decision & delay & WAL rate
    let load = CPaceLoad { active_oltp: 8, cpu_slots: 8, lat_ewma_us: 1000, lat_base_us: 1000, lock_yields: 0 };
    // SAFETY: valid stack `CPaceLoad` and `CPaceDecision`.
    let dec = unsafe { sift_pacer_decide(&load) };
    assert_eq!(dec.mode, 2); // THROTTLED
    // SAFETY: valid stack `CPaceDecision`.
    let p2_delay = unsafe { sift_pacer_delay_ms(&dec, PacerTier::P2 as u32, 0) };
    assert_eq!(p2_delay, -1);
    // SAFETY: valid stack `CPaceDecision`.
    let p1_delay = unsafe { sift_pacer_delay_ms(&dec, PacerTier::P1 as u32, 5) };
    assert!(p1_delay >= 20);
    assert_eq!(sift_rs_pacer_rel_wal_boost_pct(1_000_000, 100_000), 200);
    assert_eq!(sift_rs_pacer_wal_rate_kbps(0, 0, false, 100, true, 0), 4096);
    assert_eq!(sift_rs_pacer_worker_budget_bytes(64 << 20, 4, 2, 1, 1 << 20), 8 << 20);

    use core::sync::atomic::Ordering;
    use sift_maint::pacer_telemetry::{PacerFg, PacerWorker};
    let fg = PacerFg::default();
    let w = PacerWorker::default();
    w.starved_at[0].store(1_000_000, Ordering::Relaxed);
    sift_rs_pacer_feed_fg(&fg, 5000, 100);
    assert_eq!(fg.fg_lat_ewma_us.load(Ordering::Relaxed), 5000);
    assert_eq!(fg.fg_lat_base_us.load(Ordering::Relaxed), 5000);
    assert!(sift_rs_pacer_should_yield(&w, PacerTier::P2 as u32, 1000, 1_500_000));
    assert_eq!(sift_rs_pacer_cold_turn(&w, true, true, 10_000), (2, 0));
    assert_eq!(sift_rs_pacer_cold_turn(&w, false, false, 10_000), (0, 0));
    let (turn, pass) = sift_rs_pacer_cold_turn(&w, false, true, 10_000);
    assert_eq!(turn, 2);
    assert_eq!(pass, w.defer_until.load(Ordering::Acquire));
    assert_eq!(sift_rs_pacer_cold_turn(&w, false, true, pass as i64), (1, pass));

    // 2. Horizon ring, WAL reserve, standby, vacuum policy
    let ring = CStandbyHorizon::default();
    assert!(horizon_ring_record(&ring, 100_000_000, 500));
    assert!(!horizon_ring_record(&ring, 105_000_000, 600));
    assert!(horizon_ring_record(&ring, 120_000_000, 700));
    assert_eq!(horizon_ring_lagged(&ring, 165_000_000, 900), 500);
    let mut acc = 0u64;
    assert_eq!(sift_rs_f2_pace_units(&mut acc, 35), 2);
    assert_eq!(acc, 3);
    assert!(WalRateBucket::reserve_atomic(&AtomicU64::new(0), 1_000_000, 1024 * 1024, 1024) > 1_000_000);
    assert!(sift_rs_horizon_wraparound_urgent(200_000_000, 10, 200_000_000));
    assert_eq!(sift_f2_pace_deadline_us(1000, 5000, 2, 10), 21_000);
    assert_eq!(sift_rs_f2_step_budget(true), 32 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_cap(64), 64 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_budget(64, false, true), 64 << 20);
    assert_eq!(sift_rs_vacuum_rewrite_budget(64, true, true), u64::MAX);
    assert!(sift_rs_vacuum_parallel_defer(true, false));

    let senders = [CWalSenderSample {
        pid: 123,
        is_physical: true,
        is_catchup_or_streaming: true,
        sync_priority: 1,
        apply_lsn: 100,
        write_lsn: 200,
        flush_lsn: 200,
    }];
    let mut sres = CStandbyResult::default();
    sift_rs_standby_evaluate(100 + (70 << 20), &senders, false, true, &mut sres);
    assert!(sres.found && sres.blocks_tail);

    // 3. Crash marker & 3-crash quarantine escalation
    let tmp = std::env::temp_dir().join(format!("sift-w5b2-crash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let mut evs = [CCrashReapEvent::default(); 8];
    let kind = MaintKind::SlabFlush as u8;
    for attempt in 1..=3u32 {
        assert_eq!(sift_rs_crash_begin(&tmp, 0, 5, 99, kind, 4242), Ok(()));
        assert_eq!(sift_rs_crash_reap_leftovers(&tmp, 4242, 1000, &mut evs), Ok(1));
        assert_eq!(evs[0].crashes, attempt);
        assert_eq!(evs[0].escalate, attempt >= 3);
    }
    assert_eq!(sift_rs_crash_walk_rel(&tmp, 5, 99, false), Ok(Some("maintenance crashed the server 3 times".into())));
    assert_eq!(sift_rs_crash_walk_rel(&tmp, 5, 99, true), Ok(None));
    assert_eq!(sift_rs_crash_end(&tmp, 0), Ok(()));
    assert_eq!(sift_rs_crash_count_delete(&tmp, 5, 99, kind), Ok(()));
    let _ = std::fs::remove_dir_all(&tmp);
}
