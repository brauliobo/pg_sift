#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Wire-format ABI parity, slab hysteresis, bit-51 struct-queue state machine,
//! `rc18` standby/rehome fixes, skew-binary directory, and orphan-sweep tests.

use core::mem::{offset_of, size_of};

use sift_abi::SiftStatus;
use sift_f2_wire::caps::{
    SIFT_COMPAT_FSM_STRUCT_Q, SIFT_F2_FMT_2_4, SIFT_F24_FSM_STRUCT_HEAD, SIFT_ROCOMPAT_FSM_ROOT_V2,
    SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, ExtentRange, Host, MemHost, RelHandle, SiftPageValidator, XlogGuard};

use sift_f2_fsm::{
    BulkRunTracker, FsmChainPage, FsmHorizons, FsmListPage, FsmMetaBlock0, FsmRootPage,
    INVALID_FULL_XID, MergeSplitPlan, OrphanHints, QuarantinePeek, QueueForest, RelLocator,
    SIFT_FSM_CHAIN_HDR_SIZE, SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q,
    SIFT_FSM_EXTENT_SIZE, SIFT_FSM_META_GROW_RESERVE, SIFT_FSM_META_RESERVE, SIFT_FSM_META_SIZE,
    SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_HDR_SIZE, SIFT_FSM_QUEUE_CAP,
    SIFT_FSM_REHOME_SLACK, SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_ROOT_V2_SIZE,
    SIFT_FSM_SLAB_FIRST, SIFT_FSM_SLAB_SIZE, SIFT_FSM_STAMP_OFF, SIFT_FSM_STRUCT_FENCE_BYTES,
    SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SIFT_FSM_STRUCT_QUEUE_SIZE,
    SIFT_QUEUE_DIRECTORY_SIZE, SiftFsmChainHeader, SiftFsmExtent, SiftFsmMetaPageData,
    SiftFsmPageHeader, SiftFsmRootV2, SiftFsmSlab, SiftFsmStructFence, SiftFsmStructQueue,
    SiftQueueDirectory, SiftShrinkBlock, SlabDirectory, StructQueueDrainDecision,
    StructReuseRecord, SweepAbortReason, SweepPlan, check_orphans_safe, class_blocks, class_ceil,
    class_floor, coalesce_extents, compute_orphan_runs, evaluate_struct_head_drain,
    high_water_check, meta_below_grow_reserve, meta_below_reserve, meta_reserve, next_slab_blocks,
    reclaim_blocker, record_replay_fence, release_guard_check_batch, release_guard_check_unheld,
    slab_init, slab_mark_allocated, slab_mark_free, slab_rehome_start, slab_table_insert,
    standby_feedback_pinned, tail_shrink_horizons,
};

