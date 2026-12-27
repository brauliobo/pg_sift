#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::cell::RefCell;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    AllocatedExtent, BlockNo, ExtentRange, ExtentReleaser, Host, LeasedPage,
    MAX_GENERIC_XLOG_PAGES, MemHost, QuarantinedExtent, RelHandle, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SIFT_PT_FSM_META, SiftError, SiftPageValidator, XlogGuard,
    init_sift_page, set_page_used,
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
#[should_panic(expected = "XlogSlot belongs to a different XlogGuard transaction")]
fn cross_transaction_slot_access_panics() {
    let host = MemHost::new();
    let mut tx1 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let s1 = tx1.register_full(BlockNo::new(0)).unwrap();
    let tx2 = XlogGuard::start(&host, RelHandle::null()).unwrap();
    let _ = tx2.page(s1);
}
