use sift_f2_wire::{
    epoch_wire::derived_root::GranuleDirPageHdr,
    le::{decode_vec, encode_slice},
    meas_mask::get_varint,
};

#[test]
fn wire_counts_must_fit_the_remaining_input() {
    let header = GranuleDirPageHdr {
        ordinal: u32::MAX,
        ..Default::default()
    };
    let mut bytes = [0; 65];
    let mut pos = 1;
    encode_slice(&[header], &mut bytes, &mut pos).unwrap();
    assert_eq!(pos, bytes.len());
    for count in [0, 1] {
        let mut pos = 1;
        assert_eq!(
            decode_vec::<GranuleDirPageHdr>(&bytes, &mut pos, count).unwrap(),
            vec![header; count]
        );
        assert_eq!(pos, 1 + count * 64);
    }
    for count in [2, usize::MAX] {
        let mut offset = 1;
        assert!(decode_vec::<GranuleDirPageHdr>(&bytes, &mut offset, count).is_err());
    }
}

#[test]
fn oversized_measure_varints_are_corrupt() {
    let mut bytes = [0x80; 10];
    bytes[9] = 2;
    assert!(get_varint(&bytes).is_err());
}
