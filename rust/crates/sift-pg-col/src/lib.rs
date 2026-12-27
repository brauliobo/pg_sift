//! `sift-pg-col`: the columnar C-ABI layer (compression, shredding, AM, scope, granules, Format 2
//! GPU/KLL/prefetch, tracking, drivers and test harnesses). Calls into the domains above it go
//! through [`host`].

pub use sift_pg_base::abi;
pub use sift_pg_base::c;
pub use sift_pg_base::ffi_catch_or;
pub use sift_pg_base::ffi_guard;
pub use sift_pg_base::guard;
pub use sift_pg_base::pg;
pub use sift_pg_base::try_status;

#[cfg(feature = "host-pg")]
pub mod admin;
#[cfg(feature = "host-pg")]
pub mod am;
pub mod colk;
pub mod common;
pub use crate as compat;
pub mod compress;
#[cfg(feature = "host-pg")]
pub mod datum_cache;
#[cfg(feature = "host-pg")]
pub mod f2;
#[cfg(feature = "host-pg")]
pub mod fold_driver;
#[cfg(feature = "host-pg")]
pub mod gran;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod ks;
#[cfg(feature = "host-pg")]
pub mod ks_catalog;
#[cfg(feature = "host-pg")]
mod leaves;
#[cfg(feature = "host-pg")]
pub mod names;
#[cfg(feature = "host-pg")]
pub mod names_driver;
#[cfg(feature = "host-pg")]
pub mod pg_prim;
#[cfg(feature = "host-pg")]
pub mod scope;
pub mod scope_options;
pub mod shred;
#[cfg(feature = "host-pg")]
pub mod suggest_walk;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test;
#[cfg(feature = "host-pg")]
pub mod track;
#[cfg(feature = "host-pg")]
pub mod types;

#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::frame::{
    pg_rs_call, pg_rs_call_out, sift_ffi_frame_pop, sift_ffi_frame_push,
};

#[cfg(feature = "host-pg")]
pub use ks_catalog as ks_host_b;
