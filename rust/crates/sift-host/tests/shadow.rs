#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{
    BlockNo, BlockOwnerKind, BlockState, CommitProof, ExtentRange, Host, RelHandle,
    SIFT_PAGE_DATA_OFFSET, ShadowDisk, SiftPageValidator, XlogGuard, XlogHandle, XlogImageMode,
    init_sift_page, set_page_used,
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
#[should_panic(expected = "on-disk UAF: attempted to read Unallocated block 0")]
fn reading_unallocated_block_panics_with_uaf() {
    let disk = ShadowDisk::with_unallocated(2);
    let mut buf = [0u8; SIFT_RS_BLCKSZ];
    let _ = disk.read_page(RelHandle::null(), 0, &mut buf);
}
