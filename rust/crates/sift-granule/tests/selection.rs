use sift_granule::selection::Validity;

#[test]
fn ranks_follow_the_cursor_across_partial_words_and_backwards() {
    let bits = [
        0x95, 0, 0, 0, 0, 0, 0, 0x80, 0x81, 0, 0, 0, 0, 0, 0, 0x40, 0x05,
    ];
    let mut word = 0;
    let mut rank = 0;
    let validity = Validity::Bitmap(&bits);
    for row in (0..=131).chain((0..=131).rev()) {
        let expected = (0..row)
            .filter(|&i| bits[i / 8] & (1 << (i % 8)) != 0)
            .count();
        assert_eq!(
            validity.rank(&mut word, &mut rank, row as i32),
            expected as i32
        );
    }
}

#[test]
fn point_reads_match_expanded_columns_for_every_byte_mask() {
    for mask in 0..=u8::MAX {
        for validity in [Validity::Bitmap(&[mask]), Validity::All, Validity::None] {
            let mut column = [1, 2, 3, 4, 5, 6, 7, 8];
            let mut nulls = [false; 8];
            let count = (0..8).filter(|&i| validity.contains(i)).count();
            validity.expand_column(count, &mut column, &mut nulls);
            let mut value = 0;
            for i in 0..8 {
                assert_eq!(nulls[i], !validity.contains(i));
                value += i32::from(!nulls[i]);
                assert_eq!(column[i], if nulls[i] { 0 } else { value });
            }
            for rows in [&[7, 0, 1, 7, 3, 2][..], &[0], &[7], &[]] {
                let mut out = vec![-1; rows.len()];
                let mut flags = vec![false; rows.len()];
                let result = validity.decode_points(rows, &mut out, &mut flags, |idx, dst| {
                    for (&rank, val) in idx.iter().zip(dst) {
                        *val = rank as i32 + 1;
                    }
                    Ok::<_, ()>(())
                });
                assert_eq!(result, Ok(()));
                for (i, &r) in rows.iter().enumerate() {
                    assert_eq!(out[i], column[r as usize]);
                    assert_eq!(flags[i], nulls[r as usize]);
                }
            }
        }
    }
}
