use sift_abi::SIFT_RS_BLCKSZ;
use sift_f1_store::enc::SIFT_TBL_PAGE_OVFDATA;
use sift_f1_store::wire::SiftPageType;
use sift_table_f1::relcache::find_page_rec_offset;

fn make_wbuf_page(gen_id: u64, nrows: u16, flags: u16, slot1: u16, inline_len: u16) -> Vec<u8> {
    let mut pg = vec![0u8; SIFT_RS_BLCKSZ];
    let special = (SIFT_RS_BLCKSZ - 16) as u16;
    pg[14..16].copy_from_slice(&special.to_le_bytes());
    pg[16..18].copy_from_slice(&special.to_le_bytes());
    pg[special as usize..special as usize + 2]
        .copy_from_slice(&(SiftPageType::WbufData as u16).to_le_bytes());
    pg[special as usize + 8..special as usize + 16].copy_from_slice(&gen_id.to_le_bytes());
    let data = &mut pg[24..special as usize];
    data[4..6].copy_from_slice(&nrows.to_le_bytes());
    data[6..8].copy_from_slice(&flags.to_le_bytes());
    if slot1 != 0 {
        data[16..18].copy_from_slice(&slot1.to_le_bytes());
        let s = slot1 as usize;
        if s + 16 <= data.len() {
            data[s + 14..s + 16].copy_from_slice(&inline_len.to_le_bytes());
        }
    }
    pg
}

#[test]
fn page_rec_offset_validates_bounds_alignment_and_flags() {
    let valid = make_wbuf_page(42, 1, 0, 600, 32);
    assert_eq!(find_page_rec_offset(&valid, 42, 1).unwrap(), Some(24 + 600));
    assert_eq!(find_page_rec_offset(&valid, 99, 1).unwrap(), None);
    assert_eq!(find_page_rec_offset(&valid, 42, 2).unwrap(), None);

    let ovf = make_wbuf_page(42, 1, SIFT_TBL_PAGE_OVFDATA, 600, 32);
    assert_eq!(find_page_rec_offset(&ovf, 42, 1).unwrap(), None);

    let misaligned = make_wbuf_page(42, 1, 0, 602, 32);
    assert!(find_page_rec_offset(&misaligned, 42, 1).is_err());

    let past_end = make_wbuf_page(42, 1, 0, 600, 8000);
    assert!(find_page_rec_offset(&past_end, 42, 1).is_err());

    let too_many = make_wbuf_page(42, 400, 0, 600, 32);
    assert!(find_page_rec_offset(&too_many, 42, 350).is_err());
}
