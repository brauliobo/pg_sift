#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, BlockOwnerKind, BlockState, CommitProof, ExtentRange, Host, NoopPageValidator,
    RelHandle, SIFT_PAGE_DATA_OFFSET, ShadowDisk, SiftPageValidator, UncommittedExtentGuard,
    XlogGuard, XlogHandle, XlogImageMode, init_sift_page, set_page_used,
};

fn commit_page(disk: &ShadowDisk, blkno: BlockNo, tag: u8) -> CommitProof {
    let mut tx = XlogGuard::start(disk, RelHandle::null()).unwrap();
    let slot = tx.register_full(blkno).unwrap();
    init_sift_page(tx.page_mut(slot), 34, 0, 1, u64::from(tag));
    set_page_used(tx.page_mut(slot), 4).unwrap();
    let off = SIFT_PAGE_DATA_OFFSET as usize;
    tx.page_mut(slot)[off..off + 4].copy_from_slice(&[tag, tag, tag, tag]);
    tx.commit(&SiftPageValidator).unwrap()
}

#[test]
fn full_lifecycle_and_block_conservation() {
    let disk = ShadowDisk::with_free_blocks(4);
    disk.assert_strict_conservation();
    assert_eq!(disk.block_counts().free, 4);

    // Allocate 2 blocks -> AllocatedUncommitted.
    let ext = disk.alloc_extent(2).unwrap();
    assert_eq!(ext.start(), BlockNo::new(0));
    assert_eq!(
        disk.block_state(BlockNo::new(0)),
        BlockState::AllocatedUncommitted
    );
    assert_eq!(disk.block_counts().allocated_uncommitted, 2);
    assert_eq!(disk.block_counts().free, 2);

    // Write both blocks inside XlogGuard and promote to Live.
    let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let s0 = tx.register_full(BlockNo::new(0)).unwrap();
    let s1 = tx.register_full(BlockNo::new(1)).unwrap();
    init_sift_page(tx.page_mut(s0), 34, 0, 0, 1);
    init_sift_page(tx.page_mut(s1), 34, 0, 0, 1);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    let range = disk.promote_to_live(ext, &proof, BlockOwnerKind::PartData, 1);
    disk.assert_strict_conservation();
    assert_eq!(disk.block_counts().live, 2);
    assert_eq!(disk.block_counts().free, 2);

    // Lease block 0 -> Leased { slot: 7 } -> Quarantine -> Reclaim -> Free.
    let leased = disk.lease_block(BlockNo::new(0), 7).unwrap();
    assert_eq!(
        disk.block_state(BlockNo::new(0)),
        BlockState::Leased { slot: 7 }
    );
    let q0 = disk.quarantine_leased(leased, 100);
    let q1 = disk.quarantine_extent(ExtentRange::single(BlockNo::new(1)).unwrap(), 200);
    disk.assert_strict_conservation();
    assert_eq!(disk.block_counts().quarantined, 2);
    assert_eq!(range.nblocks, 2);

    // Cannot reclaim before safe_xid.
    let q0 = disk.reclaim_quarantined(q0, 99).unwrap_err();
    let r0 = disk.reclaim_quarantined(q0, 100).unwrap();
    assert_eq!(r0, ExtentRange::single(BlockNo::new(0)).unwrap());
    assert_eq!(disk.block_state(BlockNo::new(0)), BlockState::Free);

    let r1 = disk.reclaim_quarantined(q1, 200).unwrap();
    assert_eq!(r1, ExtentRange::single(BlockNo::new(1)).unwrap());
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    assert_eq!(disk.block_counts().free, 4);
}

#[test]
#[should_panic(expected = "on-disk UAF: attempted to read Free block 0")]
fn reading_free_block_panics_with_uaf() {
    let disk = ShadowDisk::with_free_blocks(2);
    let mut buf = [0u8; SIFT_RS_BLCKSZ];
    let _ = disk.read_page(RelHandle::null(), 0, &mut buf);
}

#[test]
#[should_panic(expected = "on-disk UAF: attempted to read Unallocated block 0")]
fn reading_unallocated_block_panics_with_uaf() {
    let disk = ShadowDisk::with_unallocated(2);
    let mut buf = [0u8; SIFT_RS_BLCKSZ];
    let _ = disk.read_page(RelHandle::null(), 0, &mut buf);
}

