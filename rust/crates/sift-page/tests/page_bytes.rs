//! Pages written before the header and checksum code had one implementation.

use sift_page::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageType, page_init, page_layout_ok, page_seal,
    page_set_used, page_sum_ok, page_used,
};
use sift_simd::agg::crc32c;

/// Page type, generation, partition, bytes used, checksum stored in the page, checksum of the whole page.
const WRITTEN: [(SiftPageType, u64, u32, usize, [u8; 4], u32); 5] = [
    (SiftPageType::Data, 7, 0, 12, [0, 0, 0, 0], 2951077418),
    (SiftPageType::PartDir, 1 << 40, 9, 13, [168, 98, 184, 222], 461644695),
    (SiftPageType::ColDelta, u64::MAX, u32::MAX, 64, [148, 251, 186, 185], 2885517885),
    (SiftPageType::L0Slab, 3, 1, 4093, [95, 202, 146, 194], 1047609349),
    (SiftPageType::Delvec, 11, 2, 8152, [200, 137, 125, 63], 3474257369),
];

fn unsealed(kind: SiftPageType, generation: u64, part: u32, used: usize) -> [u8; BLCKSZ] {
    let mut page = [0xAA; BLCKSZ];
    page_init(&mut page, kind as u16, generation, part);
    let mut state = (used as u32).wrapping_mul(2654435761) | 1;
    for byte in &mut page[SIFT_PAGE_DATA_OFFSET..][..used] {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8;
    }
    page_set_used(&mut page, used);
    page
}

#[test]
fn header_and_checksum_bytes_stay_as_written() {
    for (kind, generation, part, used, sum, whole) in WRITTEN {
        let mut page = unsealed(kind, generation, part, used);
        let mut checked = page;
        page_seal(&mut page);
        PageWriter::from_existing(&mut checked).unwrap().seal().unwrap();
        assert_eq!(page, checked);
        assert_eq!((&page[32..36], crc32c(&page)), (&sum[..], whole), "{kind:?}");
        assert!(page_sum_ok(&page));
        let reader = PageReader::open(&page).unwrap();
        reader.check_header(kind, generation, part).unwrap();
        assert_eq!((reader.payload().len(), page_used(&page)), (used, used));
        page[SIFT_PAGE_DATA_OFFSET + used - 1] ^= 1;
        assert!(!page_sum_ok(&page), "a changed byte of the payload, or of the checksum itself, is seen");
    }
}

#[test]
fn damaged_headers_are_refused_and_never_panic() {
    let good = unsealed(SiftPageType::Data, 1, 0, 100);
    for (field, value) in [(12, 0u16), (12, 23), (12, 8177), (12, u16::MAX), (14, 100), (14, 8100), (16, 8192), (16, 0)]
    {
        let mut page = good;
        page[field..field + 2].copy_from_slice(&value.to_le_bytes());
        let before = page;
        assert!(!page_layout_ok(&page), "field {field} value {value}");
        page_seal(&mut page);
        assert_eq!(page, before);
        assert!(
            !page_sum_ok(&page) && PageReader::open(&page).is_err() && PageWriter::from_existing(&mut page).is_err()
        );
        let _ = page_used(&page);
    }
    assert_eq!(page_used(&[]), 0);
    let mut short = unsealed(SiftPageType::Data, 1, 0, 11);
    assert!(PageWriter::from_existing(&mut short).unwrap().seal().is_err() && !page_sum_ok(&short));
}
