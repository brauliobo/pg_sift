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
fn empty_sketch_behavior() {
    let h = Hll::new();
    assert!(h.is_empty());
    assert!(!h.is_dense());
    assert_eq!(h.estimate(), 0);
    assert_eq!(h.encode(), None);
    let mut buf = Vec::new();
    assert!(!h.encode_into(&mut buf));
    assert!(buf.is_empty());
}

#[test]
fn single_element_golden_wire_bytes() {
    let mut h = Hll::new();
    // Top 14 bits = reg 5 (0x0005 << 50), low 50 bits = 0 -> rank = 51 (TOP_RANK).
    let hash = 5u64 << 50;
    h.add_hash(hash);
    assert!(!h.is_empty());
    assert_eq!(h.estimate(), 1);

    let blob = h.encode().unwrap();
    // Header: [form=1, p=14, 0, 0, n=1 (LE)]
    // Entry: (5 << 6) | 51 = 371 = 0x000173 -> [0x73, 0x01, 0x00]
    assert_eq!(blob, vec![1, 14, 0, 0, 1, 0, 0, 0, 0x73, 0x01, 0x00]);
    Hll::check_blob(&blob).unwrap();

    let decoded = Hll::decode(&blob).unwrap();
    assert_eq!(decoded.estimate(), 1);
    assert_eq!(decoded.encode().unwrap(), blob);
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
fn sparse_to_dense_cutover_at_4096() {
    let mut h = Hll::new();
    // Insert exact register indices 0..4096 with rank 1
    for reg in 0..HLL_SPARSE_LIMIT as u64 {
        h.add_hash((reg << 50) | (1u64 << 49));
    }
    let blob_sparse = h.encode().unwrap();
    assert_eq!(blob_sparse[0], HLL_FORM_LIST);
    assert_eq!(blob_sparse.len(), HLL_HDR_LEN + 3 * HLL_SPARSE_LIMIT);
    Hll::check_blob(&blob_sparse).unwrap();

    // Adding register 4096 pushes count to 4097 -> must encode as DENSE
    h.add_hash((4096u64 << 50) | (1u64 << 48)); // rank = 2
    let blob_dense = h.encode().unwrap();
    assert_eq!(blob_dense[0], HLL_FORM_DENSE);
    assert_eq!(blob_dense.len(), HLL_DENSE_BLOB_LEN);
    assert_eq!(
        u32::from_le_bytes(blob_dense[4..8].try_into().unwrap()),
        4097
    );
    Hll::check_blob(&blob_dense).unwrap();

    let dec = Hll::decode(&blob_dense).unwrap();
    assert!(dec.is_dense());
    assert_eq!(dec.encode().unwrap(), blob_dense);
    assert_eq!(dec.estimate(), h.estimate());
}

#[test]
fn cardinality_100k_accuracy_and_merge_invariance() {
    let mut all = Hll::new();
    let mut left = Hll::new();
    let mut right = Hll::new();
    for i in 0..100_000i64 {
        let hash = sbbf_hash_i64(i);
        all.add_hash(hash);
        if i % 2 == 0 {
            left.add_hash(hash);
        } else {
            right.add_hash(hash);
        }
    }
    let est = all.estimate();
    // Exact C parity check for 100K sbbf_hash_i64(0..100_000) values
    assert_eq!(est, 99_831);
    let dense_blob = all.encode().unwrap();
    assert_eq!(dense_blob[0], HLL_FORM_DENSE);
    assert_eq!(
        u32::from_le_bytes(dense_blob[4..8].try_into().unwrap()),
        16_346
    );
    assert_eq!(
        &dense_blob[HLL_HDR_LEN..HLL_HDR_LEN + 24],
        &[
            0xb3, 0x51, 0x28, 0x42, 0x61, 0x08, 0x04, 0x52, 0x24, 0x85, 0x30, 0x24, 0x46, 0x51,
            0x08, 0x82, 0x30, 0x0c, 0x03, 0x62, 0x1c, 0xc4, 0x30, 0x10,
        ]
    );

    let mut merged = left.clone();
    merged.merge(&right);
    assert_eq!(merged.estimate(), est);
    assert_eq!(merged.encode().unwrap(), dense_blob);

    let mut merged_rev = right.clone();
    merged_rev.merge_blob(&left.encode().unwrap()).unwrap();
    assert_eq!(merged_rev.estimate(), est);
    assert_eq!(merged_rev.encode().unwrap(), dense_blob);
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
