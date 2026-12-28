//! Zone-pruned Top-N winner tournament (`SiftTournament`) with `WITH TIES`,
//! `OFFSET`, and multi-key `ASC`/`DESC` + `NULLS FIRST`/`NULLS LAST`.
//!
//! Mirrors `src/agg/two/ffi.h` and `src/agg/topn/tourn.c`.

pub const TOURN_MAX_KEYS: usize = 4;
pub const TOURN_MAX_K: usize = 100_000;
pub const TOURN_NO_TIE: u8 = 3;

/// Converts `f64` to order-preserving `i64` matching PostgreSQL (`-Inf < x < +Inf < NaN`, `-0.0 == +0.0`).
#[inline]
pub fn f64_order_i64(d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    let norm = if d == 0.0 { 0.0 } else { d };
    let s = norm.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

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
