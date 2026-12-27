#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_sketches::sbbf::{
    SBBF_BPK, SBBF_BPK_LEAN, SBBF_SALT, Sbbf, SbbfView, blocks_for, fpr, hash_bytes, hash_i64,
    nblocks,
};

#[test]
fn golden_salts_hashes_and_single_block_bytes() {
    assert_eq!(
        SBBF_SALT,
        [
            0x47b6_137b,
            0x4497_4d91,
            0x8824_ad5b,
            0xa2b7_289d,
            0x7054_95c7,
            0x2df1_424b,
            0x9efc_4947,
            0x5c6b_fb31,
        ]
    );
    // Exact C hash parity
    assert_eq!(hash_i64(0), 0);
    assert_eq!(hash_i64(42), 0x8108_7960_8e42_59cc);
    assert_eq!(hash_bytes(b"datafq-sift-test"), 0x1c5e_e7c7_2f28_de3b);
    assert_eq!(hash_bytes(b"hello"), 0xca31_e6be_0a32_5ce5);
    assert_ne!(hash_bytes(b""), hash_bytes(b"\0"));

    // Exact C 2-block (64-byte) golden payload after inserting hash_i64(42) and hash_bytes("hello")
    let mut f2 = Sbbf::new(2).unwrap();
    f2.insert_hash(hash_i64(42));
    f2.insert_hash(hash_bytes(b"hello"));
    let expected_64: [u8; 64] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x40, 0x00, 0x40, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00,
        0x40, 0x00, 0x10, 0x00, 0x00, 0x00, 0x20, 0x20, 0x00, 0x20, 0x00, 0x00, 0x00, 0x20, 0x40,
        0x10, 0x40, 0x00, 0x00,
    ];
    assert_eq!(f2.encode(), expected_64);

    // Golden single-block bit pattern for hash = 0x0000_0000_0000_0001
    let mut f = Sbbf::new(1).unwrap();
    let h = 1u64;
    f.insert_hash(h);
    let bytes = f.encode();
    assert_eq!(bytes.len(), 32);
    for (j, &salt) in SBBF_SALT.iter().enumerate() {
        let expected_word = 1u32 << (salt >> 27);
        let actual_word = u32::from_le_bytes(bytes[4 * j..4 * j + 4].try_into().unwrap());
        assert_eq!(actual_word, expected_word);
    }

    let view = SbbfView::from_bytes(&bytes).unwrap();
    assert!(view.contains_hash(h));
    let dec = Sbbf::decode(&bytes).unwrap();
    assert_eq!(dec, f);
}

#[test]
fn block_sizing_and_fpr_estimates() {
    assert_eq!(blocks_for(0, SBBF_BPK), 1);
    assert_eq!(blocks_for(1, SBBF_BPK), 1);
    assert_eq!(blocks_for(25, SBBF_BPK), 1);
    assert_eq!(blocks_for(26, SBBF_BPK), 2);
    assert_eq!(nblocks(1000, SBBF_BPK), 40);

    assert_eq!(fpr(0, 10), 0.0);
    // Exact C parity with sift_sbbf_fpr(10000, 391) and sift_sbbf_fpr(10000, 313)
    let fpr10 = fpr(10_000, blocks_for(10_000, SBBF_BPK));
    let fpr8 = fpr(10_000, blocks_for(10_000, SBBF_BPK_LEAN));
    assert!(
        (fpr10 - 0.012_593_746_281_977_23).abs() < 1e-12,
        "fpr10 mismatch: {fpr10}"
    );
    assert!(
        (fpr8 - 0.032_993_734_767_277_99).abs() < 1e-12,
        "fpr8 mismatch: {fpr8}"
    );
}

#[test]
fn merge_and_decode_error_cases() {
    assert!(Sbbf::new(0).is_err());
    assert!(Sbbf::decode(&[]).is_err());
    assert!(Sbbf::decode(&[0u8; 31]).is_err());
    assert!(Sbbf::decode(&[0u8; 33]).is_err());
    assert!(SbbfView::from_bytes(&[0u8; 16]).is_err());

    let mut a = Sbbf::new(4).unwrap();
    let mut b = Sbbf::new(4).unwrap();
    let c = Sbbf::new(5).unwrap();
    a.insert_hash(hash_bytes(b"foo"));
    b.insert_hash(hash_bytes(b"bar"));
    a.merge(&b).unwrap();
    assert!(a.contains_hash(hash_bytes(b"foo")));
    assert!(a.contains_hash(hash_bytes(b"bar")));
    assert!(a.merge(&c).is_err());
}
