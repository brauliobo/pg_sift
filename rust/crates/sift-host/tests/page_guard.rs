#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::RefCell;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    AllocatedExtent, BlockNo, ExtentRange, ExtentReleaser, Host, LeasedPage,
    MAX_GENERIC_XLOG_PAGES, MemHost, QuarantinedExtent, RelHandle, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SIFT_PT_FSM_META, SiftError, SiftPageValidator,
    UncommittedExtentGuard, XlogGuard, init_sift_page, set_page_used,
};

fn write_u16_le(page: &mut [u8; SIFT_RS_BLCKSZ], off: usize, val: u16) {
    page[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

struct RecordingReleaser {
    released_extents: RefCell<Vec<ExtentRange>>,
    released_leased: RefCell<Vec<(BlockNo, u32)>>,
}

impl RecordingReleaser {
    fn new() -> Self {
        Self {
            released_extents: RefCell::new(Vec::new()),
            released_leased: RefCell::new(Vec::new()),
        }
    }
}

impl ExtentReleaser for RecordingReleaser {
    fn release_uncommitted_extent(&self, ext: AllocatedExtent) {
        self.released_extents.borrow_mut().push(ext.into_released());
    }

    fn release_uncommitted_leased(&self, page: LeasedPage) {
        self.released_leased.borrow_mut().push(page.into_returned());
    }
}

#[test]
fn block_no_and_extent_range_validation() {
    assert!(!BlockNo::INVALID.is_valid());
    assert!(BlockNo::META.is_valid());
    assert_eq!(BlockNo::new(4).checked_add(3), Some(BlockNo::new(7)));
    assert_eq!(BlockNo::new(u32::MAX - 1).checked_add(1), None);

    assert!(ExtentRange::new(BlockNo::new(0), 0).is_err());
    assert!(ExtentRange::new(BlockNo::INVALID, 1).is_err());
    assert!(ExtentRange::new(BlockNo::new(u32::MAX - 2), 2).is_err());

    let r = ExtentRange::new(BlockNo::new(10), 4).unwrap();
    assert_eq!(r.end_raw(), 14);
    assert!(r.contains(BlockNo::new(10)));
    assert!(r.contains(BlockNo::new(13)));
    assert!(!r.contains(BlockNo::new(14)));
    let blks: Vec<u32> = r.blocks().map(BlockNo::as_u32).collect();
    assert_eq!(blks, vec![10, 11, 12, 13]);
}

#[test]
fn quarantined_extent_enforces_safe_xid_horizon() {
    let q = QuarantinedExtent::new(BlockNo::new(20), 2, 500).unwrap();
    assert!(!q.is_reclaimable(499));
    assert!(q.is_reclaimable(500));

    let q = q.try_reclaim(499).unwrap_err();
    let range = q.try_reclaim(500).unwrap();
    assert_eq!(range, ExtentRange::new(BlockNo::new(20), 2).unwrap());
}

#[test]
fn uncommitted_guard_releases_on_drop_and_disarms_on_commit_proof() {
    let host = MemHost::new();
    let releaser = RecordingReleaser::new();

    {
        let mut guard = UncommittedExtentGuard::new(&releaser);
        guard.track_extent(AllocatedExtent::new(BlockNo::new(5), 2).unwrap());
        guard.track_leased(LeasedPage::new(BlockNo::new(9), 3).unwrap());
        assert_eq!(guard.tracked_extents(), 1);
        assert_eq!(guard.tracked_leased(), 1);
        // Dropped without disarm -> triggers automatic rollback release.
    }
    assert_eq!(
        *releaser.released_extents.borrow(),
        vec![ExtentRange::new(BlockNo::new(5), 2).unwrap()]
    );
    assert_eq!(
        *releaser.released_leased.borrow(),
        vec![(BlockNo::new(9), 3)]
    );

    releaser.released_extents.borrow_mut().clear();
    releaser.released_leased.borrow_mut().clear();

    let mut guard = UncommittedExtentGuard::new(&releaser);
    guard.track_extent(AllocatedExtent::new(BlockNo::new(12), 4).unwrap());
    guard.track_leased(LeasedPage::new(BlockNo::new(16), 1).unwrap());

    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(12)).unwrap();
    init_sift_page(tx.page_mut(s), 34, 0, 1, 7);
    let proof = tx.commit(&SiftPageValidator).unwrap();
    assert_eq!(proof.pages_committed(), 1);
    assert!(proof.lsn() >= 1);

    let (exts, leased) = guard.disarm(&proof);
    assert_eq!(exts, vec![ExtentRange::new(BlockNo::new(12), 4).unwrap()]);
    assert_eq!(leased, vec![BlockNo::new(16)]);
    assert!(releaser.released_extents.borrow().is_empty());
    assert!(releaser.released_leased.borrow().is_empty());
}

#[test]
fn xlog_guard_enforces_max_4_pages_and_deduplicates() {
    let host = MemHost::new();
    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();

    let s0 = tx.register_full(BlockNo::new(0)).unwrap();
    let s0_dup = tx.register_full(BlockNo::new(0)).unwrap();
    assert_eq!(s0, s0_dup);
    assert_eq!(tx.len(), 1);

    let _s1 = tx.register_full(BlockNo::new(1)).unwrap();
    let _s2 = tx.register_full(BlockNo::new(2)).unwrap();
    let _s3 = tx.register_full(BlockNo::new(3)).unwrap();
    assert_eq!(tx.len(), MAX_GENERIC_XLOG_PAGES);

    let err = tx.register_full(BlockNo::new(4)).unwrap_err();
    assert_eq!(err.status(), sift_abi::SiftStatus::ErrLimit);

    // Dropping uncommitted tx auto-aborts.
    drop(tx);
    assert_eq!(host.aborted_xlogs(), 1);
}

#[test]
fn page_validator_aborts_corrupt_full_and_delta_writes_without_touching_disk() {
    let host = MemHost::new();

    // Commit a valid initial Sift page at block 1.
    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let slot = tx.register_full(BlockNo::new(1)).unwrap();
    init_sift_page(tx.page_mut(slot), 34, 0, 0, 99);
    set_page_used(tx.page_mut(slot), 8).unwrap();
    tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET as usize..SIFT_PAGE_DATA_OFFSET as usize + 8]
        .copy_from_slice(b"GOODDATA");
    let proof = tx.commit(&SiftPageValidator).unwrap();
    let lsn_after_good = proof.lsn();

    // Attempt 1: corrupt delta write past pd_lower into the GenericXLog hole.
    let mut bad_tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let slot = bad_tx.register_delta(BlockNo::new(1)).unwrap();
    bad_tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET as usize] = b'B';
    bad_tx.page_mut(slot)[SIFT_PAGE_DATA_OFFSET as usize + 64] = 0xFF; // past pd_lower!
    let err = bad_tx.commit(&SiftPageValidator).unwrap_err();
    assert!(err.to_string().contains("past pd_lower"));
    assert_eq!(host.lsn(), lsn_after_good);
    assert_eq!(host.aborted_xlogs(), 1);

    // Attempt 2: corrupt delta write modifying special space.
    let mut bad_tx2 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let slot = bad_tx2.register_delta(BlockNo::new(1)).unwrap();
    bad_tx2.page_mut(slot)[SIFT_PAGE_SPECIAL_OFFSET as usize] ^= 1;
    let err2 = bad_tx2.commit(&SiftPageValidator).unwrap_err();
    assert!(err2.to_string().contains("special space"));
    assert_eq!(host.lsn(), lsn_after_good);
    assert_eq!(host.aborted_xlogs(), 2);

    // Disk still has untouched "GOODDATA" and zero bytes in hole.
    let mut readback = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(RelHandle::null(), 1, &mut readback).unwrap();
    assert_eq!(
        &readback[SIFT_PAGE_DATA_OFFSET as usize..SIFT_PAGE_DATA_OFFSET as usize + 8],
        b"GOODDATA"
    );
    assert_eq!(readback[SIFT_PAGE_DATA_OFFSET as usize + 64], 0);
}

