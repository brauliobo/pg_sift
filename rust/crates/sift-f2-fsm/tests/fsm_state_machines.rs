//! Unit tests for safe-Rust FSM slab, directory, queue, sweep, and
//! bulk-run state machines (`sift-f2-fsm`).
#![allow(clippy::expect_used)]

use sift_f2_fsm::coalesce::{extents_contain_block, sort_extents_and_max_end};
use sift_f2_fsm::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::{eval_struct_head_block, eval_tail_blocker, summarize_queue_extents};
use sift_f2_fsm::slab::{
    SlabDirectory, bitmap_set_lowest, meta_below_reserve_raw, slab_dir_choose_take,
    slab_first_free, slab_flip_checked, slab_free_class, slab_init, slab_mark_allocated,
    slab_take_window, slabs_ok, table_first_free,
};
use sift_f2_fsm::slab_reclaim::{
    build_relocated_chain_page, pending_meta_reclaimable_blocks, plan_host_move,
    plan_sparse_repack_floor, plan_tail_slab_move, slabs_drop_in_table, slabs_idle_from_table,
    spills_into_empty_tail_slab,
};
use sift_f2_fsm::struct_queue::{append_entries_to_page_buf, validate_struct_queue_entries};
use sift_f2_fsm::sweep::{RelLocator, split_orphan_gap};
use sift_f2_fsm::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES,
    SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_STRUCT_BATCH, SIFT_FSM_SLAB_FIRST, SiftFsmExtent,
    SiftFsmSlab, SiftShrinkBlock,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, ExtentRange};

