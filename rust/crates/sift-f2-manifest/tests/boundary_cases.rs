use sift_f2_manifest::part_tail::{decode_part_tail_page, format_part_tail_page};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::BlockNo;

#[test]
fn empty_tail_requires_matching_owner_and_intact_payload() {
    let mut page = [0; BLCKSZ];
    let block = BlockNo::INVALID;
    assert!(decode_part_tail_page(&page, block, 1).is_err());
    format_part_tail_page(&mut page, 7, 1, &Default::default(), true).unwrap();
    let tail = decode_part_tail_page(&page, block, 1).unwrap();
    assert!(tail.is_empty());
    assert_eq!(tail.tail_gen, 7);
    assert!(decode_part_tail_page(&page, block, 2).is_err());
    for offset in [0, 16, 40] {
        let mut damaged = page;
        damaged[SIFT_PAGE_DATA_OFFSET + offset] ^= 1;
        assert!(decode_part_tail_page(&damaged, block, 1).is_err());
    }
}
