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
    FsmChainPage, FsmHorizons, FsmListPage, FsmRootPage, INVALID_FULL_XID, OrphanHints,
    QuarantinePeek, RelLocator, SIFT_FSM_CHAIN_SLABS, SIFT_FSM_CLASS_QUEUE,
    SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_QUEUE_CAP,
    SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_V2_OFF, SIFT_FSM_SLAB_FIRST, SIFT_FSM_STAMP_OFF,
    SIFT_FSM_STRUCT_FENCE_OFF, SIFT_FSM_STRUCT_OFF, SiftFsmExtent, SiftFsmMetaPageData,
    SiftFsmRootV2, SiftFsmSlab, SiftFsmStructFence, SiftFsmStructQueue, SiftQueueDirectory,
    SiftShrinkBlock, SlabDirectory, StructQueueDrainDecision, SweepAbortReason, SweepPlan,
    check_orphans_safe, class_blocks, class_floor, coalesce_extents, evaluate_struct_head_drain,
    high_water_check, meta_reserve, reclaim_blocker, record_replay_fence,
    release_guard_check_batch, release_guard_check_unheld, slab_init, slab_rehome_start,
    standby_feedback_pinned,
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
