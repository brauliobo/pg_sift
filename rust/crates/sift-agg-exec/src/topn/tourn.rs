//! Zone-pruned Top-N winner tournament (`SiftTournament`) with `WITH TIES`,
//! `OFFSET`, and multi-key `ASC`/`DESC` + `NULLS FIRST`/`NULLS LAST`.
//!
//! Mirrors `src/agg/two/ffi.h` and `src/agg/topn/tourn.c`.

pub const TOURN_MAX_KEYS: usize = 4;
pub const TOURN_MAX_K: usize = 100_000;
pub use sift_abi::agg::TOURN_NO_TIE;

pub use sift_abi::float::f64_order_i64;

/// Unit kind in the zone-pruned scheduler priority queue (`SiftTournKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum TournUnitKind {
    #[default]
    L0Slab = 0,
    Partition = 1,
    Part = 2,
    Granule = 3,
    KeyFrontier = 4,
}
