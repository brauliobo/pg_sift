use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_f1_store::scan_cache::{HeapBlocks, UnitMasks};

#[test]
fn reset_clears_cuts_and_padding_when_the_scan_size_changes() {
    let mut masks = UnitMasks::default();
    for units in (0..=1025).rev().chain(0..=1025) {
        masks.reset(units);
        assert_eq!(masks.keep.len(), sift_abi::bits::mask_words(units as usize));
        assert_eq!(masks.keep.len(), masks.setcut.len());
        assert!(masks.setcut.iter().all(|&word| word == 0));
        for i in 0..masks.keep.len() * 64 {
            assert_eq!(sift_abi::bits::bit_test(&masks.keep, i), i < units as usize);
        }
        masks.setcut.fill(u64::MAX);
    }
}

#[test]
fn heap_results_survive_growth_and_expire_on_a_new_generation() {
    let mut blocks = HeapBlocks::default();
    for blk in 0..2048 {
        assert_eq!(blocks.slot(1, blk), None);
        let slot = blocks.slot(1, blk).unwrap();
        blocks.entry(slot).any = Some(blk % 3 == 0);
        blocks.entry(slot).gone = Some((true, [u64::from(blk); SIFT_OFFMASK_WORDS]));
    }
    for blk in (0..2048).rev() {
        let slot = blocks.slot(1, blk).unwrap();
        assert_eq!(blocks.entry(slot).any, Some(blk % 3 == 0));
        assert_eq!(blocks.entry(slot).gone, Some((true, [u64::from(blk); SIFT_OFFMASK_WORDS])));
    }
    assert_eq!(blocks.slot(2, 1), None);
    let slot = blocks.slot(2, 1).unwrap();
    assert_eq!(blocks.entry(slot).any, None);
    assert_eq!(blocks.entry(slot).gone, None);
    assert_eq!(blocks.slot(2, 1 << 24), None);
    assert_eq!(blocks.slot(2, 1 << 24), None);
}
