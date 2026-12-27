#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::SiftStatus;
use sift_abi::hash::fmix64;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_shred::{
    JsonbContainer, JsonbValueRef, PgNumeric, PgNumericSpecial, crc32c, shred_held_int,
    sift_term_hash64,
};

#[test]
fn crc32c_known_vectors() {
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(b""), 0x0000_0000);
}

#[test]
fn term_hash64_deterministic_across_tail_lengths() {
    let mut hashes = Vec::new();
    for len in 0..=24 {
        let data: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let h = sift_term_hash64(&data);
        assert!(!hashes.contains(&h), "collision at len {len}");
        hashes.push(h);
    }
    assert_eq!(fmix64(0), 0);
    assert_ne!(fmix64(1), 0);
}
