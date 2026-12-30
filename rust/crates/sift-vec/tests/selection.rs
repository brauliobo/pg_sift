use sift_vec::{Selection, VEC_LEN};

fn check(selection: &mut Selection, expected: &[usize]) {
    assert_eq!(selection.active(), expected.len());
    assert_eq!(selection.is_all(), expected.len() == selection.rows());
    assert_eq!(selection.iter().collect::<Vec<_>>(), expected);
    assert_eq!(selection.list().iter().map(|&row| usize::from(row)).collect::<Vec<_>>(), expected);
    assert_eq!(selection.iter().collect::<Vec<_>>(), expected, "after the list was made");
}

#[test]
fn list_mask_and_count_always_agree() {
    for rows in [0, 1, 63, 64, 65, 700, VEC_LEN - 1, VEC_LEN] {
        let mut selection = Selection::all(rows);
        check(&mut selection, &(0..rows).collect::<Vec<_>>());
        selection.edit(|words| words.iter_mut().for_each(|word| *word &= 0x9249_2492_4924_9249));
        let kept = (0..rows).filter(|row| 0x9249_2492_4924_9249u64 >> (row % 64) & 1 != 0).collect::<Vec<_>>();
        check(&mut selection, &kept);
        selection.intersect(&[u64::MAX]);
        check(&mut selection, &kept.iter().copied().filter(|&row| row < 64).collect::<Vec<_>>());
    }
}

#[test]
fn rows_past_the_slice_are_never_selected() {
    let mut selection = Selection::all(VEC_LEN);
    selection.reset(70);
    selection.edit(|words| words.fill(u64::MAX));
    check(&mut selection, &(0..70).collect::<Vec<_>>());
    assert_eq!(selection.mask(), [u64::MAX, 0b11_1111]);
    assert_eq!(Selection::all(VEC_LEN + 5).rows(), VEC_LEN);
}
