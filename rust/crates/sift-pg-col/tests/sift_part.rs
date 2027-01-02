#![cfg(feature = "host-pg")]

use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{CSecDirEntry, CSiftPart, CSiftPartParts};

#[test]
fn valid_part_exposes_safe_slices() {
    let mut secdir = [CSecDirEntry { tag: 0x0201, flags: 0, off: 0, len: 64, crc32c: 0 }];
    let mut extents = [CSiftExtent { start: 10, nblocks: 4 }, CSiftExtent { start: 20, nblocks: 2 }];
    let mut pagestart = [0u64, 4u64];
    let mut extlist = [3u32, 7u32];
    let mut inline = [1u8, 2, 3, 4];

    let mut parts: CSiftPartParts = FromZeros::new_zeroed();
    parts.hdr.nsec = 1;
    parts.hdr.total_extents = 2;
    parts.secdir = secdir.as_mut_ptr();
    parts.extents = extents.as_mut_ptr();
    parts.pagestart = pagestart.as_mut_ptr();
    parts.extlist_pages = extlist.as_mut_ptr();
    parts.nextlist_pages = 2;
    parts.inline_payload = inline.as_mut_ptr().cast();
    parts.inline_len = 4;

    // SAFETY: all backing arrays outlive `part` and match their header/field counts.
    let part = unsafe { CSiftPart::from_parts(parts).unwrap() };
    assert_eq!(part.secdir().len(), 1);
    assert_eq!(part.secdir()[0].tag, 0x0201);
    assert_eq!(part.extents().len(), 2);
    assert_eq!(part.extents()[1].start, 20);
    assert_eq!(part.pagestart(), &[0u64, 4]);
    assert_eq!(part.extlist_pages(), &[3u32, 7]);
    assert_eq!(part.inline_payload(), Some(&[1u8, 2, 3, 4][..]));
}

#[test]
fn constructor_refuses_part_with_wrong_lengths_or_alignment() {
    let mut words = [0u64; 4];
    let base = words.as_mut_ptr().cast::<u8>();

    // Negative `nextlist_pages` from C is refused by the constructor.
    let mut p: CSiftPartParts = FromZeros::new_zeroed();
    p.nextlist_pages = -1;
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());

    // Positive `nextlist_pages` with null or misaligned `extlist_pages` is refused.
    let mut p: CSiftPartParts = FromZeros::new_zeroed();
    p.nextlist_pages = 2;
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());
    p.extlist_pages = base.wrapping_add(1).cast();
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());

    // Non-zero `total_extents` with null/misaligned `extents` or misaligned `pagestart` is refused.
    let mut extents = [CSiftExtent { start: 1, nblocks: 1 }];
    let mut p: CSiftPartParts = FromZeros::new_zeroed();
    p.hdr.total_extents = 1;
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());
    p.extents = base.wrapping_add(1).cast();
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());
    p.extents = extents.as_mut_ptr();
    p.pagestart = base.wrapping_add(1).cast();
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());

    // Non-zero `nsec` with null/misaligned `secdir` is refused.
    let mut p: CSiftPartParts = FromZeros::new_zeroed();
    p.hdr.nsec = 1;
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());
    p.secdir = base.wrapping_add(1).cast();
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());

    // Non-zero `inline_len` with null `inline_payload` is refused.
    let mut p: CSiftPartParts = FromZeros::new_zeroed();
    p.inline_len = 8;
    p.inline_payload = ptr::null_mut();
    assert!(unsafe { CSiftPart::from_parts(p) }.is_err());
}

#[test]
fn pin_checks_directory_length_before_exposing_granules() {
    use sift_pg_col::host::types::{CGranuleDesc, CSiftF2PartPin};

    let mut parts: CSiftPartParts = FromZeros::new_zeroed();
    parts.hdr.ngranules = 2;
    // SAFETY: all variable-length part sections are empty.
    let mut part = unsafe { CSiftPart::from_parts(parts).unwrap() };
    let directory = [3, 17].map(|nrows| CGranuleDesc { nrows, ..Default::default() });
    let mut pin: CSiftF2PartPin = FromZeros::new_zeroed();
    assert!(pin.header().is_none());
    assert!(pin.granules().is_empty());
    assert!(pin.exceptions().is_none());
    assert!(pin.range_zones().is_none());
    // SAFETY: the directory and part outlive the pin and remain unchanged.
    unsafe {
        assert!(pin.set_part(&mut part, &directory[..1]).is_err());
        assert!(pin.header().is_none());
        pin.set_part(&mut part, &directory).unwrap();
        pin.set_exceptions(&[]);
        pin.set_range_zones(&[]);
    }
    assert_eq!(pin.granules().len(), 2);
    assert_eq!(pin.granules()[1].nrows, 17);
    assert!(pin.exceptions().unwrap().is_empty());
    assert!(pin.range_zones().unwrap().is_empty());
}

#[test]
fn kll_section_has_all_cols_propagates_corrupt_section_error() {
    use sift_pg_col::f2::kll::kll_section_has_all_cols;
    // Truncated / bogus bytes must return Err(CorruptData), not Ok(false).
    assert!(kll_section_has_all_cols(b"not a valid kll section", &[0]).is_err());
}
