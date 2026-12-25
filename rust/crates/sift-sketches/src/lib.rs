#![forbid(unsafe_code)]

//! Pure-Rust, zero-`unsafe` probabilistic sketches and bit-scatter primitives
//! with 100% bit-exact on-disk wire compatibility with the C implementation:
//!
//! - [`hll`]: HyperLogLog (`p = 14`, 16,384 registers, sparse/dense 6-bit packed wire format).
//! - [`kll`]: KLL quantile sketch (`KLL1` blobs, `SEC_KLL` `KLS1` sections, SplitMix64 seeding,
//!   CRC32C-with-hole checksums).
//! - [`sbbf`]: Split-Block Bloom Filter (`SBBF`) with Parquet multiplicative salts and
//!   byte-exact serialization.
//! - [`bitscatter`]: Safe slice-based valid-row bit scatter, gather, and compaction helpers.

pub mod bitscatter;
pub mod hll;
pub mod kll;
pub mod sbbf;

pub use bitscatter::{
    compact_indices, compact_slice, count_valid, gather_valid, last_word_mask, mask_tail_bits,
    scatter_valid,
};
pub use hll::{
    HLL_DENSE_BLOB_LEN, HLL_DENSE_PAYLOAD_LEN, HLL_FORM_DENSE, HLL_FORM_LIST, HLL_HDR_LEN, HLL_M,
    HLL_P, HLL_SPARSE_LIMIT, HLL_TOP_RANK, Hll,
};
pub use kll::{
    KLL_COLUMNS_PER_PART, KLL_K_DEFAULT, KLL_K_MAX, KLL_K_MIN, KLL_MAGIC, KLL_MAX_LEVELS,
    KLL_MIN_LEVEL_CAP, KLL_SEC_ENTRY_LEN, KLL_SEC_HDR_LEN, KLL_SEC_MAGIC, KLL_SEC_MAX_ENTRIES,
    KLL_SEC_VERSION, KLL_VERSION, KLL_WHOLE_PART, KLL_WIRE_HDR_LEN, KLL_WIRE_MAX_LEN, Kll,
    KllSecEntry, KllSecInput, KllSpecCol,
};
pub use sbbf::{
    SBBF_BLOCK_BYTES, SBBF_BPK, SBBF_BPK_LEAN, SBBF_SALT, SBBF_WORDS_PER_BLOCK, Sbbf, SbbfView,
};