#[test]
#[should_panic(expected = "on-disk double-free: block 0 is already Free")]
fn double_free_free_to_free_panics() {
    let disk = ShadowDisk::with_free_blocks(2);
    disk.free_block(BlockNo::new(0));
}

#[test]
#[should_panic(expected = "on-disk double-free: block 0 is already Quarantined")]
fn double_free_quarantined_to_quarantined_panics() {
    let disk = ShadowDisk::with_free_blocks(1);
    let ext = disk.alloc_extent(1).unwrap();
    let proof = commit_page(&disk, BlockNo::new(0), 1);
    let range = disk.promote_to_live(ext, &proof, BlockOwnerKind::PartData, 1);
    let _q1 = disk.quarantine_extent(range, 50);
    let _q2 = disk.quarantine_extent(range, 51);
}

#[test]
#[should_panic(expected = "on-disk double-free: block 0 is already Free")]
fn quarantining_free_block_panics_with_double_free() {
    let disk = ShadowDisk::with_free_blocks(1);
    let _q = disk.quarantine_extent(ExtentRange::single(BlockNo::new(0)).unwrap(), 10);
}

#[test]
#[should_panic(expected = "WAL violation: attempted to write block 0 outside an active XlogTx")]
fn writing_outside_active_xlog_tx_panics() {
    let disk = ShadowDisk::with_free_blocks(1);
    let _ext = disk.alloc_extent(1).unwrap();
    let page = [0u8; SIFT_RS_BLCKSZ];
    let _ = disk.xlog_stage_page(
        XlogHandle(999),
        RelHandle::null(),
        BlockNo::new(0),
        XlogImageMode::FullImage,
        &page,
    );
}

#[test]
fn validator_failure_aborts_shadow_disk_wal_and_preserves_disk() {
    let disk = ShadowDisk::with_free_blocks(1);
    let ext = disk.alloc_extent(1).unwrap();
    let proof = commit_page(&disk, BlockNo::new(0), 0x11);
    let _range = disk.promote_to_live(ext, &proof, BlockOwnerKind::Meta, 1);
    assert_eq!(disk.current_lsn(), 1);

    // Attempt a bad write that violates SiftPageValidator.
    let mut bad_tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let slot = bad_tx.register_delta(BlockNo::new(0)).unwrap();
    bad_tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET as usize] = 0x99;
    bad_tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET as usize + 128] = 0xAA; // illegal write past pd_lower
    assert!(bad_tx.commit(&SiftPageValidator).is_err());

    assert_eq!(disk.current_lsn(), 1);
    assert_eq!(disk.aborted_xlogs(), 1);

    let mut readback = [0u8; SIFT_RS_BLCKSZ];
    disk.read_page(RelHandle::null(), 0, &mut readback).unwrap();
    assert_eq!(readback[SIFT_PAGE_DATA_OFFSET as usize], 0x11);
    assert_eq!(readback[SIFT_PAGE_DATA_OFFSET as usize + 128], 0);
}

