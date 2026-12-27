#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_f2_wire::caps::*;
use sift_f2_wire::daymask::*;
use sift_f2_wire::epoch_wire::*;
use sift_f2_wire::key_marks::*;
use sift_f2_wire::meas_mask::*;
use sift_f2_wire::page::*;
use sift_f2_wire::synopses::*;
use sift_f2_wire::tags::*;

#[test]
fn retired_enums_and_page_slice_bounds_rejected() {
    // Retired AM kind 4 and page type 44
    assert_eq!(SiftAmKind::from_u16(4), None);
    assert!(SiftAmKind::Proj.is_derived());
    assert!(SiftAmKind::Preagg.is_derived());
    assert!(SiftAmKind::Scope.is_derived());
    assert!(!SiftAmKind::Col.is_derived());
    assert!(!SiftAmKind::Table.is_derived());

    assert_eq!(SiftPageType::from_u16(44), None);
    assert_eq!(SiftPageType::from_u16(49), Some(SiftPageType::PartTail));
    assert_eq!(SiftPageType::from_u16(50), Some(SiftPageType::DerivedLink));
    assert_eq!(SiftPageType::from_u16(51), Some(SiftPageType::PackOwners));

    // PageReader::open_slice rejects non-8192 buffers
    assert_eq!(
        PageReader::open_slice(&[0u8; 4096]).unwrap_err().status(),
        SiftStatus::ErrCorruptIndex
    );

    // Payload paging math matches `SIFT_PAYLOAD_*`
    assert_eq!(payload_pages(0), 0);
    assert_eq!(payload_pages(1), 1);
    assert_eq!(payload_pages(SIFT_PAGE_PAYLOAD as u64), 1);
    assert_eq!(payload_pages(SIFT_PAGE_PAYLOAD as u64 + 1), 2);
    assert_eq!(payload_page(SIFT_PAGE_PAYLOAD as u64), 1);
    assert_eq!(payload_off(SIFT_PAGE_PAYLOAD as u64), 0);
    assert_eq!(payload_bytes(3), 3 * SIFT_PAGE_PAYLOAD as u64);
}

#[test]
fn daymask_corrupt_sparse_and_bitset_variants_rejected() {
    // Build a valid sparse granule (span 100, 2 distinct days: offsets 0 and 100)
    let mut b = DaymaskBuilder::new(0, false);
    b.add_granule(&[Some(10), Some(110)]);
    let blob = b.finish().unwrap();
    let dm = Daymask::verify(&blob, 1).unwrap();
    assert_eq!(dm.granule(0).unwrap().mode, SiftDaymaskMode::Sparse as u8);

    // Corrupt sparse: out-of-order offsets (swap 0 and 100 -> [100, 0])
    let mut bad_order = blob.clone();
    let p0 = SiftDaymaskHdr::WIRE_SIZE + SiftDaymaskGran::WIRE_SIZE;
    bad_order[p0..p0 + 2].copy_from_slice(&100u16.to_le_bytes());
    bad_order[p0 + 2..p0 + 4].copy_from_slice(&0u16.to_le_bytes());
    assert!(Daymask::verify(&bad_order, 1).is_err());

    // Corrupt sparse: offset > span
    let mut bad_off = blob.clone();
    bad_off[p0 + 2..p0 + 4].copy_from_slice(&101u16.to_le_bytes());
    assert!(Daymask::verify(&bad_off, 1).is_err());

    // Corrupt bitset: wrong word count
    let mut bb = DaymaskBuilder::new(0, false);
    let days: Vec<Option<i64>> = (0..40).map(|i| Some(i * 3)).collect();
    bb.add_granule(&days);
    let bblob = bb.finish().unwrap();
    assert_eq!(
        Daymask::verify(&bblob, 1).unwrap().granule(0).unwrap().mode,
        SiftDaymaskMode::Bitset as u8
    );
    let mut bad_words = bblob;
    bad_words[SiftDaymaskHdr::WIRE_SIZE + 7] = 1; // count != need (2)
    assert!(Daymask::verify(&bad_words, 1).is_err());
}