#[test]
fn custom_closure_validator_rejects_bad_page_and_aborts() {
    let host = MemHost::new();
    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(3)).unwrap();
    tx.page_mut(s)[0] = 0xDE;

    let validator = |blk: BlockNo, page: &[u8; SIFT_RS_BLCKSZ]| {
        if page[0] != 0x42 {
            return Err(SiftError::CorruptIndex {
                msg: format!("bad magic on {blk}"),
                detail: String::new(),
            });
        }
        Ok(())
    };

    let err = tx.commit(&validator).unwrap_err();
    assert_eq!(err.status(), sift_abi::SiftStatus::ErrCorruptIndex);
    assert_eq!(host.lsn(), 0);
    assert_eq!(host.aborted_xlogs(), 1);

    // Page 3 was never written to disk.
    let mut out = [0u8; SIFT_RS_BLCKSZ];
    assert!(host.read_page(RelHandle::null(), 3, &mut out).is_err());
}

#[test]
fn fsm_meta_allows_trailer_between_pd_upper_and_pd_special() {
    let host = MemHost::new();

    // Non-FSM page with pd_upper < pd_special must be rejected.
    let mut bad_tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s = bad_tx.register_full(BlockNo::new(2)).unwrap();
    init_sift_page(bad_tx.page_mut(s), 34, 0, 0, 1);
    write_u16_le(bad_tx.page_mut(s), 14, SIFT_PAGE_SPECIAL_OFFSET - 64);
    assert!(bad_tx.commit(&SiftPageValidator).is_err());

    // FSM_META page with trailer below pd_special must succeed (full + delta).
    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s = tx.register_full(BlockNo::new(2)).unwrap();
    init_sift_page(tx.page_mut(s), SIFT_PT_FSM_META, 0, 0, 1);
    write_u16_le(tx.page_mut(s), 14, SIFT_PAGE_SPECIAL_OFFSET - 64);
    let _p1 = tx.commit(&SiftPageValidator).unwrap();

    let mut tx2 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s2 = tx2.register_delta(BlockNo::new(2)).unwrap();
    write_u16_le(tx2.page_mut(s2), 14, SIFT_PAGE_SPECIAL_OFFSET - 128);
    let _p2 = tx2.commit(&SiftPageValidator).unwrap();
}