#[test]
fn slab_table_bitmap_and_window_helpers() {
    let mut s0 = slab_init(BlockNo::new(2), 8).expect("slab0");
    let mut s1 = slab_init(BlockNo::new(100), 16).expect("slab1");
    assert!(slabs_ok(&[s0, s1], 4));
    assert!(!slabs_ok(&[s0, s1], 1));

    // Checked flip rejects double-free and double-alloc.
    slab_flip_checked(&mut s0, BlockNo::new(2), false).expect("alloc blk 2");
    assert!(slab_flip_checked(&mut s0, BlockNo::new(2), false).is_err());
    slab_flip_checked(&mut s0, BlockNo::new(2), true).expect("free blk 2");
    assert!(slab_flip_checked(&mut s0, BlockNo::new(2), true).is_err());

    // Window take allocates up to max_take within 32-block span.
    let (lo, mask, got) = slab_take_window(&mut s1, 5);
    assert_eq!((lo, mask, got), (100, 0b1_1111, 5));
    assert_eq!(slab_first_free(&s1), Some(BlockNo::new(105)));

    // Size-class selection with and without split.
    let mut counts = [0u32; SIFT_FSM_NCLASSES];
    counts[2] = 1;
    counts[5] = 2;
    assert_eq!(slab_free_class(&counts, 3, true), Some(5));
    assert_eq!(slab_free_class(&counts, 3, false), Some(2));
    assert_eq!(slab_free_class(&counts, 0, false), None);

    // Table first-free prefers partial over empty slabs when requested.
    let s_empty = slab_init(BlockNo::new(200), 16).expect("empty");
    let s_partial = s1;
    assert_eq!(
        table_first_free(&[s_empty, s_partial], 0, true, true),
        Some(1)
    );
    assert_eq!(
        table_first_free(&[s_empty, s_partial], 0, true, false),
        Some(0)
    );

    // O(1) lowest-bit bitmap tracking.
    let mut bits = [0u64; 2];
    let mut lowest = -1;
    bitmap_set_lowest(&mut bits, &mut lowest, 70, true);
    assert_eq!(lowest, 70);
    bitmap_set_lowest(&mut bits, &mut lowest, 5, true);
    assert_eq!(lowest, 5);
    bitmap_set_lowest(&mut bits, &mut lowest, 5, false);
    assert_eq!(lowest, 70);
    bitmap_set_lowest(&mut bits, &mut lowest, 70, false);
    assert_eq!(lowest, -1);

    assert_eq!(slab_dir_choose_take(4, 0, 3, false), Some(0));
    assert_eq!(slab_dir_choose_take(4, 0, 2, false), Some(2));
    assert_eq!(slab_dir_choose_take(4, 0, 2, true), Some(0));
    assert!(meta_below_reserve_raw(7, 1, 0, 0));
    assert!(!meta_below_reserve_raw(8, 1, 0, 0));
    assert!(meta_below_reserve_raw(12, 4, 1, 0));
}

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
fn list_insert_struct_queue_sweep_and_bulk_run() {
    // Descending sorted list insert.
    let mut page = [0u8; BLCKSZ];
    let mut lp = FsmListPage::new(0, 0, BlockNo::INVALID.as_u32());
    lp.encode_into(&mut page, true).expect("init list page");
    let batch = [
        SiftFsmExtent::new(10, 1, 0),
        SiftFsmExtent::new(50, 1, 0),
        SiftFsmExtent::new(30, 1, 0),
    ];
    let taken = FsmListPage::insert_sorted_desc_in_buf(&mut page, &batch).expect("insert");
    assert_eq!(taken, 3);
    let dec = FsmListPage::decode(&page, 0).expect("decode");
    let starts: Vec<u32> = dec.entries.iter().map(|e| e.start).collect();
    assert_eq!(starts, vec![50, 30, 10]);

    // Append structural & quarantine entries with validation.
    let mut sq_page = [0u8; BLCKSZ];
    let mut sq = FsmListPage::new(
        SIFT_FSM_CLASS_STRUCT_Q,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    sq.struct_head = 3;
    sq.encode_into(&mut sq_page, true).expect("init sq");
    let exts = [
        ExtentRange::single(BlockNo::new(40)).expect("e1"),
        ExtentRange::single(BlockNo::new(41)).expect("e2"),
    ];
    let is_q = append_entries_to_page_buf(&mut sq_page, &exts, 7, true, 4).expect("append sq");
    assert!(!is_q);
    let dec_sq = FsmListPage::decode(&sq_page, SIFT_FSM_CLASS_STRUCT_Q).expect("decode sq");
    validate_struct_queue_entries(&dec_sq.entries, 7).expect("valid struct entries");
    assert!(validate_struct_queue_entries(&dec_sq.entries, 6).is_err());

    let mut q_page = [0u8; BLCKSZ];
    let mut qp = FsmListPage::new(
        SIFT_FSM_CLASS_QUEUE,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    qp.encode_into(&mut q_page, true).expect("init q");
    let is_q2 = append_entries_to_page_buf(&mut q_page, &exts, 99, true, 4).expect("append q");
    assert!(is_q2);

    // Quarantine summarize + head blockers + tail blocker.
    let q_exts = [
        SiftFsmExtent::new(10, 1, 50),
        SiftFsmExtent::new(11, 1, 30),
        SiftFsmExtent::new(12, 1, 30),
    ];
    let (pad, min_xid) = summarize_queue_extents(&q_exts);
    assert_eq!(min_xid, 30);
    assert_eq!(pad >> 16, 2);
    assert_eq!(pad & 0xFFFF, 1);
    assert_eq!(summarize_queue_extents(&[]), (0, INVALID_FULL_XID));

    assert_eq!(
        eval_struct_head_block(5, 5, 100, 0, true, 50, 100, false, 0, 0),
        (true, false)
    );
    assert_eq!(
        eval_struct_head_block(
            10,
            5,
            100,
            SIFT_FSM_PAGE_STRUCT_BATCH,
            true,
            50,
            120,
            false,
            0,
            0
        ),
        (false, true)
    );
    assert_eq!(
        eval_tail_blocker(100, 100, 20, 0, true),
        SiftShrinkBlock::MetaSlabPinned
    );
    assert_eq!(
        eval_tail_blocker(100, 100, 20, 2, false),
        SiftShrinkBlock::TailPinned
    );

    // Orphan tag + slab-boundary gap split + bulk run helpers.
    let (tag, idx) = RelLocator::new(1663, 5, 12345).tag_and_slot();
    assert_ne!(tag, 0);
    assert!(idx < 126);

    let slabs = [
        SiftFsmSlab {
            start: 10,
            nblocks: SIFT_FSM_SLAB_FIRST,
            free: [0; 4],
        },
        SiftFsmSlab {
            start: 30,
            nblocks: 8,
            free: [0; 4],
        },
    ];
    let mut sidx = 0usize;
    let gaps = split_orphan_gap(5, 40, &slabs, &mut sidx).expect("split gaps");
    let raw: Vec<(u32, u32)> = gaps.iter().map(|g| (g.start.as_u32(), g.nblocks)).collect();
    assert_eq!(raw, vec![(5, 5), (10, 8), (18, 12), (30, 8), (38, 2)]);

    let mut bulk = [(50u32, 4u32), (10, 8), (20, 2)];
    let max_end = sort_extents_and_max_end(&mut bulk, 1000).expect("sort bulk");
    assert_eq!(max_end, 54);
    assert_eq!(bulk[0], (10, 8));
    assert!(extents_contain_block(&bulk, 15));
    assert!(!extents_contain_block(&bulk, 18));
    assert!(sort_extents_and_max_end(&mut [(u32::MAX - 2, 10)], u32::MAX - 1).is_err());
}

#[test]
fn fsm_ops_helpers_class_selection_compaction_and_slab_index() {
    use sift_f2_fsm::ops_helpers::{
        append_mvcc_release_in_buf, apply_promoted_to_root, build_slab_dir_index,
        check_root_page_buf, choose_below_extent, choose_lowest_class, choose_reuse_class,
        compact_queue_page_buf, find_slab_in_sorted, fits_bounded_repack, fsm_class_ceil,
        fsm_xid_matured, init_chain_page_buf, init_list_page_buf, pop_list_head_in_buf,
        root_alloc_summary, seal_root_page_buf, slab_free_runs, sweep_coalesce_adjacent,
        total_list_extents,
    };

    let mut starts = [BlockNo::INVALID.as_u32(); SIFT_FSM_NCLASSES];
    starts[2] = 50;
    starts[4] = 20;
    assert_eq!(choose_lowest_class(1, false, &starts), 4);
    assert_eq!(choose_lowest_class(1, true, &starts), 2);
    assert_eq!(
        choose_below_extent(6, 100, true, false, &starts),
        Some((6, 4))
    );
    assert_eq!(
        choose_reuse_class(16, 1, 4, 16, false, &starts),
        Some((3, 4))
    );
    assert_eq!(fsm_class_ceil(5).expect("ceil 5"), 3);

    let mut root_buf = [0u8; BLCKSZ];
    let root = FsmRootPage::build_initial(BlockNo::new(2));
    root.encode_into(&mut root_buf, true).expect("encode root");
    seal_root_page_buf(&mut root_buf);
    check_root_page_buf(&root_buf).expect("valid root");
    let (q, sp, reusable, _, below) = root_alloc_summary(&root_buf).expect("summary");
    assert!((q, sp, reusable, below) == (false, false, 0, true));

    // List pop & MVCC release + queue compaction.
    let mut lp_buf = [0u8; BLCKSZ];
    init_list_page_buf(&mut lp_buf, 0, 0, BlockNo::INVALID.as_u32());
    let _ = FsmListPage::insert_sorted_desc_in_buf(&mut lp_buf, &[SiftFsmExtent::new(10, 1, 0)])
        .expect("insert");
    let (popped, emptied) = pop_list_head_in_buf(&mut lp_buf, 0).expect("pop");
    assert_eq!(popped.start, 10);
    assert_eq!(emptied, Some(BlockNo::INVALID.as_u32()));

    let mut q_buf = [0u8; BLCKSZ];
    let mut q_page = FsmListPage::new(
        SIFT_FSM_CLASS_QUEUE,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    q_page.encode_into(&mut q_buf, true).expect("init q");
    let rels = [ExtentRange::new(BlockNo::new(80), 4).expect("r1")];
    // Mutate root_buf in-place (leaving CRC stale) as C callers do mid-XLog before sealing.
    root_buf[24 + 12] ^= 1;
    append_mvcc_release_in_buf(&mut root_buf, &mut q_buf, &rels, INVALID_FULL_XID)
        .expect("mvcc release on unsealed root");
    let mut dec_root = FsmRootPage::decode(&root_buf).expect("sealed after mvcc release");
    assert_eq!(dec_root.root_v2.quarantine_min_safexid, INVALID_FULL_XID);
    assert_eq!(dec_root.root_v2.quarantine_min_count, 1);
    let mut q_exts_zero = [SiftFsmExtent::new(80, 4, INVALID_FULL_XID)];
    apply_promoted_to_root(
        &mut dec_root.meta,
        &mut dec_root.root_v2,
        &mut q_exts_zero,
        &[0],
        &[4],
    );
    assert_eq!(dec_root.root_v2.quarantine_min_count, 0);
    let mut elig = [true; 64];
    assert!(compact_queue_page_buf(&mut q_buf, &mut elig).expect("compact"));

    // Chain page init + slab dir index + free runs + sweep coalesce.
    let mut cp_buf = [0u8; BLCKSZ];
    init_chain_page_buf(&mut cp_buf, BlockNo::new(100), 16).expect("init chain");
    let s1 = slab_init(BlockNo::new(200), 8).expect("s1");
    let mut s2 = slab_init(BlockNo::new(50), 8).expect("s2");
    slab_mark_allocated(&mut s2, BlockNo::new(52)).expect("alloc 52");
    let (order, _fb, _pb, lf, lp) = build_slab_dir_index(&[(s1, 0, false), (s2, 1, true)]);
    assert_eq!(order, vec![1, 0]);
    assert_eq!(lf, 0);
    assert_eq!(lp, -1);
    assert_eq!(find_slab_in_sorted(&[(50, 8), (200, 8)], 205), Some(1));
    assert_eq!(slab_free_runs(&s2), vec![(50, 2), (53, 5)]);

    let mut last = (10u32, 4u32);
    assert!(sweep_coalesce_adjacent(true, &mut last, 14, 6));
    assert_eq!(last, (10, 10));
    assert!(fsm_xid_matured(
        10,
        false,
        INVALID_FULL_XID,
        false,
        20,
        INVALID_FULL_XID
    ));
    assert_eq!(total_list_extents(&root.meta), 0);
    assert!(fits_bounded_repack(&root.meta));
}

#[test]
fn repack_slab_ops_and_alloc_state_machines() {
    use sift_f2_fsm::alloc_ops::{
        check_stream_capacity, pick_free_slab_owner, release_batch_chunks,
        slab_flip_and_update_dir_bits,
    };
    use sift_f2_fsm::repack::{
        merge_runs_and_coalesce, queue_head_has_room, root_is_maintenance_idle, split_runs,
        tail_start,
    };
    use sift_f2_fsm::slab_ops::{
        MetaPoolDryTable, SlabAddress, SlabMemoCache, apply_empty_victim_on_pages,
        apply_suffix_victim_on_pages, eval_meta_batch_take, expand_pool_window,
        find_slab_owner_in_addrs, slab_set_in_page, stamp_detached_release_page,
    };
    use sift_f2_fsm::slab_reclaim::{EmptySlabVictim, SuffixTrimVictim};
    use sift_f2_fsm::sweep::{AllocTouchTracker, SweepAccumulator, SweepPlan};
    use sift_f2_wire::page::SIFT_FSM_BLKNO;

    // 1. Repack merge, overlap rejection, tail cut, and class splitting.
    let mut listed = vec![(20u32, 4u32), (40u32, 8u32)];
    let merged =
        merge_runs_and_coalesce(&mut listed, vec![(10, 10)], true, || {}).expect("merge adjacent");
    assert_eq!(merged.runs, vec![(10, 14), (40, 8)]);
    assert_eq!(merged.largest, 14);
    assert_eq!(tail_start(&merged, 48, None), 40);
    assert_eq!(tail_start(&merged, 48, Some((40, 4))), 44);
    let mut ov = vec![(10u32, 5u32)];
    assert!(merge_runs_and_coalesce(&mut ov, vec![(14, 2)], true, || {}).is_err());
    let split = split_runs(&merged, &listed, None, 40);
    assert_eq!(split[1].starts.len(), 1); // 2 blocks
    assert_eq!(split[2].starts.len(), 1); // 4 blocks
    assert_eq!(split[3].starts.len(), 1); // 8 blocks

    // 2. Root idle check + queue room + meta batch take + pool window expansion.
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    let mut root_buf = [0u8; BLCKSZ];
    root.encode_into(&mut root_buf, true).expect("encode root");
    assert!(root_is_maintenance_idle(&root_buf).expect("idle"));
    let s1 = slab_init(BlockNo::new(64), 64).expect("s1");
    root.slabs.push(s1);
    root.meta.meta_free_count += 64;
    root.encode_into(&mut root_buf, true)
        .expect("encode root 2");
    assert!(!root_is_maintenance_idle(&root_buf).expect("not idle with extra slab"));
    let lim = eval_meta_batch_take(&root_buf, false, false, 32).expect("take");
    assert!(lim > 0);
    assert_eq!(expand_pool_window(100, 0b10101, 32), vec![100, 102, 104]);

    let mut q_buf = [0u8; BLCKSZ];
    let mut q_page = FsmListPage::new(
        SIFT_FSM_CLASS_QUEUE,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    q_page.encode_into(&mut q_buf, true).expect("q");
    assert!(queue_head_has_room(&q_buf, 4).expect("room"));

    // 3. Suffix trim & empty victim on pages + in-page slab_set + pick_free_slab_owner.
    let sv = SuffixTrimVictim {
        start: BlockNo::new(64),
        old_nblocks: 64,
        keep: 32,
        owner_blk: BlockNo::new(SIFT_FSM_BLKNO),
        nslabs: 2,
    };
    let sres = apply_suffix_victim_on_pages(&mut root_buf, None, &sv, 128).expect("suffix");
    assert!(sres.accepted && sres.at_end && sres.new_hw == 96 && sres.trim_nblocks == 32);

    let ev = EmptySlabVictim {
        start: BlockNo::new(64),
        nblocks: 32,
        owner_blk: BlockNo::new(SIFT_FSM_BLKNO),
        prev_blk: BlockNo::INVALID,
        lone_host: false,
        nslabs_after: 1,
    };
    let eres =
        apply_empty_victim_on_pages(&mut root_buf, None, None, &ev, 96, true).expect("empty");
    assert!(eres.accepted && eres.at_end && eres.new_hw == 64);

    let picked = pick_free_slab_owner(&root_buf, false, 0, |_| unreachable!()).expect("pick");
    assert_eq!(picked, Some((SIFT_FSM_BLKNO, 0, 0)));

    slab_set_in_page(
        &mut root_buf,
        None,
        BlockNo::new(SIFT_FSM_BLKNO),
        BlockNo::new(3),
        false,
    )
    .expect("alloc blk 3 in page");
    slab_set_in_page(
        &mut root_buf,
        None,
        BlockNo::new(SIFT_FSM_BLKNO),
        BlockNo::new(3),
        true,
    )
    .expect("free blk 3 in page");

    let mut slab = slab_init(BlockNo::new(2), 8).expect("slab");
    let mut hf = [0u64; 1];
    let mut hp = [0u64; 1];
    let mut lf = -1;
    let mut lp = -1;
    slab_flip_and_update_dir_bits(
        &mut slab,
        BlockNo::new(2),
        false,
        false,
        0,
        &mut hf,
        &mut hp,
        &mut lf,
        &mut lp,
    )
    .expect("flip");
    assert_eq!((lf, lp), (0, 0));

    // 4. Detached release page stamping.
    let mut sq_buf = [0u8; BLCKSZ];
    let mut sq = FsmListPage::new(
        SIFT_FSM_CLASS_STRUCT_Q,
        SIFT_FSM_PAGE_STRUCT_BATCH,
        BlockNo::INVALID.as_u32(),
    );
    sq.entries.push(SiftFsmExtent::new(10, 1, 0));
    sq.encode_into(&mut sq_buf, true).expect("sq");
    let (cnt, old_next) = stamp_detached_release_page(
        &mut sq_buf,
        50,
        SIFT_FSM_CLASS_STRUCT_Q,
        1,
        50,
        777,
        false,
        0,
    )
    .expect("stamp");
    assert_eq!((cnt, old_next), (1, BlockNo::INVALID.as_u32()));
    let sq_dec = FsmListPage::decode(&sq_buf, SIFT_FSM_CLASS_STRUCT_Q).expect("dec sq");
    assert_eq!(sq_dec.entries[0].fence, 777);
    assert_eq!(sq_dec.next_blk, BlockNo::INVALID.as_u32());

    // 5. Caches, trackers, sweep accumulator, and stream capacity helpers.
    let loc = RelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 3,
    };
    let mut dry = MetaPoolDryTable::new();
    dry.set_dry(loc, true);
    assert!(!dry.should_try_refill(loc, 3));
    assert!(!dry.should_try_refill(loc, 3));
    assert!(dry.should_try_refill(loc, 3));
    dry.forget(loc);
    assert!(dry.should_try_refill(loc, 3));

    let mut memos = SlabMemoCache::new();
    memos.put(
        loc,
        10,
        5,
        vec![SlabAddress {
            start: 100,
            end: 132,
            owner: 10,
        }],
    );
    let (addrs, _) = memos.lookup(loc, 10, 5).expect("hit");
    assert_eq!(find_slab_owner_in_addrs(addrs, 115), Some(10));
    assert_eq!(find_slab_owner_in_addrs(addrs, 132), None);

    let mut tracker = AllocTouchTracker::new();
    tracker.track(loc, 2);
    assert_eq!(tracker.abort_subxact(2), vec![loc]);
    tracker.track(loc, 3);
    tracker.commit_subxact(3, 1);
    assert_eq!(tracker.drain_all(), vec![loc]);

    let mut acc = SweepAccumulator::new();
    acc.record(0, 0, 2);
    acc.record(0, 2, 8);
    acc.record(0, 14, 6);
    match acc.finish(20, &[]).expect("sweep") {
        SweepPlan::Complete {
            orphans,
            total_blocks,
        } => {
            assert_eq!(total_blocks, 4);
            assert_eq!(
                orphans,
                vec![ExtentRange::new(BlockNo::new(10), 4).expect("o")]
            );
        }
        SweepPlan::Aborted(r) => panic!("unexpected abort: {r:?}"),
    }

    assert!(check_stream_capacity(16, 4, 4, 4).is_ok());
    assert!(check_stream_capacity(16, 4, 3, 4).is_err());
    assert_eq!(release_batch_chunks(5), vec![(0, 5)]);
}
