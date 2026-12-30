#![forbid(unsafe_code)]
//! Group tables and the state they keep: packed keys, key interning, `LIMIT K` admission and percentile sketches.

pub mod filter;
pub mod keytab;
pub mod lock_k;
pub mod osa;
pub mod pack;

pub use lock_k::{LOCK_SET_MAX, LockSet};
pub use osa::{
    TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid, pct_cont_positions, pct_disc_position,
};
pub use pack::PACK_MAX_KEYS;
