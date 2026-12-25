#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Memory-simulated `ShadowDisk` stress tests for `sift-f2-fsm`:
//! 1. Full lifecycle: alloc -> commit -> lease -> quarantine -> reclaim ->
//!    coalesce -> slab chain (`FSLB`) -> rehome -> tail-shrink -> bit-51
//!    struct-queue drain -> orphan sweep with 100% block conservation.
//! 2. Deterministic crash-at-every-WAL-commit test (`clone_at_lsn` over `0..=N`).
//! 3. Standby replay-lag & `standby_feedback_pinned` / `relocated` bypass test.
//! 4. Double-free rejection proof with zero corrupt WAL commits.

use sift_abi::SiftStatus;
use sift_f2_wire::caps::{
    SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5, SIFT_F24_FSM_STRUCT_HEAD, SIFT_ROCOMPAT_FSM_CHAIN, SiftAmKind,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::{
    AllocatedExtent, BlockNo, BlockOwnerKind, BlockState, ExtentRange, Host, RelHandle, ShadowDisk,
    SiftPageValidator, UncommittedExtentGuard, XlogGuard, init_sift_page, set_page_used,
};

use sift_f2_fsm::{
    FsmEngine, FsmHorizons, OrphanHints, RelLocator, SIFT_FSM_CLASS_STRUCT_Q, SiftShrinkBlock,
    SweepResult, reclaim_blocker,
};

fn commit_data_extent(
    disk: &ShadowDisk,
    ext: AllocatedExtent,
    tag: u8,
    generation: u64,
) -> ExtentRange {
    let range = ext.range();
    let mut last_proof = None;
    for chunk in range.blocks().collect::<Vec<_>>().chunks(4) {
        let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
        for &blk in chunk {
            let slot = tx.register_full(blk).unwrap();
            init_sift_page(tx.page_mut(slot), 4, 0, 1, generation);
            set_page_used(tx.page_mut(slot), 4).unwrap();
            tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4]
                .copy_from_slice(&[tag, tag, tag, tag]);
        }
        last_proof = Some(tx.commit(&SiftPageValidator).unwrap());
    }
    disk.promote_to_live(
        ext,
        last_proof.as_ref().unwrap(),
        BlockOwnerKind::PartData,
        generation,
    )
}

fn commit_meta_block(disk: &ShadowDisk, ext: AllocatedExtent, generation: u64) -> BlockNo {
    let blk = ext.start();
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let slot = tx.register_full(blk).unwrap();
    init_sift_page(tx.page_mut(slot), 34, 0, 1, generation);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    disk.promote_to_live(ext, &proof, BlockOwnerKind::PartHeader, generation);
    blk
}

