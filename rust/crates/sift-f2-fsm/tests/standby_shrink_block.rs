//! Regression tests for Track 12B standby shrink-blocker evaluation,
//! feedback-horizon clamping, and reusable-tail truncation under interior
//! feedback-pinned quarantine.

use core::cell::RefCell;

use sift_f2_fsm::pages::{FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::{
    FsmHorizons, QuarantinePeek, effective_standby_horizon, eval_shrink_block,
};
use sift_f2_fsm::repack::{
    RepackCommit, RepackEnv, RepackHost, RepackMode, RepackVisit, repack_lists,
};
use sift_f2_fsm::slab::slab_mark_allocated;
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SiftFsmExtent, SiftShrinkBlock, class_floor,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, SiftError};

#[test]
fn eval_shrink_block_ignores_stale_standby_when_lag_cleared() {
    let peek = QuarantinePeek::default();
    let horizons = FsmHorizons {
        standby_streams: false,
        standby_conflicts: true,
        ..FsmHorizons::default()
    };

    // Stale persisted SHRINK_ON_STANDBY must not override live standby_blocks_tail() == false.
    assert_eq!(
        eval_shrink_block(
            1000,
            &peek,
            &horizons,
            SiftShrinkBlock::Standby,
            SiftShrinkBlock::Open,
        ),
        SiftShrinkBlock::Open
    );
    assert_eq!(
        eval_shrink_block(
            1000,
            &peek,
            &horizons,
            SiftShrinkBlock::Standby,
            SiftShrinkBlock::TailPinned,
        ),
        SiftShrinkBlock::TailPinned
    );
    assert_eq!(
        eval_shrink_block(
            1000,
            &peek,
            &horizons,
            SiftShrinkBlock::Standby,
            SiftShrinkBlock::MetaSlabPinned,
        ),
        SiftShrinkBlock::MetaSlabPinned
    );
}

#[test]
fn eval_shrink_block_reports_standby_when_lag_active() {
    let peek = QuarantinePeek::default();
    let horizons = FsmHorizons {
        standby_streams: true,
        standby_conflicts: true,
        ..FsmHorizons::default()
    };

    assert_eq!(
        eval_shrink_block(
            1000,
            &peek,
            &horizons,
            SiftShrinkBlock::Open,
            SiftShrinkBlock::TailPinned,
        ),
        SiftShrinkBlock::Standby
    );
}

#[test]
fn eval_shrink_block_tiny_interior_quarantine_does_not_mask_tail_pin() {
    let horizons = FsmHorizons {
        standby_streams: false,
        standby_conflicts: true,
        ..FsmHorizons::default()
    };

    // Tiny interior quarantine (8 blocks out of 1000 -> below tail_enough) under feedback_xmin
    // or safety_window must not mask TailPinned or MetaSlabPinned.
    let feedback_peek = QuarantinePeek {
        blocks: 8,
        min_safexid: 500,
        horizon: 400,
        feedback_horizon: 450,
        ..QuarantinePeek::default()
    };
    let safety_peek = QuarantinePeek {
        blocks: 8,
        min_safexid: 500,
        horizon: 600,
        standby_horizon: 450,
        ..QuarantinePeek::default()
    };

    for peek in [feedback_peek, safety_peek] {
        for tail in [SiftShrinkBlock::TailPinned, SiftShrinkBlock::MetaSlabPinned] {
            assert_eq!(
                eval_shrink_block(1000, &peek, &horizons, SiftShrinkBlock::Open, tail),
                tail
            );
        }
        // When tail is Open (not pinned), feedback_xmin/safety_window still reports Standby.
        assert_eq!(
            eval_shrink_block(
                1000,
                &peek,
                &horizons,
                SiftShrinkBlock::Open,
                SiftShrinkBlock::Open,
            ),
            SiftShrinkBlock::Standby
        );
    }

    // Large quarantine (>= tail_enough) still reports Standby even if tail is pinned.
    let large_feedback_peek = QuarantinePeek {
        blocks: 300,
        ..feedback_peek
    };
    assert_eq!(
        eval_shrink_block(
            1000,
            &large_feedback_peek,
            &horizons,
            SiftShrinkBlock::Open,
            SiftShrinkBlock::TailPinned,
        ),
        SiftShrinkBlock::Standby
    );

    // Structural replay floor still reports Standby.
    let replay_peek = QuarantinePeek {
        struct_replay_blocked: true,
        ..QuarantinePeek::default()
    };
    assert_eq!(
        eval_shrink_block(
            1000,
            &replay_peek,
            &horizons,
            SiftShrinkBlock::Open,
            SiftShrinkBlock::TailPinned,
        ),
        SiftShrinkBlock::Standby
    );
}

#[test]
fn effective_standby_horizon_clamps_to_feedback_when_active() {
    assert_eq!(effective_standby_horizon(true, true, 600, 400), 400);
    assert_eq!(effective_standby_horizon(true, true, 300, 400), 300);
    assert_eq!(
        effective_standby_horizon(true, true, INVALID_FULL_XID, 400),
        400
    );
    assert_eq!(
        effective_standby_horizon(true, true, 600, INVALID_FULL_XID),
        600
    );
    assert_eq!(effective_standby_horizon(false, true, 600, 400), 600);
    assert_eq!(effective_standby_horizon(true, false, 600, 400), 600);
}

