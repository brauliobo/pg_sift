use sift_maint::horizon_holds::{HorizonHoldTable, MAX_VACUUM_READ_HOLDS, VacuumHoldKey};
use sift_maint::pacer::{PaceLoad, PacerMode, decide, delay_ms};
use sift_maint::progress_abi_types::{CBoundValue, CProgressHandle, CProgressRow, same_operation};
use sift_maint::shm_defer::{
    SIFT_MK_PEND_DEL_FOLD, SIFT_TIER_P0_UINT, SIFT_TIER_P1_UINT, fast_reserve, is_l0_drain, part_parallel, pool_of_tier,
};
use sift_maint::step_acct::f1_in_kind_backoff;
use sift_maint::step_policy::kind_backoff_ms;
use sift_maint::types::PacerTier;

#[test]
fn horizon_hold_table_keeps_the_first_fence_and_hides_it_behind_a_pin() {
    let mut tbl = HorizonHoldTable::new();
    let k = VacuumHoldKey { rel_id: 42, db_id: 7 };
    assert_eq!(tbl.own_fence(k), None);

    let (slot, needs_fence) = tbl.slot_for(k, false).unwrap();
    assert!(needs_fence);
    tbl.enter(slot, 1, false, 100);
    assert_eq!(tbl.slot_for(k, false), Some((slot, false)));
    tbl.enter(slot, 1, false, 200);
    assert_eq!(tbl.own_fence(k), Some(100));

    assert_eq!(tbl.slot_for(k, true), Some((slot, false)));
    tbl.enter(slot, 2, true, 0);
    assert_eq!(tbl.own_fence(k), None);
    tbl.on_subxact(true, 2, 1);
    assert_eq!(tbl.own_fence(k), Some(100));

    tbl.forget(k);
    assert_eq!(tbl.find(k, false), None);
}

#[test]
fn horizon_hold_table_has_no_slot_when_full() {
    let mut tbl = HorizonHoldTable::new();
    for rel_id in 1..=MAX_VACUUM_READ_HOLDS as u32 {
        let (slot, _) = tbl.slot_for(VacuumHoldKey { rel_id, db_id: 7 }, true).unwrap();
        tbl.enter(slot, 1, true, 0);
    }
    assert_eq!(tbl.slot_for(VacuumHoldKey { rel_id: 1000, db_id: 7 }, true), None);
}

#[test]
fn horizon_hold_table_subxact_commit_abort_and_release() {
    let mut tbl = HorizonHoldTable::new();
    let k = VacuumHoldKey { rel_id: 42, db_id: 7 };
    let (slot, _) = tbl.slot_for(k, false).unwrap();
    tbl.enter(slot, 1, false, 1234);
    tbl.enter(slot, 2, true, 0);
    tbl.on_subxact(true, 2, 1);
    assert_eq!(tbl.own_fence(k), Some(1234));
    tbl.on_subxact(false, 1, 0);
    tbl.on_subxact(true, 1, 0);
    assert_eq!(tbl.own_fence(k), Some(1234));
    tbl.on_subxact(true, 0, 0);
    assert_eq!(tbl.find(k, false), None);
}

#[test]
fn aborting_a_deep_pin_restores_the_outer_fence() {
    for depth in [32, 64, 257] {
        let mut table = HorizonHoldTable::new();
        let key = VacuumHoldKey { rel_id: 42, db_id: 7 };
        for _ in 0..depth {
            let (slot, _) = table.slot_for(key, false).unwrap();
            table.enter(slot, 1, false, 101);
        }
        let (slot, _) = table.slot_for(key, true).unwrap();
        table.enter(slot, 2, true, 0);
        assert_eq!(table.own_fence(key), None);
        table.on_subxact(true, 2, 1);
        assert_eq!(table.own_fence(key), Some(101));
        table.on_subxact(true, 1, 0);
        assert_eq!(table.find(key, false), None);
    }
}

#[test]
fn releasing_a_deep_read_preserves_the_pin_below_it() {
    let mut table = HorizonHoldTable::new();
    let key = VacuumHoldKey { rel_id: 42, db_id: 7 };
    for depth in 1..=33 {
        let pin = depth == 32;
        let (slot, _) = table.slot_for(key, pin).unwrap();
        table.enter(slot, 1, pin, 101);
    }
    table.release(key, false);
    assert_eq!(table.own_fence(key), None);
    table.release(key, true);
    assert_eq!(table.own_fence(key), Some(101));
    for _ in 1..32 {
        table.release(key, false);
    }
    assert_eq!(table.find(key, false), None);
    assert_eq!(table.own_fence(key), None);
}

