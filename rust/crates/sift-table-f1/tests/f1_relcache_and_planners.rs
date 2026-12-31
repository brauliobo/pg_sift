use sift_abi::SIFT_RS_BLCKSZ;
use sift_f1_store::enc::{SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF};
use sift_f1_store::wire::SiftPageType;
use sift_table_f1::relcache::{check_minimal_tuple, find_page_rec_offset};

fn make_wbuf_page(gen_id: u64, nrows: u16, flags: u16, slot1: u16, inline_len: u16) -> Vec<u8> {
    let mut pg = vec![0u8; SIFT_RS_BLCKSZ];
    let special = (SIFT_RS_BLCKSZ - 16) as u16;
    pg[14..16].copy_from_slice(&special.to_le_bytes());
    pg[16..18].copy_from_slice(&special.to_le_bytes());
    pg[special as usize..special as usize + 2].copy_from_slice(&(SiftPageType::WbufData as u16).to_le_bytes());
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

fn page_with_row_len(row_len: u32, rec_flags: u16, inline_len: u16) -> Vec<u8> {
    let mut page = make_wbuf_page(42, 1, 0, 600, inline_len);
    page[624..628].copy_from_slice(&row_len.to_le_bytes());
    page[636..638].copy_from_slice(&rec_flags.to_le_bytes());
    page
}

#[test]
fn inline_row_cannot_be_longer_than_its_stored_bytes() {
    for (row_len, flags, inline_len, found) in [
        (32, 0, 32, true),
        (33, 0, 32, false),
        (8192, 0, 32, false),
        (u32::MAX, 0, 0, false),
        (9000, SIFT_TBL_REC_OVF, 0, true),
    ] {
        let page = page_with_row_len(row_len, flags, inline_len);
        assert_eq!(find_page_rec_offset(&page, 42, 1).is_ok(), found, "row_len {row_len} flags {flags}");
    }
}

#[test]
fn record_at_the_end_of_its_page() {
    const RECORD_HEADER: usize = 24;
    const HEADER_AT_END: u16 = (SIFT_RS_BLCKSZ - 24 - 16 - RECORD_HEADER) as u16;
    let past = Err("sift_table write buffer page holds a record that reaches past the page");
    let misaligned = Err("sift_table write buffer page holds a record at a misaligned offset");
    for (slot, inline_len, row_len, want) in [
        (64, 16, 16, Ok(true)),
        (64, 16, 17, past),
        (64, 0, 8192, past),
        (0, 0, 0, Ok(false)),
        (65532, 0, 0, past),
        (100, 60000, 60000, past),
        (HEADER_AT_END - 100, 100, 100, Ok(true)),
        (HEADER_AT_END, 0, 0, Ok(true)),
        (HEADER_AT_END - 96, 100, 100, past),
        (HEADER_AT_END + 4, 0, 0, past),
        (HEADER_AT_END - 99, 100, 100, misaligned),
    ] {
        let mut page = make_wbuf_page(42, 1, 0, slot, inline_len);
        let record = 24 + usize::from(slot);
        if slot != 0 && record + RECORD_HEADER <= SIFT_RS_BLCKSZ - 16 {
            page[record..record + 4].copy_from_slice(&u32::to_le_bytes(row_len));
        }
        let found = find_page_rec_offset(&page, 42, 1).map(|at| at.is_some()).map_err(|e| e.to_string());
        assert_eq!(found.as_ref().map(|&found| found).map_err(String::as_str), want, "slot {slot} inline {inline_len}");
    }
}

#[test]
fn minimal_tuple_length_matches_its_bytes() {
    let tuple = |stated: u32, held: usize| {
        let mut bytes = vec![0u8; held];
        bytes[..4].copy_from_slice(&stated.to_le_bytes());
        bytes
    };
    assert!(check_minimal_tuple(&tuple(32, 32)).is_ok());
    for (stated, held) in [(33, 32), (8192, 32), (31, 32), (8, 8)] {
        assert!(check_minimal_tuple(&tuple(stated, held)).is_err(), "stated {stated} held {held}");
    }
    assert!(check_minimal_tuple(&[]).is_err());
}
