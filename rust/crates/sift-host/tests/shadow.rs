use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{Host, RelHandle, ShadowDisk};

#[test]
#[should_panic(expected = "on-disk UAF: attempted to read Unallocated block 0")]
fn reading_unallocated_block_panics_with_uaf() {
    let disk = ShadowDisk::with_unallocated(2);
    let mut buf = [0u8; SIFT_RS_BLCKSZ];
    let _ = disk.read_page(RelHandle::null(), 0, &mut buf);
}
