//! Columnar JSONB shredding ABI, core engine, exports, and PostgreSQL host glue.

pub mod abi;
pub mod core;
pub mod exports;
#[cfg(feature = "host-pg")]
pub mod host;
#[cfg(feature = "host-pg")]
pub mod jsonb_values;
pub mod kern;
#[cfg(feature = "host-pg")]
pub mod pg;
#[cfg(feature = "host-pg")]
pub mod recheck;

#[cfg(feature = "host-pg")]
pub use jsonb_values as host_b;