#[test]
fn repack_lists_truncates_reusable_tail_despite_interior_feedback_pinned_quarantine() {
    struct MockHost {
        root: [u8; BLCKSZ],
        q_blk: u32,
        q_page: [u8; BLCKSZ],
        f_blk: u32,
        f_page: [u8; BLCKSZ],
        hw: u32,
        commits: RefCell<Vec<RepackCommit>>,
    }

    impl RepackHost for MockHost {
        fn check_interrupts(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn high_water(&self) -> Result<u32, SiftError> {
            Ok(self.hw)
        }
        fn read_root(&self) -> Result<[u8; BLCKSZ], SiftError> {
            Ok(self.root)
        }
        fn read_chain_page(&self, _blk: u32) -> Result<[u8; BLCKSZ], SiftError> {
            Err(SiftError::invalid("unexpected chain read"))
        }
        fn read_list_page(&self, blk: u32, cls: u16) -> Result<[u8; BLCKSZ], SiftError> {
            if cls == SIFT_FSM_CLASS_QUEUE {
                assert_eq!(blk, self.q_blk);
                Ok(self.q_page)
            } else {
                assert_eq!(blk, self.f_blk);
                Ok(self.f_page)
            }
        }
        fn quarantine_lag(&self, _held: u64) -> Result<u64, SiftError> {
            Ok(INVALID_FULL_XID)
        }
        fn bridge_fenced(&self, _start: u32, _nblocks: u32, _safexid: u64) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn wal_snapshot_conflict(&self, _max_matured: u64) -> Result<(), SiftError> {
            Ok(())
        }
        fn claim_slab(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn recycle_tail_slabs(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn commit_repack(&self, commit: &RepackCommit) -> Result<(), SiftError> {
            self.commits.borrow_mut().push(commit.clone());
            Ok(())
        }
        fn phase_visit(&self, _visit: RepackVisit) {}
    }

    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    let q_blk = 3u32;
    let f_blk = 4u32;
    slab_mark_allocated(&mut root.slabs[0], BlockNo::new(q_blk)).expect("alloc q_blk");
    slab_mark_allocated(&mut root.slabs[0], BlockNo::new(f_blk)).expect("alloc f_blk");
    root.meta.meta_free_count = root.meta.meta_free_count.saturating_sub(2);

    // Interior quarantined extent [16, 24) pinned by standby feedback (safexid 500 >= feedback 400).
    root.meta.quarantine_head = q_blk;
    root.meta.quarantine_tail = q_blk;
    root.meta.quarantine_blocks = 8;
    root.meta.quarantine_extents = 1;
    root.root_v2.quarantine_min_safexid = 500;
    root.root_v2.quarantine_min_count = 1;

    // Already-reusable tail extent [32, 40) at the end of the file (hw = 40).
    let tail_cls = class_floor(8);
    root.meta.class_head[tail_cls] = f_blk;
    root.meta.class_free_extents[tail_cls] = 1;

    let mut root_buf = [0u8; BLCKSZ];
    root.encode_into(&mut root_buf, true).expect("encode root");

    let mut q_page = FsmListPage::new(SIFT_FSM_CLASS_QUEUE, 0, 0xFFFF_FFFF);
    q_page.entries.push(SiftFsmExtent::new(16, 8, 500));
    let mut q_buf = [0u8; BLCKSZ];
    q_page.encode_into(&mut q_buf, true).expect("encode q");

    let mut f_page = FsmListPage::new(tail_cls as u16, 0, 0xFFFF_FFFF);
    f_page.entries.push(SiftFsmExtent::new(32, 8, INVALID_FULL_XID));
    let mut f_buf = [0u8; BLCKSZ];
    f_page.encode_into(&mut f_buf, true).expect("encode f");

    let host = MockHost {
        root: root_buf,
        q_blk,
        q_page: q_buf,
        f_blk,
        f_page: f_buf,
        hw: 40,
        commits: RefCell::new(Vec::new()),
    };

    let eff = effective_standby_horizon(true, true, 600, 400);
    let env = RepackEnv {
        replayed: true,
        exclusive: true,
        vacuum_reading: false,
        trim_inner_slabs: false,
        is_index: true,
        is_relation: true,
        meta_move_active: false,
        max_root_slabs: 8,
        nblocks: 40,
        horizon: 600,
        standby_horizon: eff,
        standby_lag: INVALID_FULL_XID,
    };

    let (freed, new_hw) =
        repack_lists(&host, &env, true, RepackMode::Reclaim).expect("repack_lists");
    // Interior quarantine [16, 24) was NOT matured (freed == 0),
    // yet the already-reusable tail [32, 40) WAS truncated to hw = 32.
    assert_eq!(freed, 0);
    assert_eq!(new_hw, 32);

    let commits = host.commits.borrow();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].new_hw, Some(32));
    let committed_root = FsmRootPage::decode(&commits[0].new_root).expect("decode new_root");
    assert_eq!(committed_root.meta.quarantine_blocks, 8);
    assert_eq!(committed_root.meta.quarantine_extents, 1);
    assert_eq!(committed_root.meta.class_free_extents[tail_cls], 0);
}
