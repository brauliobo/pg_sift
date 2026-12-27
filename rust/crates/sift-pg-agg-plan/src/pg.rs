//! [`sift_pg_base::pg`] plus the special-varno query, which reads an aggregate planner leaf.

pub use sift_pg_base::pg::*;

/// Returns PG-version-portable `(INNER_VAR, OUTER_VAR, INDEX_VAR)` as `u32`s
/// (`-1/-2/-3` as `u32` on PG 17+; `65000/65001/65002` on PG 16).
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_special_vars() -> (u32, u32, u32) {
    crate::plan::s1::host::s1_special_vars().unwrap_or((
        (-1i32) as u32,
        (-2i32) as u32,
        (-3i32) as u32,
    ))
}

#[inline]
pub fn p2u<T>(p: *const T) -> u64 {
    p.expose_provenance() as u64
}
