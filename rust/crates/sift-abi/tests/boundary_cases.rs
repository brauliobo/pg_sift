use sift_abi::varint::*;

#[test]
fn zigzag_roundtrips_across_byte_boundaries() {
    for value in [i64::MIN, -65, -64, -1, 0, 1, 63, 64, i64::MAX] {
        let mut bytes = Vec::new();
        put_varint(&mut bytes, zigzag(value));
        for end in 0..bytes.len() {
            assert_eq!(get_varint_upto(&bytes[..end], 64), None);
        }
        let (encoded, used) = get_varint_upto(&bytes, 64).unwrap();
        assert_eq!((unzigzag(encoded), used), (value, bytes.len()));
    }
}

#[test]
fn overflowing_terminal_payload_is_rejected() {
    let mut bytes = [0xff; VARINT_MAX_BYTES];
    for last in [2, 3, 127] {
        bytes[9] = last;
        assert_eq!(get_varint_upto(&bytes, 64), None);
    }
}

#[test]
fn crc_is_independent_of_chunk_boundaries() {
    use sift_abi::hash::{crc32c, crc32c_extend};
    let bytes: Vec<u8> = (0..=255).collect();
    for split in 0..=bytes.len() {
        let (first, second) = bytes.split_at(split);
        assert_eq!(crc32c_extend(crc32c(first), second), crc32c(&bytes));
    }
}

#[test]
fn float_order_keys_match_comparisons_for_special_values() {
    use sift_abi::float::{f8_order, f64_order_i64};
    let values = [
        -f64::NAN,
        f64::NEG_INFINITY,
        -0.0,
        0.0,
        f64::from_bits(1),
        f64::INFINITY,
        f64::NAN,
    ];
    for a in values {
        for b in values {
            assert_eq!(f64_order_i64(a).cmp(&f64_order_i64(b)), f8_order(a, b));
        }
    }
}

#[test]
fn unaligned_words_require_eight_available_bytes() {
    use sift_abi::bytes::{put_u64_at, try_u64_at};
    let mut bytes = [0; 9];
    let value = 0x1234_5678_9abc_def0;
    put_u64_at(&mut bytes, 1, value);
    assert_eq!(try_u64_at(&bytes, 1), Some(value));
    for off in [2, 9, usize::MAX] {
        assert_eq!(try_u64_at(&bytes, off), None);
    }
}
