//! `LATERAL` Array / JSONB Unnest Pull Engine (`src/col/f2/agg/unnest/*`).
//!
//! Covers:
//! - Pull-based `LATERAL` unnest expanding `(parent_row, element_idx)` pairs into
//!   `<= 2048`-row batches fed directly into `sift_agg_group::AggGroup`
//! - Dictionary bitmask element tests (`DictBitmaskTest`, O(1) bit probe per code)
//! - Fused multi-arm unnest & two-stream unnest ([`arms`]).

pub mod dict_pair;
pub mod exec;
pub mod parallel_streams;
pub mod stream;
pub mod two_stream_exec;
