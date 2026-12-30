use sift_abi::varint::put_varint;
use sift_bm25::varint::{get_varint_u32, get_varint64_n};

#[test]
fn posting_values_respect_destination_width() {
    for value in [0, 1, 128, u32::MAX as u64, 1 << 32, u64::MAX] {
        let mut bytes = Vec::new();
        put_varint(&mut bytes, value);
        for end in 0..bytes.len() {
            assert_eq!(get_varint64_n(&bytes[..end]), None);
        }
        assert_eq!(get_varint64_n(&bytes), Some((value, bytes.len())));
        assert_eq!(
            get_varint_u32(&bytes),
            u32::try_from(value).ok().map(|v| (v, bytes.len()))
        );
    }
}

#[test]
fn overlong_posting_values_do_not_alias_zero() {
    for len in [6, 10] {
        let mut bytes = vec![0x80; len];
        bytes[len - 1] = if len == 10 { 2 } else { 0 };
        assert_eq!(get_varint_u32(&bytes), None);
    }
}
