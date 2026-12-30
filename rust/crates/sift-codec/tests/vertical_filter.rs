use sift_codec::kernels::{
    cc_words, filter_vertical_rows, pack32, unpack_range32_bytes, unpack32_bytes_u32,
};

#[test]
fn packed_filters_match_scalar_for_every_width_and_tail() {
    for width in 0..=32 {
        let mask = ((1u64 << width) - 1) as u32;
        for rows in 1..=33 {
            let n = rows * 32;
            let values: Vec<_> = (0..n)
                .map(|i: u32| i.wrapping_mul(0x9e37_79b9) & mask)
                .collect();
            let mut words = vec![0; cc_words(n, width)];
            pack32(&values, width, rows, &mut words);
            let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
            let mut decoded = vec![0; n as usize - 1];
            unpack32_bytes_u32(&bytes, width, 0, &mut decoded);
            assert_eq!(decoded, values[..decoded.len()]);
            let mut expected = vec![0; rows.div_ceil(2) as usize];
            let mut actual = vec![u64::MAX; expected.len()];
            let set = [0, mask / 3, mask];
            for (i, v) in values.iter().enumerate() {
                expected[i / 64] |= u64::from(set.contains(v)) << (i % 64);
            }
            filter_vertical_rows(&bytes, width, rows, &mut actual, |v| set.contains(&v));
            assert_eq!(actual, expected);
            expected.fill(0);
            for (i, v) in values.iter().enumerate() {
                expected[i / 64] |= u64::from(v.wrapping_sub(mask / 4) <= mask / 2) << (i % 64);
            }
            unpack_range32_bytes(&bytes, width, rows, mask / 4, mask / 2, &mut actual);
            assert_eq!(actual, expected);
        }
    }
}
