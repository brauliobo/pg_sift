use sift_pg_f1::core::enc::selected_indices;
#[test]
fn one_row_in_last_word_group() {
    let mut bits = [0u64; 16];
    bits[15] = 1 << 63;
    let mut out = [u32::MAX; 17];
    assert_eq!(selected_indices(&bits, &mut out[..1]), &[1023]);
    assert_eq!(out[1..], [u32::MAX; 16]);
}

#[test]
fn selected_indices_return_only_written_rows() {
    let mut bits = [0u64; 16];
    let mut out = [0; 1024];
    for n in 0..=1024 {
        let rows = selected_indices(&bits, &mut out);
        assert_eq!(rows.len(), n);
        assert!(rows.iter().copied().eq((1024 - n as u32)..1024));
        if n < 1024 {
            bits[15 - n / 64] |= 1 << (63 - n % 64);
        }
    }
}
