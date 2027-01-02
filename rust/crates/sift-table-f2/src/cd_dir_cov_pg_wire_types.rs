//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftCdCovHdr` (16 bytes).
pub use crate::col_delta::dir_cov::CovHdr as CSiftCdCovHdr;
/// C-ABI mirror of `SiftColDeltaDirHdr` (48 bytes).
pub use sift_f2_manifest::col_delta::SiftColDeltaDirHdr as CSiftColDeltaDirHdr;
