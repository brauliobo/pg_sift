#![forbid(unsafe_code)]

//! Wire-format ABI parity, slab hysteresis, bit-51 struct-queue state machine,
//! `rc18` standby/rehome fixes, skew-binary directory, and orphan-sweep tests.

use sift_abi::SiftStatus;
use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET};
use sift_host::{BlockNo, ExtentRange};

use sift_f2_fsm::{
    FsmRootPage, ReleaseCheck, SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SiftFsmExtent,
    SiftFsmStructFence,
};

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
    assert_eq!(usize::from(reader.header().pd_upper), SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF);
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
    root.fence = SiftFsmStructFence { epoch: 41, lsn: 0x1234_5678 };
    root.encode_into(&mut page, false).unwrap();
    let reader2 = PageReader::open(&page).unwrap();
    assert_eq!(usize::from(reader2.header().pd_upper), SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF);
    let decoded2 = FsmRootPage::decode(&page).unwrap();
    assert!(decoded2.has_replay_fence);
    assert_eq!(decoded2.fence, root.fence);

    // Corrupting fence trailer MUST fail CRC32C!
    let mut bad_fence = page;
    bad_fence[SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF + 4] ^= 0x80;
    assert_eq!(FsmRootPage::decode(&bad_fence).unwrap_err().status(), SiftStatus::ErrCorruptIndex);
}

#[test]
fn a_release_is_refused_exactly_when_a_list_holds_one_of_its_blocks() {
    let released = [(40, 3), (10, 5), (20, 1)];
    let ranges = released.iter().map(|&(start, n)| ExtentRange::new(BlockNo::new(start), n).unwrap());
    let check = ReleaseCheck::new(ranges.collect()).unwrap();
    let is_released = |block: u32| released.iter().any(|&(start, n)| (start..start + n).contains(&block));
    for (start, nblocks) in (2..50).flat_map(|start| (0..12).map(move |n| (start, n))) {
        let held = [SiftFsmExtent { start: 100, nblocks: 9, fence: 0 }, SiftFsmExtent { start, nblocks, fence: 0 }];
        let twice = (start..start + nblocks).any(is_released);
        assert_eq!(check.check_unheld(&held).is_err(), twice, "{start} {nblocks}");
    }
}
