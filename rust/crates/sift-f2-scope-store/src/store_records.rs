//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

/// Exact C ABI mirror of `SiftScopePartMapEntry` (16 bytes).
pub use crate::store_common_abi_types::CSiftScopePartMapEntry as CScopePartMapEntry;
