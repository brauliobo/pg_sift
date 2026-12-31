//! Table write buffer pages: header, records and relocation.

use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f1_store::enc::{SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF};
use sift_f1_store::wire::SiftPageType;
use sift_host::{SiftError, SiftErrorKind};
use sift_table_f1::relcache::find_page_rec_offset;
use sift_table_f1::wbuf::{
    RecEdit, TBL_PAGE_INIT, WbufHeader, edit_page_rec, init_data_page, page_rec, page_recs, relocate_data_page,
};

const HDR: usize = 128;
const DATA: usize = 24;
const REC: usize = DATA + TBL_PAGE_INIT;
const GENERATION: u64 = 9;

fn header(npages: u32) -> PageBytes {
    let mut p = [0u8; 8192];
    WbufHeader::init(&mut p, 4096, 1024, 500);
    for i in 1..npages {
        WbufHeader::read(&p).unwrap().push(&mut p, 500 + i);
    }
    p
}

fn shift(blk: u32) -> Result<u32, SiftError> {
    match blk {
        INVALID_BLOCK_NUMBER => Ok(blk),
        500..2000 => Ok(blk - 400),
        _ => Err(SiftError::corrupt_index("outside")),
    }
}

/// A data page with one record of `len` bytes, `inline_len` of them in the page.
fn data_page(len: u32, inline_len: u16, rec_flags: u16, aux: u32) -> PageBytes {
    let mut p = [0u8; 8192];
    put_u16_at(&mut p, 14, 8176);
    put_u16_at(&mut p, 16, 8176);
    put_u16_at(&mut p, 8176, SiftPageType::WbufData as u16);
    put_u64_at(&mut p, 8184, GENERATION);
    init_data_page(&mut p, 7, 0);
    put_u16_at(&mut p, DATA + 4, 1);
    put_u16_at(&mut p, DATA + 16, TBL_PAGE_INIT as u16);
    put_u32_at(&mut p, REC, len);
    put_u16_at(&mut p, REC + 12, rec_flags);
    put_u16_at(&mut p, REC + 14, inline_len);
    put_u32_at(&mut p, REC + 16, aux);
    p
}

#[test]
fn header_keeps_its_disk_layout() {
    let p = header(3);
    assert_eq!(p[HDR..HDR + 4], *b"ATLD");
    assert_eq!(u64_at(&p, HDR + 8), 4096);
    assert_eq!([16, 20, 24, 28, 32].map(|o| u32_at(&p, HDR + o)), [1024, 3, 500, 501, 502]);
    assert_eq!(u16_at(&p, 12), 24 + 4224);
}

#[test]
fn header_holds_every_page_of_its_capacity() {
    let p = header(1024);
    let hdr = WbufHeader::read(&p).unwrap();
    assert!(hdr.is_full());
    assert!(hdr.blocks(&p).eq(500..1524));
    assert_eq!(p[HDR + 24 + 4096..], [0u8; 8192 - HDR - 24 - 4096]);
}

#[test]
fn header_that_lists_too_many_pages_is_refused() {
    for (npages, vcap) in [(1025, 1024), (u32::MAX, 1024), (4, 1025)] {
        let mut p = header(4);
        put_u32_at(&mut p, HDR + 20, npages);
        put_u32_at(&mut p, HDR + 16, vcap);
        let err = WbufHeader::read(&p).unwrap_err().to_string();
        assert!(err.contains("at most 1024 fit"), "{err}");
    }
}

#[test]
fn header_relocation_moves_only_listed_pages() {
    let mut p = header(3);
    put_u32_at(&mut p, HDR + 24 + 12, 77);
    WbufHeader::read(&p).unwrap().relocate(&mut p, shift).unwrap();
    assert_eq!([24, 28, 32, 36].map(|o| u32_at(&p, HDR + o)), [100, 101, 102, 77]);

    put_u32_at(&mut p, HDR + 28, 3);
    assert!(WbufHeader::read(&p).unwrap().relocate(&mut p, shift).is_err());
}

