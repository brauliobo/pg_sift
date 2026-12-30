use sift_f2_wire::page::{BLCKSZ, SiftPageType};
use sift_f2_wire::page_ops::{
    page_get_used, page_init_part, page_layout_ok, page_opaque_gen, page_opaque_type, page_seal,
    page_set_used, page_sum_ok, sift_fmix64, sift_tid_block_bit,
};

#[test]
fn page_ops_init_seal_verify() {
    let mut page = [0u8; BLCKSZ];
    page_init_part(&mut page, SiftPageType::Meta as u16, 42, 7);
    assert!(page_layout_ok(&page));
    assert_eq!(page_opaque_type(&page), SiftPageType::Meta as u16);
    assert_eq!(page_opaque_gen(&page), 42);
    page_set_used(&mut page, 64);
    assert_eq!(page_get_used(&page), 64);
    page_seal(&mut page);
    assert!(page_sum_ok(&page));
    assert_ne!(sift_fmix64(1), sift_fmix64(2));
    assert_eq!(sift_tid_block_bit(0x10000).count_ones(), 1);
}
