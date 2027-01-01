use sift_abi::col::{SIFT_COLS_F8, SIFT_COLS_INT};
use sift_f1_store::abi_consts::{SIFT_COLZ_CONST, SIFT_COLZ_NAN, SIFT_COLZ_NOSUM};
use sift_f1_store::chunk_codec::{bitmap_count_words, decode_for_i64, decode_for_sel_i64, istr_split_slice};
use sift_f1_store::chunk_enc::zone_keys_slice;
use sift_f1_store::unit_find::{fill_addr_idx_first, gallop_lower_bound, match_page_hits};
use sift_f1_store::ver_xstamp::{
    SIFT_XSTAMP_OPEN_MAX, cver_decode, cver_encode, xstamp_pack, xstamp_union, xwait_note,
};

#[test]
fn unit_find_gallop_page_hits_and_addr_idx() {
    let arr = [10u32, 20, 30, 40, 50, 60];
    assert_eq!(gallop_lower_bound(&arr, 0, 35), 3);
    assert_eq!(gallop_lower_bound(&arr, 2, 50), 4);
    assert_eq!(gallop_lower_bound(&arr, 0, 99), 6);

    let blk = 5u32;
    let keys: Vec<u64> = (1u64..=20).map(|o| (u64::from(blk) << 16) | o).collect();
    let ko = [2u16, 7, 19];
    let mut rows = [0u32; 8];
    let mut at = [0u64; 8];
    // Bisect branch: (r1 - r0) * 4 = 12 < 20
    let n1 = match_page_hits(&keys, blk, &ko, 10, &mut rows, &mut at, 0);
    assert_eq!(n1, 3);
    assert_eq!(&rows[..3], &[10, 11, 12]);
    // Linear branch: (r1 - r0) * 4 = 12 >= 2
    let n2 = match_page_hits(&keys[..2], blk, &ko, 10, &mut rows, &mut at, 0);
    assert_eq!(n2, 1);
    assert_eq!(rows[0], 10);

    let k2 = [(3u64 << 16) | 1, (3u64 << 16) | 2, (5u64 << 16) | 1];
    let mut first = [0u32; 4];
    fill_addr_idx_first(&k2, 3, &mut first);
    assert_eq!(first, [0, 2, 2, 3]);
}

#[test]
fn chunk_codec_istr_bitmap_and_for_decode() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&8u32.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&[1u8; 8]);
    payload.extend_from_slice(&[2u8; 16]);
    let (pre, strs) = istr_split_slice(&payload).unwrap();
    assert_eq!(pre.len(), 8);
    assert_eq!(strs.len(), 16);
    assert!(istr_split_slice(&payload[..4]).is_none());

    let words = [0xFFFF_FFFF_FFFF_FFFFu64, 0b1010_0101u64];
    assert_eq!(bitmap_count_words(&words, 68), 66);

    let mut dst = [0i64; 3];
    decode_for_i64(&[1u8, 5, 9], 8, 100, &mut dst);
    assert_eq!(dst, [101, 105, 109]);

    let p16: Vec<u8> = [10u16, 20, 30].into_iter().flat_map(u16::to_le_bytes).collect();
    let mut sel_dst = [0i64; 2];
    decode_for_sel_i64(&p16, 16, -5, &[2, 0], &mut sel_dst);
    assert_eq!(sel_dst, [25, 5]);
}

#[test]
fn ver_codec_and_xstamp_arithmetic() {
    let const_v = [42u32; 8];
    let enc_c = cver_encode(&const_v);
    assert_eq!(enc_c.len(), 5);
    let mut dec_c = [0u32; 8];
    assert!(cver_decode(&enc_c, &mut dec_c));
    assert_eq!(dec_c, const_v);

    let delta_v = [100u32, 103, 105, 112, 112, 200];
    let enc_d = cver_encode(&delta_v);
    let mut dec_d = [0u32; 6];
    assert!(cver_decode(&enc_d, &mut dec_d));
    assert_eq!(dec_d, delta_v);
    assert!(!cver_decode(&enc_d[..4], &mut dec_d));

    let mut xids = [0u32; SIFT_XSTAMP_OPEN_MAX];
    let mut n = 0usize;
    assert!(xwait_note(&mut xids, &mut n, 10));
    assert!(xwait_note(&mut xids, &mut n, 10));
    assert_eq!(n, 1);
    assert!(xwait_note(&mut xids, &mut n, 12));
    assert_eq!(n, 2);

    let mut s1 = xstamp_pack(15, &[10, 12]);
    let s2 = xstamp_pack(20, &[14, 18]);
    assert!(xstamp_union(&mut s1, s2));
    assert_eq!(s1.next, 21);
    assert_eq!(s1.base, 18);
    assert_eq!(s1.open.count_ones(), 4);
}

#[test]
fn chunk_enc_zone_flags_match_abi_consts() {
    let z_const = zone_keys_slice(&[2, 2, 2, 2], None, None, 4, SIFT_COLS_INT);
    assert_eq!(z_const.flags, SIFT_COLZ_CONST);
    assert_eq!(z_const.flags & SIFT_COLZ_NOSUM, 0);
    assert_eq!(z_const.sum_i, 8);

    let z_ovf = zone_keys_slice(&[i64::MAX, 1], None, None, 2, SIFT_COLS_INT);
    assert_eq!(z_ovf.flags, SIFT_COLZ_NOSUM);
    assert_eq!(z_ovf.sum_i, 0);

    let nan_bits = f64::NAN.to_bits() as i64;
    let z_nan = zone_keys_slice(&[nan_bits, 0], None, None, 2, SIFT_COLS_F8);
    assert_eq!(z_nan.flags & SIFT_COLZ_NAN, SIFT_COLZ_NAN);
    assert_eq!(z_nan.flags & SIFT_COLZ_CONST, 0);
}

#[test]
fn dictionary_distinguishes_empty_strings_from_invalid_codes_and_spans() {
    use sift_f1_store::dict::Dictionary;

    let dict = Dictionary { offsets: &[0, 1, 1, 3], bytes: b"abc" };
    assert_eq!(dict.entry(0).unwrap(), b"a");
    assert_eq!(dict.entry(1).unwrap(), b"");
    assert_eq!(dict.entry(2).unwrap(), b"bc");
    for code in [3, 4, u32::MAX] {
        assert!(dict.entry(code).is_err());
    }
    for offsets in [&[][..], &[0], &[2, 1], &[0, 4]] {
        assert!(Dictionary { offsets, bytes: b"abc" }.entry(0).is_err());
    }
}
