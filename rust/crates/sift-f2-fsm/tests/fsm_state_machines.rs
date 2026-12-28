//! Unit tests for safe-Rust FSM slab, directory, queue, sweep, and
//! bulk-run state machines (`sift-f2-fsm`).

use sift_f2_fsm::coalesce::{extents_contain_block, sort_extents_and_max_end};
use sift_f2_fsm::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::{
    EvalStructHeadBlockArgs, eval_struct_head_block, eval_tail_blocker, summarize_queue_extents,
};
use sift_f2_fsm::slab::{
    SlabDirectory, bitmap_set_lowest, meta_below_reserve_raw, slab_dir_choose_take,
    slab_first_free, slab_flip_checked, slab_free_class, slab_init, slab_mark_allocated,
    slab_take_window, table_first_free,
};
use sift_f2_fsm::slab_reclaim::{
    build_relocated_chain_page, pending_meta_reclaimable_blocks, plan_host_move,
    plan_sparse_repack_floor, plan_tail_slab_move, slabs_drop_in_table, slabs_idle_from_table,
    spills_into_empty_tail_slab,
};
use sift_f2_fsm::struct_queue::{append_entries_to_page_buf, validate_struct_queue_entries};
use sift_f2_fsm::sweep::RelLocator;
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES,
    SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_SLAB_FIRST, SiftFsmExtent,
    SiftFsmSlab, SiftShrinkBlock,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, ExtentRange};

#[test]
fn slab_reclaim_host_move_tail_and_idle_drop() {
    let mut s0 = slab_init(BlockNo::new(2), 8).expect("s0");
    slab_mark_allocated(&mut s0, BlockNo::new(2)).expect("blk 2");
    let s1 = slab_init(BlockNo::new(64), 32).expect("s1");
    let mut slabs = vec![s0, s1];
    let mut mf = 7 + 32;
    let idle = slabs_idle_from_table(&slabs, mf, BlockNo::new(96), false, true, false);
    assert_eq!(idle.len(), 1);
    assert_eq!((idle[0].start, idle[0].nblocks), (72, 24));
    assert!(!spills_into_empty_tail_slab(
        &slabs,
        BlockNo::new(96),
        mf,
        &idle,
        31
    ));
    assert!(spills_into_empty_tail_slab(
        &slabs,
        BlockNo::new(96),
        mf,
        &idle,
        32
    ));

    slabs_drop_in_table(&mut slabs, &mut mf, &idle);
    assert_eq!(slabs.len(), 2);
    assert_eq!(slabs[1].nblocks, 8);
    assert_eq!(mf, 15);

    // Tail slab move planner.
    let mut tail = slab_init(BlockNo::new(200), 16).expect("tail");
    slab_mark_allocated(&mut tail, BlockNo::new(200)).expect("alloc");
    let merge_first = [0u32; 32];
    let mut mf_arr = merge_first;
    mf_arr[16] = 40;
    let planned = plan_tail_slab_move(&[s0, tail], BlockNo::new(216), 8, 16, &mf_arr, 1);
    assert_eq!(planned, Some(SiftFsmExtent::new(40, 16, 0)));

    // Chain host relocation plan and page build.
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    root.chain = 300;
    root.meta.meta_free_count = 40;
    let mut old_host = slab_init(BlockNo::new(300), 16).expect("host");
    slab_mark_allocated(&mut old_host, BlockNo::new(300)).expect("host page");
    let lower = slab_init(BlockNo::new(100), 16).expect("lower");
    let cp = FsmChainPage {
        chain: 0,
        slabs: vec![old_host, lower],
    };
    let mut dir = SlabDirectory {
        page_blks: vec![BlockNo::new(1), BlockNo::new(300)],
        chain_pages: vec![cp],
        index: Vec::new(),
        chain_dirty: vec![false],
    };
    dir.reindex(&root);
    let mv = plan_host_move(&dir, &root).expect("host move plan");
    assert_eq!(mv.owner_blk, BlockNo::new(300));
    assert_eq!(mv.target_start, BlockNo::new(100));

    let rebuilt = build_relocated_chain_page(
        &dir.chain_pages[0].slabs,
        0,
        BlockNo::new(300),
        1,
        BlockNo::new(100),
    )
    .expect("rebuilt chain page");
    assert_eq!(rebuilt.slabs[0].start, 100);
    assert_eq!(rebuilt.slabs[1].start, 300);
    assert_eq!(plan_sparse_repack_floor(&dir, &root), None);

    // Pending meta reclaimable blocks.
    assert_eq!(pending_meta_reclaimable_blocks(4, true, 16, 4, 20, 4), 16);
    assert_eq!(
        pending_meta_reclaimable_blocks(2, true, 32, 10, 20, 4),
        32 - 8
    );
    assert_eq!(pending_meta_reclaimable_blocks(0, true, 16, 4, 20, 4), 0);
}

