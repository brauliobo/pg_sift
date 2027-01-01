use sift_f2_cube::wire::WireCur;

#[test]
fn widest_varint_requires_all_bytes_and_only_two_final_bits() {
    let mut bytes = [0xff; 19];
    bytes[18] = 3;
    for end in 0..bytes.len() {
        let mut reader = WireCur::new(&bytes[..end]);
        reader.get_var128();
        assert!(reader.is_bad());
    }
    let mut reader = WireCur::new(&bytes);
    assert_eq!(reader.get_var128(), u128::MAX);
    assert!(reader.at_end() && !reader.is_bad());
    for last in [4, 127, 128] {
        bytes[18] = last;
        let mut reader = WireCur::new(&bytes);
        reader.get_var128();
        assert!(reader.is_bad());
    }
}

#[test]
fn dimension_vectors_match_scalar_varints() {
    use sift_f2_cube::wire_codec::{DimWrite, put_var};

    let values = [0, 1, 127, 128, 16383, 16384, u64::MAX];
    let mut out = vec![42];
    let mut expected = out.clone();
    for n in 0..=values.len() {
        out.put_vars(values.len(), |w| {
            for &v in &values[..n] {
                w.put(v);
            }
        });
        for &v in &values[..n] {
            put_var(&mut expected, v);
        }
        assert_eq!(out, expected);
    }
}

#[test]
fn extrema_flags_precede_counts_in_group_order() {
    use sift_f2_cube::wire_codec::DimWrite;

    let mut out = vec![42];
    out.put_dim_ext_counts([].into_iter());
    out.put_dim_ext_counts([[1, 1]].into_iter());
    let counts = [[1, 1], [2, 1], [1, 3], [4, 130], [1, 5]];
    out.put_dim_ext_counts(counts.into_iter());
    assert_eq!(out, [42, 0, 0b11100100, 2, 0, 1, 2, 128, 1, 3]);
}