#[test]
fn maint_policy_and_progress_helpers() {
    assert!(is_l0_drain(SIFT_MK_PEND_DEL_FOLD));
    assert!(part_parallel(SIFT_MK_PEND_DEL_FOLD, 5));
    assert!(!part_parallel(SIFT_MK_PEND_DEL_FOLD, 0));
    assert_eq!(fast_reserve(1), 0);
    assert_eq!(fast_reserve(3), 1);
    assert_eq!(fast_reserve(9), 3);
    assert_ne!(pool_of_tier(SIFT_TIER_P0_UINT), pool_of_tier(SIFT_TIER_P1_UINT));

    let b = CBoundValue::known(55);
    assert!(b.known && b.value == 55);
    assert!(!CBoundValue::unknown().known);

    let mut row = CProgressRow::default();
    row.handle = CProgressHandle { generation: 9, epoch: 123, slot: 1 };
    assert!(same_operation(&row, row.handle));
    assert!(!same_operation(&row, CProgressHandle { generation: 10, epoch: 123, slot: 1 }));
}

#[test]
fn pacer_decide_and_delay_ms_table() {
    use PacerMode::{Full, Moderate, Throttled};
    let l = |active_oltp, cpu_slots, lat_ewma_us, lat_base_us, lock_yields| PaceLoad {
        active_oltp,
        cpu_slots,
        lat_ewma_us,
        lat_base_us,
        lock_yields,
    };
    let cases = [
        (l(0, 8, 1000, 1000, 0), 0, Full, 0, [Some(0), Some(0), Some(0), Some(0)]),
        (l(1, 8, 1000, 1000, 0), 5, Full, 0, [Some(0), Some(5), Some(5), Some(5)]),
        (l(1, 4, 1000, 1000, 0), 0, Full, 0, [Some(0), Some(0), Some(0), Some(0)]),
        (l(2, 8, 1000, 1000, 0), 0, Moderate, 0, [Some(0), Some(2), Some(10), Some(10)]),
        (l(4, 8, 1000, 1000, 0), 0, Moderate, 500, [Some(0), Some(8), Some(20), Some(20)]),
        (l(0, 8, 2000, 1000, 0), 0, Moderate, 500, [Some(0), Some(8), Some(20), Some(20)]),
        (l(0, 8, 2400, 100, 0), 0, Moderate, 900, [Some(0), Some(13), Some(28), Some(28)]),
        (l(6, 8, 1000, 1000, 0), 0, Throttled, 0, [Some(0), Some(20), None, None]),
        (l(8, 8, 1000, 1000, 0), 0, Throttled, 333, [Some(0), Some(29), None, None]),
        (l(16, 8, 1000, 1000, 0), 0, Throttled, 1000, [Some(2), Some(50), None, None]),
        (l(0, 8, 3000, 1000, 0), 0, Throttled, 200, [Some(0), Some(26), None, None]),
        (l(0, 8, 1000, 1000, 1), 0, Throttled, 0, [Some(0), Some(20), None, None]),
        (l(0, 8, 1000, 1000, 0), 100, Full, 0, [Some(0), Some(100), Some(100), Some(100)]),
        (l(4, 8, 1000, 1000, 0), 100, Moderate, 500, [Some(0), Some(100), Some(100), Some(100)]),
        (l(2, 1, 1000, 1000, 0), 0, Throttled, 333, [Some(0), Some(29), None, None]),
    ];
    let tiers = [PacerTier::P0, PacerTier::P1, PacerTier::P2, PacerTier::P3];
    for (load, base_delay, mode, share_pm, delays) in cases {
        let d = decide(load);
        assert_eq!((d.mode, d.share_pm), (mode, share_pm), "{load:?}");
        for (tier, want) in tiers.into_iter().zip(delays) {
            assert_eq!(delay_ms(d, tier, base_delay), want, "{load:?} {tier:?}");
        }
    }
}

#[test]
fn maint_backoff_limit_and_in_backoff() {
    assert_eq!(kind_backoff_ms(1, 100, false, 250), 200);
    assert_eq!(kind_backoff_ms(2, 100, false, 250), 250);
    assert!(f1_in_kind_backoff(1_000_000, 1_000_000 - 249_000, 2, 100, false, 250));
    assert!(!f1_in_kind_backoff(1_000_000, 1_000_000 - 250_000, 2, 100, false, 250));
}
