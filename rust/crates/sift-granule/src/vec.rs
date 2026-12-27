//! Vectorized batch decoder and cursor (`VecCursor`, `cursor_fill_ints` dense
//! fast path) mirroring `src/col/granule/vec.c`.

/// Native vector batch size (`SIFT_VEC_LEN`).
pub use sift_abi::agg::SIFT_VEC_LEN;
/// 64-bit validity words per vector (`SIFT_VEC_WORDS`).
pub use sift_abi::agg::SIFT_VEC_WORDS;