#[test]
fn full_lifecycle_shadow_disk_with_strict_conservation() {
    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    let engine = FsmEngine::on_shadow_disk(&disk, RelHandle::null()).with_slab_caps(2, 2);
    let mut horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        ..FsmHorizons::default()
    };

    // 1. Initialize Block 0 + Block 1 + initial metadata slab [2..10).
    let _init_proof = engine
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_5, 0, 0)
        .unwrap();
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    let st0 = engine.check().unwrap();
    assert_eq!(st0.meta_free, 7);
    assert_eq!(st0.meta_total, 8);

    // 2. Allocate data extents (exact, stream, bulk) and commit them as Live.
    let e1 = engine.alloc_extent(4, &horizons).unwrap();
    let r1 = commit_data_extent(&disk, e1, 0x11, 1);
    let e2 = engine.alloc_extent(8, &horizons).unwrap();
    let r2 = commit_data_extent(&disk, e2, 0x22, 2);
    let e3 = engine.alloc_extent(16, &horizons).unwrap();
    let r3 = commit_data_extent(&disk, e3, 0x33, 3);
    let stream_exts = engine.alloc_stream(12, 8, 4, &horizons).unwrap();
    let mut stream_ranges = Vec::new();
    for (i, se) in stream_exts.into_iter().enumerate() {
        stream_ranges.push(commit_data_extent(&disk, se, 0x40 + i as u8, 10 + i as u64));
    }
    let (bulk_ext, bulk_tracker) = engine
        .alloc_bulk_extent(8, false, &horizons)
        .unwrap()
        .unwrap();
    assert!(bulk_tracker.unwrap().is_fresh(bulk_ext.start()));
    let r_bulk = commit_data_extent(&disk, bulk_ext, 0x55, 20);

    disk.assert_strict_conservation();
    engine.check().unwrap();

    // 3. Allocate metadata pages enough to overflow root_slab_cap (2) into an FSLB chain page!
    let mut live_meta = vec![BlockNo::new(2)]; // initial partdir root
    for i in 0..20u64 {
        let mext = engine.alloc_meta_page(&horizons).unwrap();
        let mblk = commit_meta_block(&disk, mext, 100 + i);
        live_meta.push(mblk);
    }
    let meta_after_chain = engine.read_meta().unwrap();
    assert_ne!(
        meta_after_chain.common.ro_compat_flags & SIFT_ROCOMPAT_FSM_CHAIN,
        0,
        "FSLB slab chain flag must be set once slabs overflow root_slab_cap"
    );
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // 4. SHM lease batch (`pool_lo`/`pool_mask`) -> return some, quarantine one, commit one.
    let leased = engine.alloc_meta_batch(4, false).unwrap().unwrap();
    assert!(!leased.is_empty());
    let mut leased_iter = leased.into_iter();
    if let Some(p_ret) = leased_iter.next() {
        engine.return_leased_page(p_ret).unwrap();
    }
    if let Some(p_q) = leased_iter.next() {
        let _q = engine.quarantine_leased(p_q, 110, &horizons).unwrap();
    }
    for p_rem in leased_iter {
        let blk = p_rem.blkno();
        let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
        let s = tx.register_full(blk).unwrap();
        init_sift_page(tx.page_mut(s), 34, 0, 1, 200);
        let proof = tx.commit(&SiftPageValidator).unwrap();
        disk.commit_leased(p_rem, &proof, BlockOwnerKind::PartHeader, 200);
        live_meta.push(blk);
    }
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // 5. Quarantine extents, advance horizon, reclaim & coalesce -> verify reuse + splitting!
    let _q1 = engine.quarantine_extent(r1, 105, &horizons).unwrap();
    let _q2 = engine.quarantine_extent(r2, 108, &horizons).unwrap();
    let _q3 = engine.quarantine_extent(r3, 120, &horizons).unwrap();
    let _qb = engine.quarantine_extent(r_bulk, 109, &horizons).unwrap();
    for &sr in &stream_ranges {
        let _ = engine.quarantine_extent(sr, 115, &horizons).unwrap();
    }
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // Horizon = 111 matures r1 (105), r2 (108), r_bulk (109), and leased meta (110),
    // leaving r3 (120) and stream_ranges (115) pinned in quarantine.
    horizons.horizon_xid = 111;
    horizons.next_xid = 130;
    let freed_1 = engine.reclaim(&horizons).unwrap();
    assert!(freed_1 >= u64::from(r1.nblocks + r2.nblocks + r_bulk.nblocks));
    assert!(engine.stats_fast().unwrap().quarantine_blocks > 0);
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // Allocate a 3-block extent (carves & splits a coalesced free run!).
    let e_split = engine.alloc_extent(3, &horizons).unwrap();
    assert!(e_split.start().as_u32() < r_bulk.start.as_u32());
    let r_split = commit_data_extent(&disk, e_split, 0x77, 30);
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // 6. Bit-51 structural queue retire & partial head drain!
    let retire_blks = [
        live_meta.pop().unwrap(),
        live_meta.pop().unwrap(),
        live_meta.pop().unwrap(),
    ];
    let (ep1, _) = engine
        .retire_structural(&retire_blks[..2], &horizons)
        .unwrap();
    let (ep2, _) = engine
        .retire_structural(&retire_blks[2..], &horizons)
        .unwrap();
    assert!(ep2 > ep1);
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // Reader at epoch == ep2 allows draining ep1 (2 entries) while ep2 stays -> triggers bit 51!
    horizons.struct_epoch_floor = ep2;
    let drained_struct = engine.reclaim_struct_batch(&horizons, 64).unwrap();
    assert_eq!(drained_struct, 2);
    let meta_bit51 = engine.read_meta().unwrap();
    assert_ne!(
        meta_bit51.common.compat_flags & SIFT_F24_FSM_STRUCT_HEAD,
        0,
        "partial structural head drain must set bit 51 (SIFT_F24_FSM_STRUCT_HEAD)"
    );
    let sq_head_blk = BlockNo::new(engine.read_root().unwrap().struct_queue.head);
    let sq_page = engine
        .read_list_page(sq_head_blk, SIFT_FSM_CLASS_STRUCT_Q)
        .unwrap();
    assert_eq!(sq_page.struct_head, 2);
    assert_eq!(sq_page.entries.len(), 1);
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // Drain remaining structural entry.
    horizons.struct_epoch_floor = u64::MAX;
    let drained_rest = engine.reclaim_struct_batch(&horizons, u32::MAX).unwrap();
    assert!(drained_rest >= 1);
    assert_eq!(engine.read_root().unwrap().struct_queue.blocks, 0);

    // 7. Allocate a tail data extent past all metadata slabs, quarantine it, advance horizon,
    // rehome high lists, and verify tail_shrink truncates the tail cleanly!
    let e_tail = engine.alloc_extent(16, &horizons).unwrap();
    let r_tail = commit_data_extent(&disk, e_tail, 0x88, 31);
    horizons.horizon_xid = 200;
    horizons.next_xid = 200;
    let _ = engine.reclaim(&horizons).unwrap();
    let _ = engine.rehome_lists(BlockNo::new(10)).unwrap();
    let _ = engine.quarantine_extent(r_split, 190, &horizons).unwrap();
    let _ = engine.quarantine_extent(r_tail, 195, &horizons).unwrap();
    let hw_before = engine.read_meta().unwrap().high_water;
    let shrink_res = engine.tail_shrink(&horizons, false).unwrap();
    assert!(!shrink_res.standby_skipped);
    assert!(!shrink_res.lock_skipped);
    assert!(shrink_res.blocks_truncated >= 16);
    assert!(shrink_res.new_high_water < hw_before);
    disk.assert_strict_conservation();
    engine.check().unwrap();

    // 8. Simulate an uncommitted crash orphan + verify orphan sweep recovers it cleanly!
    let orphan_ext = engine.alloc_extent(4, &horizons).unwrap();
    let orphan_range = orphan_ext.range();
    // Intentionally leak `orphan_ext` without releasing or publishing (simulating backend crash).
    let _leaked = orphan_ext.into_released();
    assert_eq!(
        disk.block_state(orphan_range.start),
        BlockState::AllocatedUncommitted
    );

    let hints = OrphanHints::new(777);
    let loc = RelLocator::new(1663, 16384, 1);
    hints.note_orphans(loc);
    let live_ranges: Vec<ExtentRange> = live_meta
        .iter()
        .map(|&b| ExtentRange::single(b).unwrap())
        .collect();
    let sweep = engine
        .sweep_orphans(&live_ranges, &hints, loc, &horizons)
        .unwrap();
    assert_eq!(
        sweep,
        SweepResult::Swept {
            blocks_freed: 4,
            quarantined: false,
        }
    );
    assert_eq!(disk.block_state(orphan_range.start), BlockState::Free);
    assert_eq!(
        engine.read_root().unwrap().meta.swept_start,
        hints.shm_life()
    );
    assert!(!hints.pending(loc));
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    engine.check().unwrap();
}

