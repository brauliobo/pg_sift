//! Ordered-set aggregate helpers (`percentile`, `tdigest`).

pub mod percentile;
pub mod tdigest;

pub use percentile::{pct_cont_positions, pct_disc_position};
pub use tdigest::{TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid};