#[test]
fn c_abi_wire_sizes_and_offsets_match_headers() {
    assert_eq!(size_of::<SiftFsmMetaPageData>(), 136);
    assert_eq!(SIFT_FSM_META_SIZE, 136);
    assert_eq!(offset_of!(SiftFsmMetaPageData, magic), 0);
    assert_eq!(offset_of!(SiftFsmMetaPageData, version), 4);
    assert_eq!(offset_of!(SiftFsmMetaPageData, crc32c), 8);
    assert_eq!(offset_of!(SiftFsmMetaPageData, pool_lo), 12);
    assert_eq!(offset_of!(SiftFsmMetaPageData, class_head), 16);
    assert_eq!(offset_of!(SiftFsmMetaPageData, class_free_extents), 60);
    assert_eq!(offset_of!(SiftFsmMetaPageData, swept_start), 104);
    assert_eq!(offset_of!(SiftFsmMetaPageData, meta_free_count), 108);
    assert_eq!(offset_of!(SiftFsmMetaPageData, quarantine_head), 112);
    assert_eq!(offset_of!(SiftFsmMetaPageData, quarantine_tail), 116);
    assert_eq!(offset_of!(SiftFsmMetaPageData, quarantine_extents), 120);
    assert_eq!(offset_of!(SiftFsmMetaPageData, pool_mask), 124);
    assert_eq!(offset_of!(SiftFsmMetaPageData, quarantine_blocks), 128);

    assert_eq!(size_of::<SiftFsmSlab>(), 40);
    assert_eq!(SIFT_FSM_SLAB_SIZE, 40);
    assert_eq!(size_of::<SiftFsmRootV2>(), 24);
    assert_eq!(SIFT_FSM_ROOT_V2_SIZE, 24);
    assert_eq!(size_of::<SiftFsmStructQueue>(), 32);
    assert_eq!(SIFT_FSM_STRUCT_QUEUE_SIZE, 32);
    assert_eq!(size_of::<SiftFsmStructFence>(), 16);
    assert_eq!(SIFT_FSM_STRUCT_FENCE_BYTES, 16);
    assert_eq!(size_of::<SiftFsmExtent>(), 16);
    assert_eq!(SIFT_FSM_EXTENT_SIZE, 16);
    assert_eq!(size_of::<SiftFsmPageHeader>(), 24);
    assert_eq!(SIFT_FSM_PAGE_HDR_SIZE, 24);
    assert_eq!(size_of::<SiftFsmChainHeader>(), 16);
    assert_eq!(SIFT_FSM_CHAIN_HDR_SIZE, 16);
    assert_eq!(size_of::<SiftQueueDirectory>(), 40);
    assert_eq!(SIFT_QUEUE_DIRECTORY_SIZE, 40);

    assert_eq!(SIFT_FSM_STRUCT_FENCE_OFF, 8072);
    assert_eq!(SIFT_FSM_STRUCT_OFF, 8088);
    assert_eq!(SIFT_FSM_ROOT_V2_OFF, 8120);
    assert_eq!(SIFT_FSM_STAMP_OFF, 8144);
    assert_eq!(SIFT_FSM_ROOT_SLABS, 198);
    assert_eq!(SIFT_FSM_CHAIN_SLABS, 203);
    assert_eq!(SIFT_FSM_PAGE_CAP, 508);
    assert_eq!(SIFT_FSM_QUEUE_CAP, 505);
}

#[test]
fn fsm_root_trailer_crc_and_fence_roundtrip() {
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    root.root_v2.quarantine_min_safexid = 777;
    root.root_v2.quarantine_min_count = 3;
    root.struct_queue.struct_epoch = 42;
    root.chain_stamp = 0xDEAD_BEEF_CAFE_BABE;

    // Without replay fence: pd_upper == 24 + 8088.
    let mut page = [0u8; BLCKSZ];
    root.encode_into(&mut page, true).unwrap();
    let reader = PageReader::open(&page).unwrap();
    assert_eq!(
        usize::from(reader.header().pd_upper),
        SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF
    );
    let decoded = FsmRootPage::decode(&page).unwrap();
    assert!(!decoded.has_replay_fence);
    assert_eq!(decoded.root_v2.quarantine_min_safexid, 777);
    assert_eq!(decoded.root_v2.quarantine_min_count, 3);
    assert_eq!(decoded.struct_queue.struct_epoch, 42);
    assert_eq!(decoded.chain_stamp, 0xDEAD_BEEF_CAFE_BABE);

    // Corrupting a single byte in the trailer MUST fail CRC32C!
    let mut bad = page;
    bad[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_ROOT_V2_OFF] ^= 0x01;
    let err = FsmRootPage::decode(&bad).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);

    // With replay fence: pd_upper == 24 + 8072.
    root.has_replay_fence = true;
    root.fence = SiftFsmStructFence {
        epoch: 41,
        lsn: 0x1234_5678,
    };
    root.encode_into(&mut page, false).unwrap();
    let reader2 = PageReader::open(&page).unwrap();
    assert_eq!(
        usize::from(reader2.header().pd_upper),
        SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF
    );
    let decoded2 = FsmRootPage::decode(&page).unwrap();
    assert!(decoded2.has_replay_fence);
    assert_eq!(decoded2.fence, root.fence);

    // Corrupting fence trailer MUST fail CRC32C!
    let mut bad_fence = page;
    bad_fence[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF + 4] ^= 0x80;
    assert_eq!(
        FsmRootPage::decode(&bad_fence).unwrap_err().status(),
        SiftStatus::ErrCorruptIndex
    );
}