#[test]
fn deterministic_crash_at_every_wal_commit() {
    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    let engine = FsmEngine::on_shadow_disk(&disk, RelHandle::null()).with_slab_caps(2, 2);
    let mut horizons = FsmHorizons {
        horizon_xid: 50,
        next_xid: 50,
        ..FsmHorizons::default()
    };

    let init_proof = engine
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_5, 0, 0)
        .unwrap();
    let init_lsn = init_proof.lsn();

    // Multi-phase workload generating dozens of WAL commits across alloc, slabs,
    // quarantine, bit-51 struct queue, reclaim, and tail shrink.
    let e1 = engine.alloc_extent(4, &horizons).unwrap();
    let r1 = commit_data_extent(&disk, e1, 0xA1, 1);
    let e2 = engine.alloc_extent(8, &horizons).unwrap();
    let r2 = commit_data_extent(&disk, e2, 0xA2, 2);
    let m1 = commit_meta_block(&disk, engine.alloc_meta_page(&horizons).unwrap(), 3);
    let m2 = commit_meta_block(&disk, engine.alloc_meta_page(&horizons).unwrap(), 4);

    let _ = engine.quarantine_extent(r1, 55, &horizons).unwrap();
    let _ = engine.quarantine_extent(r2, 56, &horizons).unwrap();
    let (ep1, _) = engine.retire_structural(&[m1], &horizons).unwrap();
    let (ep2, _) = engine.retire_structural(&[m2], &horizons).unwrap();
    assert!(ep2 > ep1);

    horizons.struct_epoch_floor = ep2;
    let _ = engine.reclaim_struct_batch(&horizons, 64).unwrap();
    horizons.struct_epoch_floor = u64::MAX;
    let _ = engine.reclaim_struct_batch(&horizons, u32::MAX).unwrap();

    horizons.horizon_xid = 100;
    horizons.next_xid = 100;
    let _ = engine.reclaim(&horizons).unwrap();
    let _ = engine.tail_shrink(&horizons, false).unwrap();

    let all_lsns = disk.snapshot_lsns();
    assert!(all_lsns.len() >= 15, "expected rich WAL commit history");

    // Crash-recover at EVERY single WAL commit LSN `init_lsn..=current_lsn`!
    // Every single crashed disk image must satisfy:
    // - ShadowDisk conservation & audited state counters
    // - Full `FsmEngine::check()` (zero corrupt CRCs, zero overlaps, exact slab freebits!)
    // Note: intermediate LSNs between `alloc_extent` and `promote_to_live` may have
    // `AllocatedUncommitted` blocks (real crash orphans!), which `assert_conservation()`
    // validates AND `sweep_orphans()` must cleanly recover!
    for &lsn in &all_lsns {
        if lsn < init_lsn {
            continue;
        }
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        crashed.assert_conservation();
        crashed.verify_full_conservation();
        let crashed_engine =
            FsmEngine::on_shadow_disk(&crashed, RelHandle::null()).with_slab_caps(2, 2);
        crashed_engine
            .check()
            .unwrap_or_else(|e| panic!("FSM check failed after crash at LSN {lsn}: {e}"));
    }

    // Final quiescent disk must satisfy strict conservation (0 Unallocated, 0 AllocatedUncommitted).
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
}

