//! Test-only PostgreSQL SQL entrypoints ported from `postgres/test/`.

pub mod agg;
pub mod core;

#[cfg(feature = "host-pg")]
pub fn must_exist(relid: u32) -> Result<u32, sift_host::SiftError> {
    // SAFETY: delegates to the validated PG relation existence check.
    unsafe { crate::crt::host::pg::sift_crt_pg_must_exist(u64::from(relid)).map(|v| v as u32) }
}
pub mod resource;
pub mod scope;