#[test]
fn crash_snapshots_and_standby_replay_simulation() {
    let disk = ShadowDisk::with_free_blocks(2);

    // LSN 1: allocate and commit block 0 with tag 0x11.
    let ext0 = disk.alloc_extent(1).unwrap();
    let p1 = commit_page(&disk, BlockNo::new(0), 0x11);
    assert_eq!(p1.lsn(), 1);
    let r0 = disk.promote_to_live(ext0, &p1, BlockOwnerKind::PartData, 1);

    // LSN 2: update block 0 to tag 0x22.
    let p2 = commit_page(&disk, BlockNo::new(0), 0x22);
    assert_eq!(p2.lsn(), 2);

    // Quarantine & reclaim block 0, then commit block 1 at LSN 3.
    let q0 = disk.quarantine_extent(r0, 10);
    let _ = disk.reclaim_quarantined(q0, 10).unwrap();
    let ext1 = disk.alloc_extent_at(BlockNo::new(1), 1).unwrap();
    let p3 = commit_page(&disk, BlockNo::new(1), 0x33);
    assert_eq!(p3.lsn(), 3);
    let _r1 = disk.promote_to_live(ext1, &p3, BlockOwnerKind::PartHeader, 2);

    assert_eq!(disk.snapshot_lsns(), vec![0, 1, 2, 3]);
    assert_eq!(disk.block_state(BlockNo::new(0)), BlockState::Free);
    assert_eq!(
        disk.block_state(BlockNo::new(1)),
        BlockState::Live {
            owner_kind: BlockOwnerKind::PartHeader,
            generation: 2
        }
    );

    // Lagging standby at LSN 1 still sees block 0 as Live with tag 0x11!
    let sb1 = disk.standby_view(1).unwrap();
    assert_eq!(sb1.applied_lsn(), 1);
    assert!(sb1.xlog_start(RelHandle::null()).is_err());
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    sb1.read_page(RelHandle::null(), 0, &mut page).unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], 0x11);

    // Standby at LSN 2 sees block 0 with tag 0x22.
    let sb2 = disk.standby_view(2).unwrap();
    sb2.read_page(RelHandle::null(), 0, &mut page).unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], 0x22);

    // Non-destructive crash clone at LSN 1 sees tag 0x11 while primary stays at LSN 3.
    let crashed1 = disk.clone_at_lsn(1).unwrap();
    assert_eq!(crashed1.current_lsn(), 1);
    assert_eq!(disk.current_lsn(), 3);
    crashed1.read_page(RelHandle::null(), 0, &mut page).unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], 0x11);

    // In-place crash rollback to LSN 2 restores block 0 (tag 0x22) and frees block 1.
    disk.simulate_crash_at(2).unwrap();
    assert_eq!(disk.current_lsn(), 2);
    assert_eq!(disk.snapshot_lsns(), vec![0, 1, 2]);
    assert_eq!(disk.block_state(BlockNo::new(1)), BlockState::Free);
    disk.read_page(RelHandle::null(), 0, &mut page).unwrap();
    assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], 0x22);
    disk.verify_full_conservation();
}

#[test]
#[should_panic(expected = "standby on-disk UAF at LSN 3: attempted to read Free block 0")]
fn standby_view_catches_uaf_after_reclaim_replay() {
    let disk = ShadowDisk::with_free_blocks(2);
    let ext0 = disk.alloc_extent(1).unwrap();
    let p1 = commit_page(&disk, BlockNo::new(0), 0x11);
    let r0 = disk.promote_to_live(ext0, &p1, BlockOwnerKind::PartData, 1);

    let _p2 = commit_page(&disk, BlockNo::new(0), 0x22);
    let q0 = disk.quarantine_extent(r0, 10);
    let _ = disk.reclaim_quarantined(q0, 10).unwrap();
    let ext1 = disk.alloc_extent_at(BlockNo::new(1), 1).unwrap();
    let p3 = commit_page(&disk, BlockNo::new(1), 0x33);
    let _r1 = disk.promote_to_live(ext1, &p3, BlockOwnerKind::PartData, 2);

    let sb3 = disk.standby_view(3).unwrap();
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    let _ = sb3.read_page(RelHandle::null(), 0, &mut page);
}

#[test]
fn uncommitted_guard_rolls_back_shadow_disk_allocations_on_drop() {
    let disk = ShadowDisk::with_free_blocks(4);
    {
        let mut guard = UncommittedExtentGuard::new(&disk);
        let ext = disk.alloc_extent(2).unwrap();
        guard.track_extent(ext);
        assert_eq!(disk.block_counts().allocated_uncommitted, 2);
        // Simulate early `?` error before commit.
    }
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
    assert_eq!(disk.block_counts().free, 4);
}

#[test]
fn replay_zero_hole_simulates_generic_xlog_hole_zeroing() {
    let disk = ShadowDisk::with_free_blocks(1);
    disk.set_replay_zero_hole(true);

    let ext = disk.alloc_extent(1).unwrap();
    let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(0)).unwrap();
    init_sift_page(tx.page_mut(s), 34, 0, 0, 1);
    set_page_used(tx.page_mut(s), 4).unwrap();
    // Put stale non-zero bytes in hole on full image to verify delta replay zeroes them.
    tx.page_mut(s)[SIFT_PAGE_DATA_OFFSET as usize + 32] = 0x77;
    let p1 = tx.commit(&NoopPageValidator).unwrap();
    let _ = disk.promote_to_live(ext, &p1, BlockOwnerKind::PartData, 1);

    let mut tx2 = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let s2 = tx2.register_delta(BlockNo::new(0)).unwrap();
    tx2.page_mut(s2)[SIFT_PAGE_DATA_OFFSET as usize] = 0x42;
    let _p2 = tx2.commit(&SiftPageValidator).unwrap();

    let mut out = [0u8; SIFT_RS_BLCKSZ];
    disk.read_page(RelHandle::null(), 0, &mut out).unwrap();
    assert_eq!(out[SIFT_PAGE_DATA_OFFSET as usize], 0x42);
    assert_eq!(out[SIFT_PAGE_DATA_OFFSET as usize + 32], 0);
}