#[test]
fn record_longer_than_its_inline_bytes_is_refused() {
    let find = |p: &PageBytes| find_page_rec_offset(p, GENERATION, 1);
    assert_eq!(find(&data_page(40, 40, 0, 0)).unwrap(), Some(REC));
    assert_eq!(find(&data_page(9000, 0, SIFT_TBL_REC_OVF, 600)).unwrap(), Some(REC));
    assert!(find(&data_page(41, 40, 0, 0)).is_err());
    assert!(find(&data_page(u32::MAX, 40, 0, 0)).is_err());
}

#[test]
fn data_page_relocation_moves_overflow_blocks() {
    let moved = |mut p: PageBytes, off: usize| relocate_data_page(&mut p, GENERATION, shift).map(|()| u32_at(&p, off));
    let aux = REC + 16;
    assert_eq!(moved(data_page(9000, 0, SIFT_TBL_REC_OVF, 600), aux).unwrap(), 200);
    assert_eq!(moved(data_page(40, 40, 0, 600), aux).unwrap(), 600);
    assert!(moved(data_page(9000, 0, SIFT_TBL_REC_OVF, 3), aux).is_err());

    let mut ovf = data_page(0, 0, 0, 0);
    put_u16_at(&mut ovf, DATA + 6, SIFT_TBL_PAGE_OVFDATA);
    assert_eq!(moved(ovf, DATA + 12).unwrap(), INVALID_BLOCK_NUMBER);
    put_u32_at(&mut ovf, DATA + 12, 700);
    assert_eq!(moved(ovf, DATA + 12).unwrap(), 300);

    let mut counts_too_many = data_page(40, 40, 0, 0);
    put_u16_at(&mut counts_too_many, DATA + 4, u16::MAX);
    assert!(moved(counts_too_many, aux).is_err());
}

#[test]
fn rows_show_their_tuple_or_their_overflow() {
    let inline = data_page(8, 8, 0, 0);
    let rec = page_rec(&inline, GENERATION, 1).unwrap().unwrap();
    assert_eq!((rec.off, rec.head.len, rec.is_dead(), rec.tuple()), (1, 8, false, Ok(&[0u8; 8][..])));
    assert_eq!(page_recs(&inline, GENERATION).count(), 1);

    let chained = data_page(20_000, 0, SIFT_TBL_REC_OVF, 700);
    assert_eq!(page_rec(&chained, GENERATION, 1).unwrap().unwrap().tuple(), Err(700));
}

#[test]
fn a_misplaced_row_is_corruption() {
    let mut page = data_page(8, 8, 0, 0);
    let slot = u16_at(&page, DATA + 16);
    put_u16_at(&mut page, DATA + 16, slot + 1);
    assert!(
        matches!(page_rec(&page, GENERATION, 1), Err(e) if matches!(e.kind(), SiftErrorKind::CorruptOtherData { .. }))
    );
}

#[test]
fn row_edits_touch_one_field() {
    let mut page = data_page(8, 8, 0, 0);
    let before = page;
    assert!(edit_page_rec(&mut page, GENERATION, 1, |rec| Ok(Some(RecEdit::Flags(rec.flags | 1)))).unwrap());
    assert!(page_rec(&page, GENERATION, 1).unwrap().unwrap().is_dead());
    assert!(edit_page_rec(&mut page, GENERATION, 1, |_| Ok(Some(RecEdit::Flags(0)))).unwrap());
    assert_eq!(page, before);
    assert!(edit_page_rec(&mut page, GENERATION, 1, |_| Ok(Some(RecEdit::Xmin(2)))).unwrap());
    assert_eq!(page_rec(&page, GENERATION, 1).unwrap().unwrap().head.xmin, 2);
    assert!(!edit_page_rec(&mut page, GENERATION, 1, |_| Ok(None)).unwrap());
    assert!(!edit_page_rec(&mut page, GENERATION, 5, |_| Ok(Some(RecEdit::Flags(1)))).unwrap());
}
