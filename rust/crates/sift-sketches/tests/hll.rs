#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_host::MemHost;
use sift_sketches::hll::{
    HLL_DENSE_BLOB_LEN, HLL_FORM_DENSE, HLL_FORM_LIST, HLL_HDR_LEN, HLL_SPARSE_LIMIT, Hll,
    hash_bytes, hash_i32, hash_i64,
};
use sift_sketches::sbbf::hash_i64 as sbbf_hash_i64;

#[inline]
const fn pack_ent(reg: u32, rank: u8) -> u32 {
    (reg << 6) | (rank as u32)
}

#[test]
fn rank_extraction_boundaries() {
    let mut h = Hll::new();
    // reg = 0, bit 49 set -> w has MSB=1 -> leading_zeros = 0 -> rank = 1
    h.add_hash(1u64 << 49);
    // reg = 1, bit 0 set -> w = 1<<14 -> leading_zeros = 49 -> rank = 50
    h.add_hash((1u64 << 50) | 1);
    // reg = 16383, low 50 bits zero -> rank = 51
    h.add_hash(16383u64 << 50);

    let blob = h.encode().unwrap();
    assert_eq!(blob.len(), 8 + 3 * 3);
    let e0 = pack_ent(0, 1);
    let e1 = pack_ent(1, 50);
    let e2 = pack_ent(16383, 51);
    assert_eq!(&blob[8..11], &e0.to_le_bytes()[..3]);
    assert_eq!(&blob[11..14], &e1.to_le_bytes()[..3]);
    assert_eq!(&blob[14..17], &e2.to_le_bytes()[..3]);
    Hll::check_blob(&blob).unwrap();
}

#[test]
fn duplicate_register_keeps_highest_rank() {
    let mut h = Hll::new();
    // Same register 42, ranks 1, 5, 3
    h.add_hash((42u64 << 50) | (1u64 << 49)); // rank 1
    h.add_hash((42u64 << 50) | (1u64 << 45)); // rank 5
    h.add_hash((42u64 << 50) | (1u64 << 47)); // rank 3
    let blob = h.encode().unwrap();
    assert_eq!(blob.len(), 11);
    let e = u32::from(blob[8]) | (u32::from(blob[9]) << 8) | (u32::from(blob[10]) << 16);
    assert_eq!(e >> 6, 42);
    assert_eq!(e & 63, 5);
}

#[test]
fn host_hash_int4_int8_cross_type_parity() {
    let host = MemHost::new();
    assert_eq!(hash_i32(&host, 0), hash_i64(&host, 0));
    assert_eq!(hash_i32(&host, 42), hash_i64(&host, 42));
    assert_eq!(hash_i32(&host, -1), hash_i64(&host, -1));
    assert_eq!(
        hash_i32(&host, i32::MIN),
        hash_i64(&host, i64::from(i32::MIN))
    );
    assert_ne!(hash_bytes(&host, b"alpha"), hash_bytes(&host, b"beta"));
}

#[test]
fn rejects_corrupt_truncated_and_non_canonical_blobs() {
    // Too short
    assert!(Hll::decode(&[]).is_err());
    assert!(Hll::decode(&[1, 14, 0, 0, 1, 0, 0]).is_err());
    // Bad precision
    assert!(Hll::decode(&[1, 12, 0, 0, 1, 0, 0, 0, 1, 0, 0]).is_err());
    // Non-zero pad bytes
    assert!(Hll::decode(&[1, 14, 1, 0, 1, 0, 0, 0, 1, 0, 0]).is_err());
    assert!(Hll::decode(&[1, 14, 0, 1, 1, 0, 0, 0, 1, 0, 0]).is_err());
    // Unknown form
    assert!(Hll::decode(&[3, 14, 0, 0, 1, 0, 0, 0, 1, 0, 0]).is_err());
    // List with n = 0
    assert!(Hll::decode(&[1, 14, 0, 0, 0, 0, 0, 0]).is_err());
    // List with trailing byte (oversized)
    assert!(Hll::decode(&[1, 14, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]).is_err());
    // List with rank = 0
    assert!(Hll::decode(&[1, 14, 0, 0, 1, 0, 0, 0, 0, 0, 0]).is_err());
    // List with rank = 52 (> TOP_RANK)
    assert!(Hll::decode(&[1, 14, 0, 0, 1, 0, 0, 0, 52, 0, 0]).is_err());
    // List with non-zero top 4 bits (e >> 20 != 0)
    assert!(Hll::decode(&[1, 14, 0, 0, 1, 0, 0, 0, 1, 0, 0x10]).is_err());
    // List not strictly ascending (duplicate reg 0)
    assert!(Hll::decode(&[1, 14, 0, 0, 2, 0, 0, 0, 1, 0, 0, 2, 0, 0]).is_err());
    // List descending
    let e1 = pack_ent(10, 1).to_le_bytes();
    let e2 = pack_ent(5, 1).to_le_bytes();
    assert!(
        Hll::decode(&[
            1, 14, 0, 0, 2, 0, 0, 0, e1[0], e1[1], e1[2], e2[0], e2[1], e2[2]
        ])
        .is_err()
    );

    // Build a valid dense blob and mutate it
    let mut h = Hll::new();
    for reg in 0..5000u64 {
        h.add_hash((reg << 50) | (1u64 << 49));
    }
    let valid_dense = h.encode().unwrap();

    // Dense with truncated payload
    assert!(Hll::decode(&valid_dense[..valid_dense.len() - 1]).is_err());
    // Dense with extra byte
    let mut oversized = valid_dense.clone();
    oversized.push(0);
    assert!(Hll::decode(&oversized).is_err());
    // Dense with mismatched header count
    let mut bad_cnt = valid_dense.clone();
    bad_cnt[4..8].copy_from_slice(&4999u32.to_le_bytes());
    assert!(Hll::decode(&bad_cnt).is_err());
    // Dense claiming <= 4096 (non-canonical)
    let mut non_canon = valid_dense.clone();
    non_canon[4..8].copy_from_slice(&4096u32.to_le_bytes());
    assert!(Hll::decode(&non_canon).is_err());
    // Dense with register rank > 51 (63 in register 0)
    let mut bad_rank = valid_dense;
    bad_rank[8] = (bad_rank[8] & 0xC0) | 52;
    assert!(Hll::decode(&bad_rank).is_err());

    // merge_blob must not mutate target on failure
    let mut target = Hll::new();
    target.add_hash(5u64 << 50);
    let before = target.encode().unwrap();
    assert!(target.merge_blob(&bad_rank).is_err());
    assert_eq!(target.encode().unwrap(), before);
}
