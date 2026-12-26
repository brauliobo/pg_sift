//! Format 2 domain FFI modules (`agg`, `cube`, `manifest`, `preagg`, `scope`, `storage`).

#[cfg(feature = "host-pg")]
pub mod agg;
pub(crate) mod consts;
#[cfg(feature = "host-pg")]
pub mod cube;
#[cfg(feature = "host-pg")]
pub mod manifest;
#[cfg(feature = "host-pg")]
pub mod preagg;
#[cfg(feature = "host-pg")]
pub mod scope;
pub mod storage;