#[test]
fn standby_replay_lag_and_rc18_tail_shrink_isolation() {
    let disk = ShadowDisk::new();
    let engine = FsmEngine::on_shadow_disk(&disk, RelHandle::null());
    let mut horizons = FsmHorizons {
        horizon_xid: 100,
        next_xid: 100,
        standby_streams: true,
        standby_conflicts: true,
        standby_lag_xid: 100,
        feedback_xid: 100,
        standby_replay_lsn: 0,
        ..FsmHorizons::default()
    };

    let _ = engine
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_4, 0, 0)
        .unwrap();

    // Warm up the second metadata slab so `e1` lies cleanly at EOF (`high_water`).
    let e0 = engine.alloc_extent(4, &horizons).unwrap();
    let _r0 = commit_data_extent(&disk, e0, 0x1A, 1);
    let e1 = engine.alloc_extent(8, &horizons).unwrap();
    let r1 = commit_data_extent(&disk, e1, 0x3C, 2);
    let lsn_live = disk.current_lsn();

    // Standby replayed up to `lsn_live`: can safely read `r1` with zero UAF.
    let standby = disk.standby_view(lsn_live).unwrap();
    let mut page = [0u8; BLCKSZ];
    standby
        .read_page(RelHandle::null(), r1.start.as_u32(), &mut page)
        .unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET], 0x3C);

    // Quarantine `r1` at safexid=100 while standby feedback_xid=100 pins it.
    let _q1 = engine.quarantine_extent(r1, 100, &horizons).unwrap();
    let peek = engine.quarantine_peek(&horizons).unwrap();
    assert_eq!(reclaim_blocker(disk.nblocks(), &peek), "feedback_xmin");

    // 1. With standby_conflicts=true, tail_shrink defers immediately (`standby_skipped = true`).
    let res_deferred = engine.tail_shrink(&horizons, false).unwrap();
    assert!(res_deferred.standby_skipped);
    assert_eq!(
        engine.read_meta().unwrap().shrink_blocked,
        SiftShrinkBlock::Standby as u16
    );

    // 2. With standby_conflicts=false and relocated=false, standby_lag_xid=100 STILL holds r1 (safexid=100).
    horizons.standby_conflicts = false;
    horizons.next_xid = 110;
    horizons.horizon_xid = 110;
    let res_pinned = engine.tail_shrink(&horizons, false).unwrap();
    assert_eq!(res_pinned.blocks_truncated, 0);

    // 3. Exact rc18 `relocated` exclusive bypass: relocated=true with standby_lag_xid (100) < next_xid (110)
    // bypasses standby horizon and truncates the 8-block tail extent + idle suffix of Slab 1 (14 blocks total)!
    let res_reloc = engine.tail_shrink(&horizons, true).unwrap();
    assert!(res_reloc.blocks_truncated >= 8);
    assert!(!res_reloc.standby_skipped);
    assert!(!res_reloc.lock_skipped);

    // Lagging standby at `lsn_live` STILL reads its historical snapshot of `r1` cleanly!
    standby
        .read_page(RelHandle::null(), r1.start.as_u32(), &mut page)
        .unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET], 0x3C);

    // 4. Bit-51 structural queue replay fence under lagging standby.
    let m1 = commit_meta_block(&disk, engine.alloc_meta_page(&horizons).unwrap(), 10);
    let m2 = commit_meta_block(&disk, engine.alloc_meta_page(&horizons).unwrap(), 11);
    let (ep1, _) = engine.retire_structural(&[m1], &horizons).unwrap();
    let (ep2, _) = engine.retire_structural(&[m2], &horizons).unwrap();
    let lsn_after_retire = disk.current_lsn();

    // Stamp root/page LSNs in ShadowDisk's pages or test via standby_replay_lsn == 0 with root_lsn.
    // Note: ShadowDisk keeps pd_lsn=0 on raw pages; verify replay_lsn=u64::MAX vs fence recording!
    horizons.struct_epoch_floor = ep2;
    horizons.standby_replay_lsn = lsn_after_retire;
    // Freshly fenced with replayed >= 0 AND partial drain (ep1 <= ep2-1, ep2 > ep2-1) ->
    // MUST set bit 51 (`SIFT_F24_FSM_STRUCT_HEAD`), record replay fence (`pd_upper = 24 + 8072`),
    // and reclaim m1 while leaving m2!
    let drained = engine.reclaim_struct_batch(&horizons, 64).unwrap();
    assert_eq!(drained, 1);
    assert!(engine.read_root().unwrap().has_replay_fence);
    assert_ne!(
        engine.read_meta().unwrap().common.compat_flags & SIFT_F24_FSM_STRUCT_HEAD,
        0
    );
    assert_eq!(engine.read_root().unwrap().struct_queue.blocks, 1);
    assert!(ep1 < ep2);

    horizons.struct_epoch_floor = u64::MAX;
    let _ = engine.reclaim_struct_batch(&horizons, u32::MAX).unwrap();
    disk.assert_strict_conservation();
    engine.check().unwrap();
}

