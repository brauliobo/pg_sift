pub use sift_pg_base::pg::*;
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
