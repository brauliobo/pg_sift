#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_bm25::analyze::encode_pos_record;
use sift_bm25::dict::fst::{FstBuilder, FstHeader, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use sift_bm25::posting::SiftBmw128;
use sift_bm25::posting::postw_logic::{CGroupScore, CListRestart, CTfCkpt, CWinDirEnt};
use sift_bm25::segment::live::{Live2BoundEntry, live2_bounds_checksum};
use sift_bm25::segment::{dl_row_bytes, encode_dl_row, expand_dl};
use sift_bm25::varint::{fnv1a_32, get_u24, get_varint64_n, put_u24, term_hash, term_hash64};

#[test]
fn wire_struct_sizes_and_roundtrips_match_c_spec() {
    assert_eq!(SiftBmw128::WIRE_SIZE, 4);
    assert_eq!(size_of::<CGroupScore>(), 12);
    assert_eq!(size_of::<CWinDirEnt>(), 8);
    assert_eq!(size_of::<CTfCkpt>(), 24);
    assert_eq!(size_of::<CListRestart>(), 24);
    assert_eq!(Live2BoundEntry::WIRE_SIZE, 32);

    // Varint & zigzag edge values
    for &v in &[0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX] {
        let mut buf = Vec::new();
        put_varint(&mut buf, v);
        assert_eq!(get_varint64_n(&buf), Some((v, buf.len())));
    }
    for &s in &[
        0i64,
        -1,
        1,
        -2,
        2,
        i32::MIN as i64,
        i32::MAX as i64,
        i64::MIN,
        i64::MAX,
    ] {
        assert_eq!(unzigzag(zigzag(s)), s);
    }
    for &v in &[0u32, 1, 0x12_3456, 0xFF_FFFF] {
        assert_eq!(get_u24(put_u24(v)), v);
    }

    // Stable term hash determinism
    let h64 = term_hash64(b"hospitality");
    assert_eq!(term_hash(b"hospitality"), (h64 >> 32) as u32);
    assert_ne!(term_hash64(b"hospitality"), term_hash64(b"hospitaliti"));

    // BND2 FNV-1a checksum sensitivity
    let mut e = Live2BoundEntry {
        post_off: 4096,
        sb: 7,
        pad: 0,
        blk: [120; 16],
    };
    let c1 = live2_bounds_checksum(&[e]);
    assert_eq!(c1, fnv1a_32(&e.to_le_bytes()));
    e.blk[5] = 119;
    assert_ne!(live2_bounds_checksum(&[e]), c1);
}

#[test]
fn galloping_matches_lower_bound_from_every_start() {
    let keys: Vec<_> = (0..257u32).map(|i| i / 3 * 5).collect();
    for start in 0..=keys.len() {
        for target in (0..435u64).chain([u64::MAX]) {
            let expected = start + keys[start..].partition_point(|&k| u64::from(k) < target);
            assert_eq!(sift_bm25::bitmap::gallop32(&keys, start, target), expected);
        }
    }
}
