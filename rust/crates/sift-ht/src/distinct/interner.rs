//! Generic key interner (`GenericInterner`) mapping arbitrary keys to dense 1-based `u32` codes.
//!
//! Mirrors `src/agg/ht/generic.c`:
//! - Codes are `1, 2, ...` (`0` = empty / absent).
//! - Default `BytesKeyOps` interns arbitrary `&[u8]` / `&str` keys using `hash_bytes` and exact byte
//!   equality, storing payload bytes in a compact arena.
//! - Pluggable `KeyOps` trait supports custom equality/hashing (e.g., canonical float8 `-0.0 == 0.0`
//!   and `NaN == NaN`, case-insensitive/ICU collations, or PG `Datum` callbacks).
