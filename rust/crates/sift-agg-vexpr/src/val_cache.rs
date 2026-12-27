//! 4096-entry, 1 MiB capped single-input expression memoization cache (`ValCache`)
//! with automatic disable on `< 10%` hit rate.
//!
//! Exact safe port of `SiftValCache` in `src/agg/expr/pg.h`.

/// Initial open-addressed table capacity (`SIFT_VAL_CACHE_INIT_CAP`).
pub const VAL_CACHE_INIT_CAP: usize = 64;
/// Maximum cached distinct keys (`SIFT_VAL_CACHE_MAX_ENTRIES`).
pub const VAL_CACHE_MAX_ENTRIES: usize = 4096;
/// Maximum table slot capacity (`<= 50%` load at 4096 entries).
pub const VAL_CACHE_MAX_CAP: usize = 8192;
/// Maximum byte length of a cached string key (`SIFT_VAL_CACHE_MAX_KEY_LEN`).
pub const VAL_CACHE_MAX_KEY_LEN: usize = 256;
/// Hard resident byte cap (1 MiB, `SIFT_VAL_CACHE_MAX_BYTES`).
pub const VAL_CACHE_MAX_BYTES: usize = 1024 * 1024;
