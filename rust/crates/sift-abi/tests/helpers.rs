use std::cmp::Ordering;

use sift_abi::align::{align_up, align4, align8, align8_u32, align8_u64, pad8};
use sift_abi::bits::{RowMask, bit_clear, bit_set, bit_test, mask_words, popcount, words_for};
use sift_abi::bytes::{
    i16_at, i32_at, i64_at, put_i16_at, put_i32_at, put_i64_at, put_u16_at, put_u32_at, put_u64_at, read_u16_le,
    read_u32_le, read_u64_le, try_i16_at, try_i32_at, try_i64_at, try_u16_at, try_u32_at, try_u64_at, u16_at, u32_at,
    u64_at, word_at_le, write_u16_le, write_u32_le, write_u64_le,
};
use sift_abi::calendar::{
    DAYS_1970_TO_2000, civil_from_days, date_month, days_from_civil, floor_div, month_first_day, timestamp_month,
};
use sift_abi::float::{f8_cmp, f8_order, f64_order_i64, kahan_add};
use sift_abi::hash::{du64_mix, du64_pair_hash, fmix32, fmix64, fold64, hash_combine64, splitmix64, splitmix64_mix};
use sift_abi::pg::{FROZEN_XID, USECS_PER_DAY};
use sift_abi::varint::{get_varint_upto, put_varint, unzigzag, varint_len, write_varint, zigzag};
use sift_abi::xid::{
    fxid_is_normal, fxid_older, mxid_precedes, xid_follows, xid_follows_or_equals, xid_precedes, xid_precedes_or_equals,
};

fn random(n: u64) -> impl Iterator<Item = u64> {
    (0..n).map(splitmix64).map(|x| x >> (x % 64))
}

#[test]
fn byte_ranges_match_wide_arithmetic() {
    let edges = [0, 1, u64::MAX - 1, u64::MAX];
    for off in edges {
        for len in edges {
            for total in edges {
                assert_eq!(
                    sift_abi::bytes::range_within(off, len, total),
                    u128::from(off) + u128::from(len) <= u128::from(total)
                );
            }
        }
    }
}

#[test]
fn hashes_match_c() {
    assert_eq!(fmix64(1), 0xb456_bcfc_34c2_cb2c);
    assert_eq!(fmix64(u64::MAX), 0x64b5_720b_4b82_5f21);
    assert_eq!(fold64(7, 11), 0x12eb_f0a4_cc37_e2e4);
    assert_eq!(splitmix64(0), 0xe220_a839_7b1d_cdaf);
    assert_eq!(splitmix64_mix(sift_abi::hash::SIFT_FIB64), splitmix64(0));
    assert_ne!(du64_mix(1), du64_mix(2));
    assert_ne!(du64_pair_hash(1, 0), du64_pair_hash(1, 1));
    assert_eq!(fmix32(0), 0);
    assert_eq!(fmix32(1), 0x514e_28b7);
    assert_ne!(hash_combine64(1, 2), hash_combine64(2, 1));
}

#[test]
fn alignment_rounds_up_to_the_next_multiple() {
    for n in 0..100usize {
        assert_eq!(align4(n), n.next_multiple_of(4));
        assert_eq!(align8(n), n.next_multiple_of(8));
        assert_eq!(align_up(n, 64), n.next_multiple_of(64));
        assert_eq!(align8_u32(n as u32) as usize, align8(n));
        assert_eq!(align8_u64(n as u64) as usize, align8(n));
        let mut out = vec![1u8; n];
        pad8(&mut out);
        assert_eq!(out.len(), align8(n));
        assert!(out[n..].iter().all(|&b| b == 0));
    }
}

