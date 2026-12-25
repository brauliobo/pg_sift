//! Unit tests for `sift-maint::tomb_ops` and `sift-maint::orch`.

use sift_maint::orch::{
    LauncherAction, MaintServerCfg, MakeRoomAction, SIFT_STEP_BUSY, SIFT_STEP_DONE, SIFT_STEP_IDLE,
    VacMergeAction, count_sealed_kinds, eval_launcher_round, eval_make_room_step,
    eval_vacuum_merge_step, f1_step_should_defer, room_segments_threshold, self_promote_threshold,
    should_self_promote,
};
use sift_maint::tomb_alg::TombRec;
use sift_maint::tomb_ops::{
    PjdirError, SIFT_PJ_SUM_UNTAGGED, SIFT_PJ_SUM_WIDE_XID, SIFT_PJDIR_MAGIC, SIFT_PJDIR_V2_INIT,
    SIFT_PJDIR_V2_MAGIC, SIFT_PJDIR_V2_VERSION, SIFT_PJDIR_VERSION, SIFT_PT_WBUFDATA,
    SIFT_TOMB_DELETE, SIFT_TOMB_DVEC, SIFT_TOMB_HOT, SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG,
    SIFT_TOMB_LOCK, SIFT_TOMB_UPDATE, SIFT_WBUFPAGE_PJDIR, SIFT_WBUFPAGE_SEALED, TombExtra,
    VERDICT_DELETES, VERDICT_KEEPS, VERDICT_UNKNOWN, build_journal_summary, chain_step_is_cycle,
    classify_mvcc_verdict, compute_sync_budget, grow_cap, has_deleted_in, lane_is_open_tail,
    lane_should_seal, mark_deleted_blocks, mark_deleted_offsets, mark_hot_offsets, plan_tomb_merge,
    run_heap_build, run_heap_sift_down, scan_tomb_batch, seghdr_read_info, seghdr_rewrite_extents,
    should_skip_journal_page, tomb_chan_same, tomb_followed_dup, validate_pjdir_header,
};
use sift_maint::types::MaintMode;

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct FakeTomb {
    key: u64,
    xid: u32,
    cid: u32,
    succ: u64,
    kind: u16,
    flags: u16,
    seq: u32,
}

impl TombRec for FakeTomb {
    fn tomb_key(&self) -> u64 {
        self.key
    }
    fn tomb_seq(&self) -> u32 {
        self.seq
    }
    fn tomb_xid(&self) -> u32 {
        self.xid
    }
    fn tomb_kind(&self) -> u16 {
        self.kind
    }
}

impl TombExtra for FakeTomb {
    fn tomb_cid(&self) -> u32 {
        self.cid
    }
    fn tomb_succ(&self) -> u64 {
        self.succ
    }
    fn tomb_flags(&self) -> u16 {
        self.flags
    }
}

#[test]
fn tomb_sync_budget_and_merge_plan() {
    let b = compute_sync_budget(64 * 1024 * 1024, 4096, 65536, 0, false, true);
    assert_eq!(b.batch_budget, 2 * 1024 * 1024);
    assert_eq!(b.working, 32768);
    assert_eq!(b.limit, 1024 * 1024);
    assert_eq!(b.chunk, 8192);

    let m = compute_sync_budget(64 * 1024 * 1024, 4096, 65536, 0, true, true);
    assert_eq!(m.batch_budget, 32 * 1024 * 1024);
    assert_eq!(m.limit, m.working);

    let p1 = plan_tomb_merge(0, 0, 600, true, 1000);
    assert!(p1.into_main);
    assert!(!p1.flatten_after);
    assert!(!p1.spill_after);

    let p2 = plan_tomb_merge(100, 500, 100, true, 650);
    assert!(!p2.into_main);
    assert!(p2.flatten_after);
    assert!(p2.spill_after);

    assert_eq!(grow_cap(10, 25, 64), 64);
    assert_eq!(grow_cap(100, 150, 64), 200);
}

#[test]
fn tomb_batch_scan_and_followed_dup() {
    let batch = [
        FakeTomb {
            key: (5u64 << 16) | 1,
            xid: 20,
            kind: SIFT_TOMB_DVEC,
            ..Default::default()
        },
        FakeTomb {
            key: (5u64 << 16) | 2,
            xid: 10,
            kind: SIFT_TOMB_DVEC,
            ..Default::default()
        },
        FakeTomb {
            key: (5u64 << 16) | 3,
            xid: 15,
            succ: (5u64 << 16) | 4,
            kind: SIFT_TOMB_UPDATE,
            flags: SIFT_TOMB_HOT,
            ..Default::default()
        },
    ];
    let mut links = Vec::new();
    let (dvecs, oldest) = scan_tomb_batch(&batch, 0, |succ, pred| links.push((succ, pred)));
    assert_eq!(dvecs, 2);
    assert_eq!(oldest, 10);
    assert_eq!(links, vec![((5u64 << 16) | 4, (5u64 << 16) | 3)]);
    assert!(tomb_followed_dup(&batch, &batch[2]));
    assert!(!tomb_followed_dup(
        &batch,
        &FakeTomb {
            xid: 99,
            ..batch[2]
        }
    ));
}

