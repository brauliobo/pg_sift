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
        assert_eq!(get_varint_u32(&bytes), u32::try_from(value).ok().map(|v| (v, bytes.len())));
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

#[test]
fn field_lengths_end_at_the_last_present_slot() {
    use sift_bm25::walk_driver::field_dl_block;
    let mut offsets = [0; 32];
    let mut lengths = [0; 32];
    offsets[31] = 4096;
    for len in 1..=sift_bm25::abi_consts::SIFT_MAX_OFFSET as u16 {
        lengths[31] = len;
        let mut values = vec![0; 4096 + usize::from(len)];
        values[4096] = 7;
        let rows = field_dl_block::<16>(&values, &offsets, &lengths, &[1 << 31], 1, u32::MAX);
        assert_eq!(rows[15], Some(&values[4096..]));
        assert!(rows[..15].iter().all(Option::is_none));
        let skipped = field_dl_block::<16>(&values, &offsets, &lengths, &[1 << 31], 1, 0);
        assert!(skipped.iter().all(Option::is_none));
    }
}
