//! 4-tier adaptive `u64` distinct set (`TieredSet`).
//!
//! Tier progression:
//! - **Tier 0 (`Inline`)**: Small fixed inline array (`<= 8` values, zero heap allocations).
//! - **Tier 1 (`OpenHash`)**: Open-addressed `u64` hash table (with explicit `has_zero` flag,
//!   fast O(1) insert/lookup up to `open_hash_limit`).
//! - **Tier 2 (`CompressedRuns`)**: Sorted delta-varint (LEB128) compressed runs of distinct `u64`
//!   values merged with a small staging buffer, achieving ~1–2 bytes/value on dense/clustered keys.
//! - **Tier 3 (`Spillable`)**: Full multi-level spillable exact `DistinctSet<S>` over `H: Host`
//!   when compressed runs exceed `compressed_limit` or `budget_bytes`.