#[test]
fn byte_fields_roundtrip_unaligned() {
    let mut b = [0u8; 16];
    macro_rules! roundtrip {
        ($($put:ident $get:ident $try_get:ident $v:expr;)*) => {
            $(
                $put(&mut b, 3, $v);
                assert_eq!($get(&b, 3), $v);
                assert_eq!($try_get(&b, 3), Some($v));
                assert_eq!($try_get(&b, b.len()), None);
                assert_eq!($try_get(&b, usize::MAX), None);
            )*
        };
    }
    roundtrip!(
        put_u16_at u16_at try_u16_at 0xBEEF;
        put_u32_at u32_at try_u32_at 0xDEAD_BEEF;
        put_u64_at u64_at try_u64_at 0x0123_4567_89AB_CDEF;
        put_i16_at i16_at try_i16_at -2;
        put_i32_at i32_at try_i32_at i32::MIN;
        put_i64_at i64_at try_i64_at -3;
    );

    write_u16_le(&mut b, 1, 0xCAFE);
    assert_eq!(read_u16_le(&b, 1), 0xCAFE);
    write_u32_le(&mut b, 2, 0x1122_3344);
    assert_eq!(read_u32_le(&b, 2), 0x1122_3344);
    write_u64_le(&mut b, 4, 0x5566_7788_99AA_BBCC);
    assert_eq!(read_u64_le(&b, 4), 0x5566_7788_99AA_BBCC);

    assert_eq!(word_at_le(&[]), 0);
    assert_eq!(word_at_le(&[0x12, 0x34, 0x56]), 0x0056_3412);
    assert_eq!(word_at_le(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), u64::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8]));
}

#[test]
fn varints_and_zigzag_roundtrip() {
    for x in random(2000).chain([0, 0x7F, 0x80, u64::MAX]) {
        let mut bytes = vec![42];
        put_varint(&mut bytes, x);
        assert_eq!(bytes[0], 42);
        let out = &bytes[1..];
        let mut expected = [0; 10];
        let n = write_varint(&mut expected, x);
        assert_eq!(out, &expected[..n]);
        assert_eq!(out.len(), varint_len(x));
        assert_eq!(get_varint_upto(out, 64), Some((x, out.len())));
        assert_eq!(get_varint_upto(&out[..out.len() - 1], 64), None);
        assert_eq!(unzigzag(zigzag(x as i64)), x as i64);
    }
    assert_eq!([zigzag(0), zigzag(-1), zigzag(1)], [0, 1, 2]);
    assert_eq!(get_varint_upto(&[0x80; 11], 64), None);
}

#[test]
fn special_xids_compare_plainly_and_normal_ones_modulo() {
    let cases = [
        (5, 9, true),
        (9, 5, false),
        (u32::MAX, 5, true),
        (5, u32::MAX, false),
        (FROZEN_XID, u32::MAX, true),
        (u32::MAX, FROZEN_XID, false),
    ];
    for (a, b, precedes) in cases {
        assert_eq!(xid_precedes(a, b), precedes, "{a} {b}");
        assert_eq!(xid_precedes_or_equals(a, b), precedes, "{a} {b}");
        assert_eq!(xid_follows(a, b), !precedes, "{a} {b}");
        assert_eq!(xid_follows_or_equals(a, b), !precedes, "{a} {b}");
    }
    assert!(xid_precedes_or_equals(7, 7) && xid_follows_or_equals(7, 7));
    assert!(!xid_precedes(7, 7) && !xid_follows(7, 7));
}

#[test]
fn multixact_ids_have_no_special_values() {
    assert!(mxid_precedes(1, 2) && mxid_precedes(u32::MAX, 1) && mxid_precedes(FROZEN_XID, 1 << 31));
    assert!(!mxid_precedes(2, 1) && !mxid_precedes(1, u32::MAX) && !mxid_precedes(7, 7));
}

