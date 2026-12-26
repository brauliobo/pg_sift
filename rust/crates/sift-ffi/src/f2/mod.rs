//! Format 2 domain FFI modules (`agg`, `cube`, `manifest`, `preagg`, `scope`, `storage`).

#[cfg(feature = "host-pg")]
pub mod agg;
pub(crate) use sift_pg_f2_storage::consts;
#[cfg(feature = "host-pg")]
pub mod cube;
#[cfg(feature = "host-pg")]
pub use sift_pg_f2_storage::manifest;
#[cfg(feature = "host-pg")]
pub mod preagg;
#[cfg(feature = "host-pg")]
pub mod scope;
pub use sift_pg_f2_storage::storage;
