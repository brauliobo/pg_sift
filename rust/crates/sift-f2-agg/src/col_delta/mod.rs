//! Safe Rust stateful engines for `src/col/f2/col_delta/**`:
//! - [`remap_cache`]: bounded 64-slot per-backend TID remap LRU cache, concurrent-writer
//!   visibility tracker, and Bloom/min-max fast-path filter (`remap_cache.c`)
//! - [`srv_validate`]: per-transaction staged remap/byte cache, unique point-row match,
//!   and validation TID-bitmap / sparse-page address helpers (`srv.c`, `validate.c`).

pub mod remap_cache;
pub mod srv_validate;