#[test]
fn chain_page_and_bit51_list_page_wire_validation() {
    // Valid FSLB chain page requires host block bit cleared in slab[0].
    let mut host_slab = slab_init(BlockNo::new(100), 16).unwrap();
    slab_mark_allocated(&mut host_slab, BlockNo::new(100)).unwrap();
    let cp = FsmChainPage {
        chain: 0,
        slabs: vec![host_slab],
    };
    let mut page = [0u8; BLCKSZ];
    cp.encode_into(&mut page, true).unwrap();
    let decoded = FsmChainPage::decode(BlockNo::new(100), &page).unwrap();
    assert_eq!(decoded, cp);

    // Host block marked free in slab[0] must be rejected as corrupt!
    let free_host = slab_init(BlockNo::new(100), 16).unwrap();
    let bad_cp = FsmChainPage {
        chain: 0,
        slabs: vec![free_host],
    };
    bad_cp.encode_into(&mut page, true).unwrap();
    assert_eq!(
        FsmChainPage::decode(BlockNo::new(100), &page)
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );

    // Bit-51 structural queue page with non-zero logical head offset (`pad`).
    let mut sq = FsmListPage::new(
        SIFT_FSM_CLASS_STRUCT_Q,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    sq.struct_head = 5;
    sq.entries.push(SiftFsmExtent::new(20, 1, 10));
    sq.entries.push(SiftFsmExtent::new(21, 1, 11));
    let mut spage = [0u8; BLCKSZ];
    sq.encode_into(&mut spage, true).unwrap();
    let dec_sq = FsmListPage::decode(&spage, SIFT_FSM_CLASS_STRUCT_Q).unwrap();
    assert_eq!(dec_sq.struct_head, 5);
    assert_eq!(dec_sq.entries.len(), 2);
    assert_eq!(dec_sq.entries[0].start, 20);
    assert_eq!(dec_sq.entries[1].fence, 11);

    // Block 0 metapage codec round-trip.
    let meta = FsmMetaBlock0::build_initial(
        SiftAmKind::Col,
        SIFT_F2_FMT_2_4,
        SIFT_COMPAT_FSM_STRUCT_Q,
        SIFT_ROCOMPAT_FSM_ROOT_V2,
        64,
        10,
    );
    let mut mpage = [0u8; BLCKSZ];
    meta.write_into(&mut mpage, true).unwrap();
    let dec_meta = FsmMetaBlock0::decode(&mpage).unwrap();
    assert_eq!(dec_meta.high_water, 64);
    assert_eq!(dec_meta.meta_slab_end, 10);
    assert_eq!(dec_meta.shrink_blocked, SiftShrinkBlock::Open as u16);
}

#[test]
fn slab_hysteresis_reserve_and_checked_bitmap_double_free() {
    assert_eq!(SIFT_FSM_META_RESERVE, 16);
    assert_eq!(SIFT_FSM_META_GROW_RESERVE, 8);
    assert_eq!(meta_reserve(1), 8);
    assert_eq!(meta_reserve(3), 8);
    assert_eq!(meta_reserve(4), 16);
    assert_eq!(meta_reserve(20), 16);

    // Hysteresis: a 5-slab root with 12 free blocks is ABOVE grow floor (8) when idle,
    // but BELOW reserve (16) when quarantine or structural queue is non-empty!
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    for i in 1..5 {
        slab_table_insert(
            &mut root.slabs,
            slab_init(BlockNo::new(100 + i * 32), 16).unwrap(),
        );
    }
    root.meta.meta_free_count = 12;
    assert!(!meta_below_grow_reserve(&root.meta));
    assert!(!meta_below_reserve(&root));
    root.meta.quarantine_extents = 1;
    assert!(meta_below_reserve(&root));
    root.meta.quarantine_extents = 0;
    root.struct_queue.blocks = 1;
    assert!(meta_below_reserve(&root));
    root.meta.meta_free_count = 7;
    assert!(meta_below_grow_reserve(&root.meta));

    // Next slab sizing doubles cleanly up to 256.
    let s0 = [slab_init(BlockNo::new(2), SIFT_FSM_SLAB_FIRST).unwrap()];
    assert_eq!(next_slab_blocks(&s0), 8);
    let s1 = [
        slab_init(BlockNo::new(2), 8).unwrap(),
        slab_init(BlockNo::new(10), 8).unwrap(),
    ];
    assert_eq!(next_slab_blocks(&s1), 16);

    // Checked bitmap transitions reject double-alloc and double-free cleanly!
    let mut slab = slab_init(BlockNo::new(50), 8).unwrap();
    assert_eq!(
        slab_mark_free(&mut slab, BlockNo::new(50))
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );
    slab_mark_allocated(&mut slab, BlockNo::new(50)).unwrap();
    assert_eq!(
        slab_mark_allocated(&mut slab, BlockNo::new(50))
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );
    slab_mark_free(&mut slab, BlockNo::new(50)).unwrap();
    assert_eq!(
        slab_mark_free(&mut slab, BlockNo::new(50))
            .unwrap_err()
            .status(),
        SiftStatus::ErrCorruptIndex
    );
}

#[test]
fn bit51_struct_queue_sets_cap_even_when_freshly_fenced() {
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    root.struct_queue.head = 3;
    root.struct_queue.tail = 3;
    root.struct_queue.struct_epoch = 10;
    root.struct_queue.extents = 3;
    root.struct_queue.blocks = 3;
    root.page_lsn = 50;

    let mut head_page = FsmListPage::new(
        SIFT_FSM_CLASS_STRUCT_Q,
        SIFT_FSM_PAGE_DEFERRED,
        BlockNo::INVALID.as_u32(),
    );
    head_page.page_lsn = 40;
    head_page.entries.push(SiftFsmExtent::new(4, 1, 5));
    head_page.entries.push(SiftFsmExtent::new(5, 1, 8));
    head_page.entries.push(SiftFsmExtent::new(6, 1, 10));

    // Case 1: reader blocks first entry (oldest_reader_epoch == 5 => through == 4 < 5).
    assert_eq!(
        evaluate_struct_head_drain(
            &root,
            &head_page,
            BlockNo::new(3),
            64,
            5,
            u64::MAX,
            50,
            false,
            true,
            5,
            SIFT_F2_FMT_2_4,
            SIFT_COMPAT_FSM_STRUCT_Q,
        ),
        StructQueueDrainDecision::BlockedByReader {
            first_epoch: 5,
            through: 4,
        }
    );

    // Case 2: lagging standby (replayed_lsn == 30 < page_lsn == 40) records replay fence and blocks.
    let d_lag = evaluate_struct_head_drain(
        &root,
        &head_page,
        BlockNo::new(3),
        64,
        10,
        30,
        50,
        false,
        true,
        5,
        SIFT_F2_FMT_2_4,
        SIFT_COMPAT_FSM_STRUCT_Q,
    );
    assert!(matches!(
        d_lag,
        StructQueueDrainDecision::BlockedByReplay {
            freshly_fenced: true,
            replayed_lsn: 30,
            ..
        }
    ));

    // Case 3 (exact 2f1565e992 fix!): freshly fenced with replayed_lsn == 45 >= page_lsn (40),
    // partial drain needed (oldest_reader_epoch == 9 => through == 8, entry[2].epoch == 10 > 8),
    // bit 51 NOT YET SET => MUST emit NeedHeadCapBit51 with freshly_fenced == true!
    let d_bit51 = evaluate_struct_head_drain(
        &root,
        &head_page,
        BlockNo::new(3),
        64,
        9,
        45,
        50,
        false,
        true,
        5,
        SIFT_F2_FMT_2_4,
        SIFT_COMPAT_FSM_STRUCT_Q,
    );
    assert_eq!(
        d_bit51,
        StructQueueDrainDecision::NeedHeadCapBit51 {
            through: 8,
            freshly_fenced: true,
        }
    );

    // Case 4: once bit 51 IS set in compat_flags, emits Drain with advance_head_pad = true!
    let d_drain = evaluate_struct_head_drain(
        &root,
        &head_page,
        BlockNo::new(3),
        64,
        9,
        45,
        50,
        false,
        true,
        5,
        SIFT_F2_FMT_2_4,
        SIFT_COMPAT_FSM_STRUCT_Q | SIFT_F24_FSM_STRUCT_HEAD,
    );
    assert!(matches!(
        d_drain,
        StructQueueDrainDecision::Drain {
            through: 8,
            reclaimable: 2,
            unlink_head: false,
            advance_head_pad: true,
            freshly_fenced: true,
            ..
        }
    ));

    // Verify record_replay_fence directly sets has_replay_fence and exact fence fields.
    assert!(record_replay_fence(&mut root, &head_page, 50, 40, 45));
    assert!(root.has_replay_fence);
    assert_eq!(root.fence.epoch, 10);
    assert_eq!(root.fence.lsn, 40);

    // StructReuseRecord wire round-trip & malformed rejection.
    let rec = StructReuseRecord {
        spc_oid: 1663,
        db_oid: 16384,
        rel_number: 42000,
        blocks: vec![BlockNo::new(7), BlockNo::new(8)],
    };
    let bytes = rec.encode().unwrap();
    assert_eq!(StructReuseRecord::decode(&bytes).unwrap(), rec);
    assert!(StructReuseRecord::decode(&bytes[..10]).is_err());
    assert!(StructReuseRecord::decode(&bytes[..15]).is_err());
}

#[test]
fn rc18_standby_feedback_relocated_bypass_and_rehome_slack() {
    // 1. standby_feedback_pinned
    let mut horizons = FsmHorizons {
        standby_streams: true,
        standby_conflicts: true,
        feedback_xid: 500,
        horizon_xid: 500,
        ..FsmHorizons::default()
    };
    let peek_pinned = QuarantinePeek {
        blocks: 16,
        min_safexid: 500,
        horizon: 500,
        feedback_horizon: 500,
        ..QuarantinePeek::default()
    };
    assert!(standby_feedback_pinned(&horizons, &peek_pinned));
    assert_eq!(reclaim_blocker(1000, &peek_pinned), "feedback_xmin");

    let peek_matured = QuarantinePeek {
        min_safexid: 499,
        ..peek_pinned
    };
    assert!(!standby_feedback_pinned(&horizons, &peek_matured));

    horizons.standby_conflicts = false;
    assert!(!standby_feedback_pinned(&horizons, &peek_pinned));

    // 2. relocated exclusive bypass (`tail_shrink_horizons`)
    let (cut_reloc, lock_reloc) = tail_shrink_horizons(true, false, 90, 100);
    assert_eq!(cut_reloc, INVALID_FULL_XID);
    assert_eq!(lock_reloc, INVALID_FULL_XID);

    let (cut_norm, lock_norm) = tail_shrink_horizons(false, false, 90, 100);
    assert_eq!(cut_norm, 90);
    assert_eq!(lock_norm, 90);

    // 3. SIFT_FSM_REHOME_SLACK in `slab_rehome_start`
    assert_eq!(SIFT_FSM_REHOME_SLACK, 4);
    let mut root = FsmRootPage::build_initial(BlockNo::new(2));
    // Slab 0: [2..10), 7 free blocks.
    // Slab 1: [10..18), 8 blocks, 2 used => [10..18)
    // Slab 2: [18..26), 8 blocks, 2 used => ends at 26.
    let mut s1 = slab_init(BlockNo::new(10), 8).unwrap();
    slab_mark_allocated(&mut s1, BlockNo::new(10)).unwrap();
    slab_mark_allocated(&mut s1, BlockNo::new(11)).unwrap();
    let mut s2 = slab_init(BlockNo::new(18), 8).unwrap();
    slab_mark_allocated(&mut s2, BlockNo::new(18)).unwrap();
    slab_mark_allocated(&mut s2, BlockNo::new(19)).unwrap();
    slab_table_insert(&mut root.slabs, s1);
    slab_table_insert(&mut root.slabs, s2);
    root.meta.meta_free_count = 7 + 6 + 6;

    let host = MemHost::new();
    let dir = SlabDirectory::load(&host, RelHandle::null(), &root, 64).unwrap();
    // Below slab 1 is only slab 0 (7 free). Grouping slab 1 + slab 2 needs 2 + 2 + max(4, 8) = 12 > 7,
    // so slab_rehome_start MUST stop at slab 2 (block 18) instead of pulling slab 1!
    assert_eq!(
        slab_rehome_start(&dir, &root, BlockNo::new(26)),
        Some(BlockNo::new(18))
    );
}

#[test]
fn skew_binary_queue_forest_select_and_repair() {
    let host = MemHost::new();
    let rel = RelHandle::null();

    // Build a 3-page skew-binary quarantine forest (rank 1 root with left + right leaves),
    // placing the minimum safexid (50) in the right child so select_minimum must descend & swap!
    let mut forest = QueueForest::default();
    let pages_spec = [
        (BlockNo::new(10), 50u64), // pushed first -> becomes right child of rank-1 root
        (BlockNo::new(11), 200u64), // pushed second -> becomes left child of rank-1 root
        (BlockNo::new(12), 300u64), // pushed third -> merges both into rank-1 root!
    ];
    let mut prev_blk = BlockNo::INVALID.as_u32();
    for (blk, xid) in pages_spec {
        let mut p = FsmListPage::new(SIFT_FSM_CLASS_QUEUE, SIFT_FSM_PAGE_DEFERRED, prev_blk);
        p.entries
            .push(SiftFsmExtent::new(100 + blk.as_u32(), 4, xid));
        forest.push(blk, &mut p).unwrap();
        let mut tx = XlogGuard::start(&host, rel).unwrap();
        let slot = tx.register_full(blk).unwrap();
        p.encode_into(tx.page_mut(slot), true).unwrap();
        let _ = tx.commit(&SiftPageValidator).unwrap();
        prev_blk = blk.as_u32();
    }

    assert_eq!(forest.trees.len(), 1);
    assert_eq!(forest.trees[0].dir.rank, 1);
    assert_eq!(forest.trees[0].summary.quarantine_min_safexid, 50);

    // Select minimum (50) into head (block 12).
    assert!(QueueForest::select_minimum(&host, rel, BlockNo::new(12), 50).unwrap());

    let mut head_buf = [0u8; BLCKSZ];
    host.read_page(rel, 12, &mut head_buf).unwrap();
    let head = FsmListPage::decode(&head_buf, SIFT_FSM_CLASS_QUEUE).unwrap();
    assert_eq!(head.entries[0].fence, 50);
    assert_eq!(head.directory.unwrap().repair_path, 0);
}

#[test]
fn coalesce_overlap_guard_bulk_and_orphan_sweep_safety() {
    // Coalesce contiguous runs and split into power-of-two classes.
    let merged = coalesce_extents(vec![
        ExtentRange::new(BlockNo::new(20), 4).unwrap(),
        ExtentRange::new(BlockNo::new(10), 6).unwrap(),
        ExtentRange::new(BlockNo::new(16), 4).unwrap(),
    ])
    .unwrap();
    assert_eq!(
        merged,
        vec![ExtentRange::new(BlockNo::new(10), 14).unwrap()]
    );

    // Overlap MUST return CorruptIndex.
    assert_eq!(
        coalesce_extents(vec![
            ExtentRange::new(BlockNo::new(10), 4).unwrap(),
            ExtentRange::new(BlockNo::new(13), 2).unwrap(),
        ])
        .unwrap_err()
        .status(),
        SiftStatus::ErrCorruptIndex
    );

    // MergeSplitPlan tail start + class split.
    let mut plan = MergeSplitPlan::merge(
        &[ExtentRange::new(BlockNo::new(10), 4).unwrap()],
        &[ExtentRange::new(BlockNo::new(14), 6).unwrap()],
    )
    .unwrap();
    assert_eq!(plan.tail_start(BlockNo::new(20), None), BlockNo::new(10));
    plan.split_into_classes(
        &[ExtentRange::new(BlockNo::new(10), 4).unwrap()],
        None,
        None,
    );
    // 10 blocks = 8 (class 3) + 2 (class 1).
    assert_eq!(plan.by_class[3], vec![BlockNo::new(10)]);
    assert_eq!(plan.by_class[1], vec![BlockNo::new(18)]);

    // Release guard rejects block 0/1, duplicates, and already-held double-frees.
    assert!(release_guard_check_batch(&[ExtentRange::single(BlockNo::new(1)).unwrap()]).is_err());
    assert!(
        release_guard_check_batch(&[
            ExtentRange::new(BlockNo::new(20), 4).unwrap(),
            ExtentRange::new(BlockNo::new(22), 2).unwrap(),
        ])
        .is_err()
    );
    assert!(
        release_guard_check_unheld(
            &[ExtentRange::new(BlockNo::new(30), 2).unwrap()],
            &[ExtentRange::new(BlockNo::new(28), 4).unwrap()],
        )
        .is_err()
    );

    // Class helpers + high-water limit.
    assert_eq!(class_blocks(0), 1);
    assert_eq!(class_blocks(10), 1024);
    assert_eq!(class_floor(15), 3);
    assert_eq!(class_ceil(15).unwrap(), 4);
    assert!(class_ceil(2048).is_err());
    assert!(high_water_check(BlockNo::new(0xFFFF_5FFF), 1).is_err());

    // BulkRunTracker marks extended extents fresh and excludes zero-extended gaps.
    let (mut tracker, eof) =
        BulkRunTracker::plan_fresh(&[ExtentRange::new(BlockNo::new(20), 8).unwrap()], 10).unwrap();
    assert_eq!(eof, 28);
    assert!(!tracker.is_fresh(BlockNo::new(15)));
    assert!(tracker.is_fresh(BlockNo::new(20)));
    tracker.note_written(8);
    assert_eq!(tracker.written_pages(), 8);

    // OrphanHints & slab-edge gap splitting + 50% safety gate.
    let hints = OrphanHints::new(100);
    let loc = RelLocator::new(1663, 16384, 99);
    assert!(!hints.pending(loc));
    hints.note_orphans(loc);
    let snap = hints.read(loc);
    assert!(snap.is_pending());
    hints.clear(loc, snap);
    assert!(!hints.pending(loc));

    let slabs = vec![slab_init(BlockNo::new(2), 8).unwrap()];
    let named = vec![
        ExtentRange::new(BlockNo::new(0), 3).unwrap(),
        ExtentRange::new(BlockNo::new(14), 6).unwrap(),
    ];
    let plan = compute_orphan_runs(20, &named, &slabs).unwrap();
    // Gap [3..14) MUST be split at slab edge 10 into [3..10) (meta) + [10..14) (data)!
    assert_eq!(
        plan,
        SweepPlan::Complete {
            orphans: vec![
                ExtentRange::new(BlockNo::new(3), 7).unwrap(),
                ExtentRange::new(BlockNo::new(10), 4).unwrap(),
            ],
            total_blocks: 11,
        }
    );

    // Over 50% (11/20 = 55%) unexplained -> aborted!
    assert_eq!(
        check_orphans_safe(20, 11, hints.shm_life(), hints.shm_life(), false, || true),
        Err(SweepAbortReason::UnexplainedMajorityOrphans)
    );
    // Explained by hint, second walk disagrees -> aborted!
    assert_eq!(
        check_orphans_safe(20, 11, hints.shm_life(), hints.shm_life(), true, || false),
        Err(SweepAbortReason::SecondWalkDisagreed)
    );
    // Explained by restart + second walk agrees -> ok!
    assert!(check_orphans_safe(20, 11, 1, hints.shm_life(), false, || true).is_ok());
}