#[test]
fn tomb_verdicts_and_block_offset_masks() {
    assert_eq!(
        classify_mvcc_verdict(true, 1, 2, false, false, false),
        VERDICT_DELETES
    );
    assert_eq!(
        classify_mvcc_verdict(true, 2, 2, false, false, false),
        VERDICT_KEEPS
    );
    assert_eq!(
        classify_mvcc_verdict(false, 0, 0, true, true, true),
        VERDICT_KEEPS
    );
    assert_eq!(
        classify_mvcc_verdict(false, 0, 0, false, true, true),
        VERDICT_DELETES
    );
    assert_eq!(
        classify_mvcc_verdict(false, 0, 0, false, false, false),
        VERDICT_UNKNOWN
    );

    let ents = [
        FakeTomb {
            key: (10u64 << 16) | 3,
            kind: SIFT_TOMB_DELETE,
            ..Default::default()
        },
        FakeTomb {
            key: (10u64 << 16) | 7,
            kind: SIFT_TOMB_UPDATE,
            flags: SIFT_TOMB_HOT,
            ..Default::default()
        },
        FakeTomb {
            key: (12u64 << 16) | 5,
            kind: SIFT_TOMB_LOCK,
            ..Default::default()
        },
    ];
    let mut bmask = [0u64; 1];
    assert!(mark_deleted_blocks(&ents, 10, Some(&mut bmask), |_| {
        VERDICT_DELETES
    }));
    assert_eq!(bmask[0], 1u64);
    assert!(has_deleted_in(&ents, 10, &[1u64], |_| VERDICT_DELETES));
    assert!(!has_deleted_in(&ents, 10, &[1u64 << 2], |_| {
        VERDICT_DELETES
    }));

    let mut omask = [0u64; 5];
    assert_eq!(
        mark_deleted_offsets(&ents, &mut omask, |_| VERDICT_DELETES),
        Ok(true)
    );
    assert_eq!(omask[0], (1u64 << 2) | (1u64 << 6));
    assert_eq!(
        mark_deleted_offsets(&ents, &mut omask, |_| VERDICT_UNKNOWN),
        Ok(false)
    );

    let mut hot_mask = [0u64; 5];
    assert_eq!(
        mark_hot_offsets(&ents, 0, (10u64 << 16) | 0xFFFF, &mut hot_mask),
        Ok(())
    );
    assert_eq!(hot_mask[0], 1u64 << 6);
}

#[test]
fn journal_summary_pruning_and_pjdir_validation() {
    let entries = [
        FakeTomb {
            xid: 100,
            kind: SIFT_TOMB_KEYCHG,
            flags: 5u16 << 2,
            ..Default::default()
        },
        FakeTomb {
            xid: 120,
            kind: SIFT_TOMB_KEYADD,
            flags: 12u16 << 2,
            ..Default::default()
        },
    ];
    let sum = build_journal_summary(42, 43, &entries);
    assert_eq!(sum.jcount, 2);
    assert_eq!(sum.min_xid, 100);
    assert_eq!(sum.max_xid, 120);
    assert_eq!(sum.flags & (SIFT_PJ_SUM_UNTAGGED | SIFT_PJ_SUM_WIDE_XID), 0);

    // Pruned by xmin > max_xid
    assert!(should_skip_journal_page(150, false, None, &sum));
    // Not pruned when xmin <= max_xid and tag matches
    let tag_hit = [1u64 << 5, 0, 0, 0];
    assert!(!should_skip_journal_page(110, true, Some(&tag_hit), &sum));
    // Pruned when tags do not overlap
    let tag_miss = [1u64 << 9, 0, 0, 0];
    assert!(should_skip_journal_page(110, true, Some(&tag_miss), &sum));

    assert!(tomb_chan_same(1, 50, [2, 3], 1, 50, [2, 3]));
    assert!(tomb_chan_same(1, 50, [2, 3], 1, 2, [2, 3]));
    assert!(!tomb_chan_same(1, 50, [2, 3], 1, 51, [2, 3]));

    assert_eq!(
        validate_pjdir_header(
            SIFT_PJDIR_V2_INIT + 56 * 2,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_V2_MAGIC,
            SIFT_PJDIR_V2_VERSION,
            2,
            true
        ),
        Ok(true)
    );
    assert_eq!(
        validate_pjdir_header(
            SIFT_PJDIR_V2_INIT + 56,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_V2_MAGIC,
            SIFT_PJDIR_V2_VERSION,
            1,
            false
        ),
        Err(PjdirError::BadChecksum)
    );
    assert_eq!(
        validate_pjdir_header(
            16,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_MAGIC,
            SIFT_PJDIR_VERSION,
            0,
            true
        ),
        Ok(false)
    );
    assert_eq!(
        validate_pjdir_header(
            8,
            SIFT_WBUFPAGE_PJDIR,
            SIFT_PJDIR_MAGIC,
            SIFT_PJDIR_VERSION,
            0,
            true
        ),
        Err(PjdirError::Damaged)
    );
}

