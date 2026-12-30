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
pub mod mstats_sketch;
pub mod sbbf;

pub use bitscatter::{count_valid, last_word_mask, scatter_valid};
pub use hll::{
    HLL_DENSE_BLOB_LEN, HLL_DENSE_PAYLOAD_LEN, HLL_FORM_DENSE, HLL_FORM_LIST, HLL_HDR_LEN, HLL_M,
    HLL_MAX_RANK, HLL_P, HLL_SPARSE_LIMIT, Hll,
};
pub use kll::{
    KLL_K_DEFAULT, KLL_K_MAX, KLL_K_MIN, KLL_MAGIC, KLL_MAX_LEVELS, KLL_MIN_LEVEL_CAP, KLL_VERSION,
    KLL_WIRE_HDR_LEN, Kll, KllSecInput, KllSpecCol,
};
pub use sbbf::{SBBF_BLOCK_BYTES, SBBF_BPK, SBBF_BPK_LEAN, SBBF_SALT, Sbbf, SbbfView};
