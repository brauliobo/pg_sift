use sift_f1_col::engine::row_bits::{
    bit, codes_from_bits, first_rows, fold_mask, keep_codes, keep_tags, nulls_from_valid, page_masks, undecided_rows,
    valid_from_nulls,
};

fn rows(words: &[u64]) -> Vec<usize> {
    (0..words.len() * 64).filter(|&row| bit(words, row)).collect()
}
fn bits(set: &[usize]) -> Vec<u64> {
    let mut words = vec![0u64; set.iter().max().map_or(1, |last| last / 64 + 1)];
    set.iter().for_each(|&row| words[row / 64] |= 1 << (row % 64));
    words
}

#[test]
fn first_rows_stops_at_the_last_row() {
    for n in [0, 1, 63, 64, 65, 2047, 2048] {
        assert_eq!(rows(&first_rows(n)), (0..n).collect::<Vec<_>>(), "{n} rows");
    }
}

#[test]
fn keep_tags_asks_only_for_selected_rows() {
    let mut mask = bits(&[1, 3, 64]);
    let tags: Vec<u64> = (0..65).collect();
    let mut asked = Vec::new();
    let left = keep_tags(&mut mask, &tags, |tag| {
        asked.push(tag);
        tag == 3
    });
    assert_eq!((left, asked, rows(&mask)), (true, vec![1, 3, 64], vec![3]));
    assert!(!keep_tags(&mut mask, &tags, |_| false));
}

#[test]
fn a_stored_test_leaves_only_what_it_does_not_know() {
    let (given, passed, overflow) = (bits(&[0, 1, 2, 69]), [1u64, 0], bits(&[2, 3, 69]));
    let given = [given[0], given[1]];
    assert_eq!(undecided_rows(70, &given, &passed, &overflow, true, false), [2, 69]);
    assert_eq!(undecided_rows(70, &given, &passed, &[], true, false), []);
    assert_eq!(undecided_rows(70, &given, &passed, &[], true, true), [1, 2, 69]);
    assert_eq!(undecided_rows(70, &given, &passed, &overflow, false, false), [1, 2, 69]);
}

#[test]
fn codes_that_pass_are_those_set_or_the_others() {
    let mut pass = [false; 4];
    codes_from_bits(&[0b0101], false, &mut pass);
    assert_eq!(pass, [true, false, true, false]);
    codes_from_bits(&[0b0101], true, &mut pass);
    assert_eq!(pass, [false, true, false, true]);
}

#[test]
fn a_row_stays_when_its_text_passes_or_is_not_known() {
    let (codes, nulls, pass) = ([0, 1, 0, 9], [0, 0, 1, 0], [true, false]);
    let mut selected = [0b1111u64];
    assert!(keep_codes(&mut selected, &[0b1000], &nulls, &codes, &pass));
    assert_eq!(rows(&selected), [0, 3]);
    let mut selected = [0b0110u64];
    assert!(!keep_codes(&mut selected, &[], &nulls, &codes[..3], &pass));
    assert_eq!(selected, [0]);
}

#[test]
fn nulls_and_valid_bits_are_opposites() {
    let isnull: Vec<bool> = (0..70).map(|row| row % 3 == 0).collect();
    let (mut valid, mut back) = ([u64::MAX; 2], vec![false; 70]);
    valid_from_nulls(&isnull, &mut valid);
    nulls_from_valid(&valid, &mut back);
    assert_eq!(back, isnull);
    assert_eq!(valid[1] >> 6, 0, "no bit past the last row");
}

#[test]
fn a_fold_takes_live_rows_and_doubtful_ones_that_hold() {
    let total = 2048 + 70;
    let mut live = vec![0u64; total / 64 + 1];
    let mut maybe = live.clone();
    for row in [0, 2048, 2048 + 69] {
        live[row / 64] |= 1 << (row % 64);
    }
    for row in [1, 2048 + 1, 2048 + 2] {
        maybe[row / 64] |= 1 << (row % 64);
    }
    let tags: Vec<u64> = (0..total as u64).collect();
    assert_eq!(rows(&fold_mask(2048, 70, &live, None)), [0, 69]);
    let mut holds = |tag| tag == 2048 + 2;
    assert_eq!(rows(&fold_mask(2048, 70, &live, Some((&maybe, &tags, &mut holds)))), [0, 2, 69]);
}

#[test]
fn every_page_gets_the_bits_of_its_offsets() {
    let pages: Vec<_> = page_masks(&[(4, 1), (4, 65), (7, 2), (7, 999)], 2).collect();
    assert_eq!(pages, [(4, vec![1, 1]), (7, vec![2, 0])]);
}
