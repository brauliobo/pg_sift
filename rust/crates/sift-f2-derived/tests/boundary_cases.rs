use sift_f2_derived::dir_codec::{range_count_dirty, range_has_dirty};

#[test]
fn dirty_ranges_agree_with_individual_granules() {
    let dirty = [0, 63, 64, 127];
    let words = [1 | 1 << 63; 2];
    for start in 0..=129 {
        for span in 0..=130 - start {
            let expected = dirty
                .iter()
                .filter(|g| (start..start + span).contains(*g))
                .count() as u32;
            assert_eq!(range_count_dirty(Some(&words), start, span), expected);
            assert_eq!(range_has_dirty(Some(&words), start, span), expected != 0);
        }
    }
    assert_eq!(range_count_dirty(None, 0, u32::MAX), u32::MAX);
    assert!(!range_has_dirty(None, 0, 0));
}
