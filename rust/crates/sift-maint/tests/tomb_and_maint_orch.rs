//! Unit tests for `sift-maint::tomb_ops` and `sift-maint::orch`.

use sift_maint::orch::{
    LauncherAction, MaintServerCfg, MakeRoomAction, SIFT_STEP_DONE, SIFT_STEP_IDLE, VacMergeAction,
    count_sealed_kinds, eval_launcher_round, eval_make_room_step, eval_vacuum_merge_step,
    f1_step_should_defer, room_segments_threshold, self_promote_threshold, should_self_promote,
};
use sift_maint::tomb_alg::TombRec;
use sift_maint::tomb_ops::{
    PjdirError, SIFT_PJ_SUM_UNTAGGED, SIFT_PJ_SUM_WIDE_XID, SIFT_PJDIR_MAGIC, SIFT_PJDIR_V2_INIT,
    SIFT_PJDIR_V2_MAGIC, SIFT_PJDIR_V2_VERSION, SIFT_PJDIR_VERSION, SIFT_TOMB_DVEC, SIFT_TOMB_HOT,
    SIFT_TOMB_KEYADD, SIFT_TOMB_KEYCHG, SIFT_TOMB_LOCK, SIFT_TOMB_UPDATE, SIFT_WBUFPAGE_PJDIR,
    TombExtra, VERDICT_DELETES, VERDICT_KEEPS, VERDICT_UNKNOWN, build_journal_summary,
    chain_step_is_cycle, classify_mvcc_verdict, compute_sync_budget, grow_cap, has_deleted_in,
    mark_deleted_blocks, mark_deleted_offsets, mark_hot_offsets, plan_tomb_merge, run_heap_build,
    run_heap_sift_down, scan_tomb_batch, seghdr_read_info, seghdr_rewrite_extents,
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
