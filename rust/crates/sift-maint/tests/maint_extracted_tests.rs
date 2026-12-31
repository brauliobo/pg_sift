use sift_maint::horizon_holds::{HorizonHoldTable, VacuumHoldFrame, VacuumHoldKey};
use sift_maint::progress_abi_types::{CBoundValue, CProgressHandle, CProgressRow, same_operation};
use sift_maint::shm_defer::{
    SIFT_MK_PEND_DEL_FOLD, SIFT_TIER_P0_UINT, SIFT_TIER_P1_UINT, fast_reserve, is_l0_drain, part_parallel, pool_of_tier,
};

#[test]
fn horizon_hold_table_subxact_commit_abort_and_release() {
    let mut tbl = HorizonHoldTable::new();
    let k = VacuumHoldKey { rel_id: 42, db_id: 7 };
    let idx = tbl.find(k, true);
    assert_eq!(idx, Some(0));
    tbl.holds[0].depth = 2;
    tbl.holds[0].pin_depth = 1;
    tbl.holds[0].fence = 1234;
    tbl.holds[0].nframes = 2;
    tbl.holds[0].frames[0] = VacuumHoldFrame { subxid: 1, is_pin: false };
    tbl.holds[0].frames[1] = VacuumHoldFrame { subxid: 2, is_pin: true };

    // Abort subxid 2 removes the pin frame and decrements depth & pin_depth.
    tbl.on_subxact(true, 2, 1);
    assert_eq!(tbl.holds[0].depth, 1);
    assert_eq!(tbl.holds[0].pin_depth, 0);
    assert_eq!(tbl.holds[0].nframes, 1);

    // Commit subxid 1 reparents to 0.
    tbl.on_subxact(false, 1, 0);
    assert_eq!(tbl.holds[0].frames[0].subxid, 0);

    // Release drops depth to 0 and clears slot.
    tbl.release(k, false);
    assert_eq!(tbl.find(k, false), None);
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
