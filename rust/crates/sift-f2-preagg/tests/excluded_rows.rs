use sift_f2_preagg::delta_rows::{PREAGG_DEAD_MAX, excluded_cap, mask_rows, merge_excluded};

#[test]
fn cap_is_a_share_of_the_granule_with_a_ceiling() {
    assert_eq!(excluded_cap(100), 15);
    assert_eq!(excluded_cap(u32::MAX), PREAGG_DEAD_MAX);
}

#[test]
fn union_is_ascending_without_duplicates() {
    let mut out = [0u16; 8];
    let n = merge_excluded(&[1, 3, 5], &[2, 3], 100, &mut out).unwrap();
    assert_eq!(out[..n], [1, 2, 3, 5]);
    assert_eq!(merge_excluded(&[1, 2], &[3], 14, &mut out), None);
}

#[test]
fn listed_rows_set_their_bits() {
    let mut dead = [0u64; 2];
    mask_rows(&[0, 65, 500], &mut dead);
    assert_eq!(dead, [1, 2]);
}
