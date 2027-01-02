#![no_std]

#[cfg(feature = "host-pg")]
mod host;
#[cfg(feature = "host-pg")]
#[macro_use]
pub mod pg;
#[cfg(not(feature = "host-pg"))]
#[path = "pg/opaque.rs"]
pub mod pg;
#[cfg(feature = "host-pg")]
pub mod table_compat;
#[cfg(feature = "host-pg")]
pub mod version;

#[cfg(feature = "host-pg")]
pub use host::*;