#[test]
#[should_panic(expected = "WAL violation: attempted to write Free block 0")]
fn writing_to_free_block_inside_xlog_panics() {
    let disk = ShadowDisk::with_free_blocks(1);
    let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(0)).unwrap();
    init_sift_page(tx.page_mut(s), 34, 0, 0, 1);
    let _ = tx.commit(&SiftPageValidator);
}

#[test]
#[should_panic(expected = "WAL violation: attempted to write Quarantined block 0")]
fn writing_to_quarantined_block_inside_xlog_panics() {
    let disk = ShadowDisk::with_free_blocks(1);
    let ext = disk.alloc_extent(1).unwrap();
    let p = commit_page(&disk, BlockNo::new(0), 1);
    let r = disk.promote_to_live(ext, &p, BlockOwnerKind::PartData, 1);
    let _q = disk.quarantine_extent(r, 100);

    let mut tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(0)).unwrap();
    init_sift_page(tx.page_mut(s), 34, 0, 0, 2);
    let _ = tx.commit(&SiftPageValidator);
}

#[test]
#[should_panic(expected = "on-disk double-allocation: block 0 is already Live")]
fn double_allocating_live_block_panics() {
    let disk = ShadowDisk::with_free_blocks(2);
    let ext = disk.alloc_extent_at(BlockNo::new(0), 1).unwrap();
    let p = commit_page(&disk, BlockNo::new(0), 1);
    let _r = disk.promote_to_live(ext, &p, BlockOwnerKind::Meta, 1);
    let _ = disk.alloc_extent_at(BlockNo::new(0), 1);
}

#[test]
fn commit_leased_and_crash_at_every_wal_commit_stress() {
    let disk = ShadowDisk::new();
    let mut expected_tags: Vec<(u64, u32, u8)> = Vec::new();

    // Commit 10 sequential allocations (mix of direct extents and leased blocks),
    // exercising auto-extension and recording expected page tags per LSN.
    for i in 0u32..10 {
        let tag = (i as u8) + 1;
        let ext = disk.alloc_extent(1).unwrap();
        assert_eq!(ext.start(), BlockNo::new(i));
        if i % 2 == 0 {
            let proof = commit_page(&disk, BlockNo::new(i), tag);
            let _ = disk.promote_to_live(ext, &proof, BlockOwnerKind::PartData, u64::from(i));
            expected_tags.push((proof.lsn(), i, tag));
        } else {
            let leased = disk.lease_allocated(ext, i).unwrap();
            let proof = commit_page(&disk, BlockNo::new(i), tag);
            let _ = disk.commit_leased(leased, &proof, BlockOwnerKind::FsmSlab, u64::from(i));
            expected_tags.push((proof.lsn(), i, tag));
        }
        disk.assert_strict_conservation();
        disk.verify_full_conservation();
    }

    // Verify crash-recovery clone AND standby view at EVERY recorded commit LSN!
    for &(lsn, blk, tag) in &expected_tags {
        let sb = disk.standby_view(lsn).unwrap();
        assert_eq!(sb.applied_lsn(), lsn);
        assert_eq!(sb.nblocks(), blk + 1);
        let mut page = [0u8; SIFT_RS_BLCKSZ];
        sb.read_page(RelHandle::null(), blk, &mut page).unwrap();
        assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], tag);

        let crashed = disk.clone_at_lsn(lsn).unwrap();
        assert_eq!(crashed.current_lsn(), lsn);
        crashed.assert_strict_conservation();
        crashed.verify_full_conservation();
        crashed
            .read_page(RelHandle::null(), blk, &mut page)
            .unwrap();
        assert_eq!(page[SIFT_PAGE_DATA_OFFSET as usize], tag);
    }

    // Dropping an active uncommitted XlogGuard after crash rollback must not panic.
    let stale_tx = XlogGuard::start(&disk, RelHandle::null()).unwrap();
    disk.simulate_crash_at(5).unwrap();
    assert_eq!(disk.current_lsn(), 5);
    drop(stale_tx);
    disk.assert_strict_conservation();
    disk.verify_full_conservation();
}
