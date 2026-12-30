use sift_vec::rows::{RowWindow, count_rows, retain_range, retain_rows, rows_end};

fn mix(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
    *seed ^ (*seed >> 29)
}

fn marked(rows: &[u64]) -> Vec<usize> {
    (0..rows.len() * 64).filter(|r| rows[r / 64] >> (r % 64) & 1 != 0).collect()
}

#[test]
fn a_window_keeps_the_leading_rows_of_its_side() {
    let mut seed = 7;
    for round in 0..4000u64 {
        let mut rows: Vec<u64> = (0..3).map(|_| mix(&mut seed) & mix(&mut seed)).collect();
        rows[(round % 3) as usize] = [0, u64::MAX, rows[0]][(round / 3 % 3) as usize];
        let lo = (mix(&mut seed) % 193) as u16;
        let hi = lo + (mix(&mut seed) % u64::from(193 - lo)) as u16;
        let window = RowWindow { lo, hi, keep: (mix(&mut seed) % 40) as u16, forward: round % 2 == 0 };
        let mut want: Vec<usize> =
            marked(&rows).into_iter().filter(|r| (usize::from(lo)..usize::from(hi)).contains(r)).collect();
        let mut end = if window.forward { hi } else { lo };
        let keep = usize::from(window.keep);
        if keep != 0 && want.len() > keep {
            if window.forward {
                want.truncate(keep);
                end = want[keep - 1] as u16 + 1;
            } else {
                want.drain(..want.len() - keep);
                end = want[0] as u16;
            }
        }
        let cut = window.narrow(&mut rows);
        assert_eq!((marked(&rows), cut.rows as usize, cut.end), (want.clone(), want.len(), end), "{window:?}");
    }
}

#[test]
fn row_masks_count_and_end_at_their_last_row() {
    for (rows, count, end) in [
        (vec![], 0, 0),
        (vec![0, 0], 0, 0),
        (vec![0b1010_0001, 0], 3, 8),
        (vec![1, 1 << 63], 2, 128),
        (vec![u64::MAX, 1], 65, 65),
    ] {
        assert_eq!((count_rows(&rows), rows_end(&rows)), (count, end));
    }
    let mut rows = [u64::MAX; 2];
    assert_eq!(retain_range(&mut rows, 60..70), 10);
    retain_rows(&mut rows, |r| r % 3 == 0);
    assert_eq!(marked(&rows), [60, 63, 66, 69]);
}
