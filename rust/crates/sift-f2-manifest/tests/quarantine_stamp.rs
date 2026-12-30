use core::mem::{offset_of, size_of};

use sift_f2_manifest::inspect::{extract_quarantine_info, stamp_quarantine_meta_page};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::abi_consts::storage::{
    SIFT_META_FLAG_L0_COUNT, SIFT_META_FLAG_QUARANTINE_INFO, SIFT_META_FLAG_QUARANTINED,
    SIFT_META_FLAG_UNKEYED,
};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};

const FLAGS_AT: usize = SIFT_PAGE_DATA_OFFSET + offset_of!(SiftColMetaPageData, state_flags);

fn stamped_flags(before: u32, sqlerrcode: i32, reason: &str) -> u32 {
    let mut page = [0u8; BLCKSZ];
    let struct_size = u16::try_from(size_of::<SiftColMetaPageData>()).unwrap();
    page[SIFT_PAGE_DATA_OFFSET + 10..][..2].copy_from_slice(&struct_size.to_le_bytes());
    page[FLAGS_AT..][..4].copy_from_slice(&before.to_le_bytes());
    stamp_quarantine_meta_page(&mut page, sqlerrcode, reason);
    u32::from_le_bytes(page[FLAGS_AT..][..4].try_into().unwrap())
}

#[test]
fn quarantine_stamp_keeps_the_key_order_flag() {
    let marked = SIFT_META_FLAG_QUARANTINED | SIFT_META_FLAG_QUARANTINE_INFO;
    for before in [0, SIFT_META_FLAG_L0_COUNT, SIFT_META_FLAG_UNKEYED] {
        assert_eq!(stamped_flags(before, 7, "damaged"), before | marked);
        assert_eq!(
            stamped_flags(before, 0, ""),
            before | SIFT_META_FLAG_QUARANTINED
        );
    }
}

#[test]
fn quarantine_reason_needs_its_own_flag() {
    let marked = SIFT_META_FLAG_QUARANTINED | SIFT_META_FLAG_QUARANTINE_INFO;
    assert_eq!(
        extract_quarantine_info(marked, 7, b"damaged\0"),
        Some((7, b"damaged".to_vec()))
    );
    assert_eq!(
        extract_quarantine_info(
            SIFT_META_FLAG_QUARANTINED | SIFT_META_FLAG_UNKEYED,
            7,
            b"stale\0"
        ),
        None
    );
}