#[test]
fn register_delta_with_before_performs_zero_disk_reads() {
    let host = MemHost::new();
    let mut before = [0u8; SIFT_RS_BLCKSZ];
    init_sift_page(&mut before, 34, 0, 0, 5);
    set_page_used(&mut before, 4).unwrap();
    before[SIFT_PAGE_DATA_OFFSET as usize] = 0x10;

    // Inject read failure on block 9 to prove register_delta_with_before never reads disk.
    host.set_fail_blkno(9);

    let mut tx = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s = tx
        .register_delta_with_before(BlockNo::new(9), &before)
        .unwrap();
    tx.page_mut(s)[SIFT_PAGE_DATA_OFFSET as usize] = 0x20;
    let proof = tx.commit(&SiftPageValidator).unwrap();
    assert_eq!(proof.pages_committed(), 1);

    host.set_fail_blkno(MemHost::NO_FAIL_BLK);
    let mut out = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(RelHandle::null(), 9, &mut out).unwrap();
    assert_eq!(out[SIFT_PAGE_DATA_OFFSET as usize], 0x20);
}

#[test]
#[should_panic(expected = "XlogSlot belongs to a different XlogGuard transaction")]
fn cross_transaction_slot_access_panics() {
    let host = MemHost::new();
    let mut tx1 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s1 = tx1.register_full(BlockNo::new(0)).unwrap();
    let tx2 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let _ = tx2.page(s1);
}