#[test]
fn run_heap_seghdr_and_lane_helpers() {
    let keys = [30u64, 10, 20, 10, 5];
    let mut heap = [0u32, 1, 2, 3, 4];
    run_heap_build(&mut heap, |r| keys[r as usize]);
    assert_eq!(heap[0], 4);
    heap[0] = 0;
    run_heap_sift_down(&mut heap, 0, |r| keys[r as usize]);
    assert_eq!(heap[0], 1);

    let mut page = [0u8; 8192];
    seghdr_rewrite_extents(&mut page, &[(10, 4), (20, 8)], true, 99);
    let mut exts = [(0u32, 0u32); 4];
    let info = seghdr_read_info(&page, &mut exts);
    assert_eq!(info.nextents, 2);
    assert_eq!(info.live_first, 99);
    assert_eq!(exts[0], (10, 4));
    assert_eq!(exts[1], (20, 8));

    assert!(lane_is_open_tail(false, SIFT_PT_WBUFDATA, 7, 7, 0));
    assert!(!lane_is_open_tail(
        false,
        SIFT_PT_WBUFDATA,
        7,
        7,
        SIFT_WBUFPAGE_SEALED
    ));
    assert!(lane_should_seal(false, false, 10, 10, true));
    assert!(!lane_should_seal(false, false, 9, 10, true));
    assert!(chain_step_is_cycle(5000, 100, 4096));
    assert!(!chain_step_is_cycle(50, 100, 4096));
}

#[test]
fn maint_orch_policies() {
    let mut cfg = MaintServerCfg::new();
    assert!(cfg.async_enabled());
    assert!(!cfg.workers_disabled());
    cfg.max_workers = 0;
    assert!(cfg.workers_disabled());
    assert!(!cfg.async_enabled());

    assert_eq!(MaintServerCfg::clamp_legacy_cap(4, 3, 1), 2);
    assert_eq!(MaintServerCfg::clamp_legacy_cap(4, 2, 5), 0);
    assert!(MaintServerCfg::should_dispatch_after_enqueue(
        MaintMode::Dynamic,
        true,
        false
    ));
    assert!(!MaintServerCfg::should_dispatch_after_enqueue(
        MaintMode::Launcher,
        true,
        false
    ));

    assert_eq!(
        eval_launcher_round(false, true, 1, 1, true, false, false, false, 2000),
        LauncherAction::SleepUntilWoken
    );
    assert_eq!(
        eval_launcher_round(false, true, 1, 1, true, false, true, false, 2000),
        LauncherAction::NapMs(15000)
    );
    assert_eq!(
        eval_launcher_round(false, true, 2, 1, false, false, false, false, 1500),
        LauncherAction::KickAndNapMs(1500)
    );

    assert_eq!(self_promote_threshold(true), 4);
    assert_eq!(self_promote_threshold(false), 64);
    assert!(should_self_promote(4, 4, false, false));
    assert!(!should_self_promote(4, 4, true, false));
    assert_eq!(room_segments_threshold(100, 0), 84);
    assert_eq!(room_segments_threshold(100, 12), 12);
    assert_eq!(count_sealed_kinds([1, 2, 3, 2, 3, 4]), 2);
    assert!(f1_step_should_defer(1, true));
    assert!(!f1_step_should_defer(0, true));

    assert_eq!(
        eval_make_room_step(SIFT_STEP_IDLE, 42),
        MakeRoomAction::WaitClaim(42)
    );
    assert_eq!(
        eval_make_room_step(SIFT_STEP_DONE, 0),
        MakeRoomAction::Continue
    );
    assert_eq!(eval_make_room_step(SIFT_STEP_BUSY, 0), MakeRoomAction::Stop);

    assert_eq!(
        eval_vacuum_merge_step(SIFT_STEP_IDLE, 7, true, true, 0, 100),
        VacMergeAction::WaitClaim(7)
    );
    assert_eq!(
        eval_vacuum_merge_step(SIFT_STEP_DONE, 0, true, true, 150, 100),
        VacMergeAction::StopDeferred(150)
    );
    assert_eq!(
        eval_vacuum_merge_step(SIFT_STEP_DONE, 0, false, true, 50, 100),
        VacMergeAction::StopDone
    );
}
