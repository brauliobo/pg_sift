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
