//! Format 2 manifest and storage engine.

#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
use sift_pg_base::{abi, c_host, ffi_guard};
#[cfg(feature = "host-pg")]
use sift_pg_bm25 as bm25;
use sift_pg_core::codec_policy;
#[cfg(feature = "host-pg")]
use sift_pg_core::{codec, kll, kll_wire, shred, sketches};
#[cfg(feature = "host-pg")]
use storage::compat::r3_f2_gp_ffi;
pub mod consts;
mod guard;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod manifest;
pub mod storage;
mod f2 {
    #[cfg(feature = "host-pg")]
    pub use crate::manifest;
    pub use crate::{consts, storage};
}
