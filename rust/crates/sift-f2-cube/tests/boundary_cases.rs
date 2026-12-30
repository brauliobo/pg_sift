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