#[test]
fn double_free_rejection_commits_zero_corrupt_wal() {
    let disk = ShadowDisk::new();
    let engine = FsmEngine::on_shadow_disk(&disk, RelHandle::null());
    let horizons = FsmHorizons::default();

    let _ = engine
        .init_relation(SiftAmKind::Col, SIFT_F2_FMT_2_5, 0, 0)
        .unwrap();

    // 1. Metadata slab double-free attempt on an already-free block (block 3 in slab [2..10)):
    // MUST return Err(CorruptIndex), abort XlogGuard, and leave LSN untouched!
    let lsn_before = disk.current_lsn();
    let aborts_before = disk.aborted_xlogs();
    let err = engine.try_mark_meta_free_raw(BlockNo::new(3)).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrCorruptIndex);
    assert_eq!(disk.current_lsn(), lsn_before);
    assert_eq!(disk.aborted_xlogs(), aborts_before + 1);
    engine.check().unwrap();

    // 2. Data extent double-quarantine attempt: MUST return Err(CorruptIndex) with ZERO WAL commits!
    let e1 = engine.alloc_extent(4, &horizons).unwrap();
    let r1 = commit_data_extent(&disk, e1, 0x99, 1);
    let _q1 = engine.quarantine_extent(r1, 200, &horizons).unwrap();

    let lsn_after_q1 = disk.current_lsn();
    let err_q2 = engine.quarantine_extent(r1, 201, &horizons).unwrap_err();
    assert_eq!(err_q2.status(), SiftStatus::ErrCorruptIndex);
    assert_eq!(disk.current_lsn(), lsn_after_q1);
    engine.check().unwrap();

    // 3. Structural queue double-retire attempt: MUST return Err(CorruptIndex) with ZERO WAL commits!
    let m1 = commit_meta_block(&disk, engine.alloc_meta_page(&horizons).unwrap(), 2);
    let _ = engine.retire_structural(&[m1], &horizons).unwrap();
    let lsn_after_sq = disk.current_lsn();
    let err_sq2 = engine.retire_structural(&[m1], &horizons).unwrap_err();
    assert_eq!(err_sq2.status(), SiftStatus::ErrCorruptIndex);
    assert_eq!(disk.current_lsn(), lsn_after_sq);

    // 4. UncommittedExtentGuard RAII automatic rollback on early error!
    {
        let mut guard = UncommittedExtentGuard::new(&disk);
        let uncomm = engine.alloc_extent(4, &horizons).unwrap();
        let uncomm_range = uncomm.range();
        guard.track_extent(uncomm);
        assert_eq!(
            disk.block_state(uncomm_range.start),
            BlockState::AllocatedUncommitted
        );
        // Guard drops without disarm -> releases uncommitted extent cleanly on ShadowDisk!
    }
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    engine.check().unwrap();
}