#[test]
fn repack_lists_skips_wal_snapshot_conflict_under_exclusive_lock() {
    use core::cell::RefCell;
    use sift_f2_fsm::repack::{
        RepackCommit, RepackEnv, RepackHost, RepackMode, RepackVisit, repack_lists,
    };
    use sift_host::SiftError;

    struct MockHost {
        root: [u8; BLCKSZ],
        q_blk: u32,
        q_page: [u8; BLCKSZ],
        hw: u32,
        conflicts: RefCell<Vec<u64>>,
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
        fn read_list_page(&self, blk: u32, _cls: u16) -> Result<[u8; BLCKSZ], SiftError> {
            assert_eq!(blk, self.q_blk);
            Ok(self.q_page)
        }
        fn quarantine_lag(&self, _held: u64) -> Result<u64, SiftError> {
            Ok(INVALID_FULL_XID)
        }
        fn bridge_fenced(
            &self,
            _start: u32,
            _nblocks: u32,
            _safexid: u64,
        ) -> Result<bool, SiftError> {
            Ok(false)
        }
        fn wal_snapshot_conflict(&self, max_matured: u64) -> Result<(), SiftError> {
            self.conflicts.borrow_mut().push(max_matured);
            Ok(())
        }
        fn claim_slab(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn recycle_tail_slabs(&self) -> Result<(), SiftError> {
            Ok(())
        }
        fn commit_repack(&self, _commit: &RepackCommit) -> Result<(), SiftError> {
            Ok(())
        }
        fn phase_visit(&self, _visit: RepackVisit) {}
    }

    let make_host = || {
        let mut root = FsmRootPage::build_initial(BlockNo::new(2));
        let q_blk = 3u32;
        slab_mark_allocated(&mut root.slabs[0], BlockNo::new(q_blk)).expect("alloc q_blk");
        root.meta.meta_free_count = root.meta.meta_free_count.saturating_sub(1);
        root.meta.quarantine_head = q_blk;
        root.meta.quarantine_tail = q_blk;
        root.meta.quarantine_blocks = 8;
        root.meta.quarantine_extents = 1;
        root.root_v2.quarantine_min_safexid = 500;
        root.root_v2.quarantine_min_count = 1;
        let mut root_buf = [0u8; BLCKSZ];
        root.encode_into(&mut root_buf, true).expect("encode root");

        let mut q = FsmListPage::new(SIFT_FSM_CLASS_QUEUE, 0, 0xFFFF_FFFF);
        q.entries.push(SiftFsmExtent::new(32, 8, 500));
        let mut q_buf = [0u8; BLCKSZ];
        q.encode_into(&mut q_buf, true).expect("encode q");

        MockHost {
            root: root_buf,
            q_blk,
            q_page: q_buf,
            hw: 40,
            conflicts: RefCell::new(Vec::new()),
        }
    };

    let base_env = RepackEnv {
        replayed: true,
        exclusive: false,
        vacuum_reading: false,
        trim_inner_slabs: false,
        is_index: true,
        is_relation: true,
        meta_move_active: false,
        max_root_slabs: 8,
        nblocks: 40,
        horizon: 600,
        standby_horizon: INVALID_FULL_XID,
        standby_lag: INVALID_FULL_XID,
    };

    let host_online = make_host();
    let (freed, _) =
        repack_lists(&host_online, &base_env, true, RepackMode::Reclaim).expect("online");
    assert_eq!(freed, 8);
    assert_eq!(*host_online.conflicts.borrow(), vec![500]);

    let host_excl = make_host();
    let mut excl_env = base_env;
    excl_env.exclusive = true;
    let (freed, _) = repack_lists(&host_excl, &excl_env, true, RepackMode::Reclaim).expect("excl");
    assert_eq!(freed, 8);
    assert!(host_excl.conflicts.borrow().is_empty());
}
