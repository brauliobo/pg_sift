//! Format 2 domain FFI modules (`agg`, `cube`, `manifest`, `preagg`, `scope`, `storage`).

#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_f2_agg as agg;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_f2_scope::{cube, preagg, scope};
pub mod lock_vm_vac;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_f2_storage::manifest;
pub(crate) use sift_pg_f2_storage::storage;