#[test]
fn float_order_is_postgres_float8() {
    let ascending = [f64::NEG_INFINITY, -1.0, 0.0, 1.0, f64::INFINITY, f64::NAN];
    for (i, &a) in ascending.iter().enumerate() {
        for (j, &b) in ascending.iter().enumerate() {
            assert_eq!(f8_order(a, b), i.cmp(&j), "{a} {b}");
        }
    }
    assert_eq!(f8_order(-0.0, 0.0), Ordering::Equal);
    assert_eq!(f8_cmp(f64::NAN, -f64::NAN), 0);

    let ordered = [f64::NEG_INFINITY, -10.0, -0.0, 0.0, 1.5, f64::INFINITY, f64::NAN];
    assert_eq!(f64_order_i64(-0.0), f64_order_i64(0.0));
    for w in ordered.windows(2) {
        assert!(f64_order_i64(w[0]) <= f64_order_i64(w[1]));
    }
    assert!(f64_order_i64(f64::INFINITY) < f64_order_i64(f64::NAN));

    let (mut sum, mut comp) = (1.0e16f64, 0.0f64);
    kahan_add(&mut sum, &mut comp, 1.0);
    kahan_add(&mut sum, &mut comp, -1.0e16);
    assert_eq!(sum + comp, 1.0);
}

#[test]
fn month_ids_match_c() {
    let cases = [
        (0, 0, 0),
        (-1, -1, -31),
        (59, 1, 31),
        (60, 2, 60),
        (365, 11, 335),
        (366, 12, 366),
        (-36525, -1201, -36555),
        (9000, 295, 8979),
        (-730_120, -23989, -730_150),
    ];
    for (day, month, first) in cases {
        assert_eq!(date_month(day), month, "{day}");
        assert_eq!(month_first_day(month), first, "{day}");
    }
    assert_eq!(timestamp_month(-1), -1);
    assert_eq!(timestamp_month(31 * USECS_PER_DAY), 1);
}

#[test]
fn civil_dates_roundtrip_every_day_of_eight_centuries() {
    let mut prev = civil_from_days(-146_098);
    for days in -146_097..=146_097 {
        let (y, m, d) = civil_from_days(days);
        assert_eq!(days_from_civil(y, m, d), days);
        assert!((y, m, d) > prev);
        prev = (y, m, d);
    }
    assert_eq!(civil_from_days(DAYS_1970_TO_2000), (2000, 1, 1));
    assert_eq!([floor_div(7, -2), floor_div(-7, -2), floor_div(-6, 3)], [-4, 3, -2]);
}

#[test]
fn bitmaps_address_the_right_word() {
    let mut words = vec![0u64; words_for(130)];
    assert_eq!(words.len(), 3);
    for i in [0, 63, 64, 129] {
        bit_set(&mut words, i);
    }
    assert_eq!(popcount(&words), 4);
    bit_clear(&mut words, 64);
    assert!(bit_test(&words, 63) && !bit_test(&words, 64) && bit_test(&words, 129));
}

#[test]
fn older_full_xid_is_the_oldest_normal_one_in_any_order() {
    let ids: Vec<u64> = random(4000).map(|x| if x % 3 == 0 { x % 4 } else { x >> (x % 32) }).collect();
    for chunk in ids.chunks(5) {
        let folded = chunk.iter().copied().fold(0, fxid_older);
        let backwards = chunk.iter().rev().copied().fold(0, fxid_older);
        match chunk.iter().copied().filter(|&x| fxid_is_normal(x)).min() {
            Some(oldest) => assert_eq!((folded, backwards), (oldest, oldest), "{chunk:?}"),
            None => assert!(!fxid_is_normal(folded) && (folded != 0 || chunk.iter().all(|&x| x == 0)), "{chunk:?}"),
        }
    }
}

#[test]
fn a_row_mask_holds_whole_blocks_of_512_rows() {
    assert_eq!([0, 1, 512, 513].map(mask_words), [0, 8, 8, 16]);
    let mut words = [0u64; 16];
    assert!(RowMask::new(&mut words[..words_for(100)], 100).is_none());
    assert_eq!(RowMask::new(&mut words, 100).map(|mask| mask.len()), Some(8));
}
