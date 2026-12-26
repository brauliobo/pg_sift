//! Core root utilities (`extent`, `filter`, `format_ux`, `range`, `span`, `tidbridge`),
//! backend cache management (`cache`), columnar root helpers (`col`), `nan_fold`, `vis_snapkey`,
//! and `zoneoff` FFI bindings.

#[cfg(feature = "host-pg")]
pub mod cache;
#[cfg(feature = "host-pg")]
pub mod col;
#[cfg(feature = "host-pg")]
pub mod nan_fold;
#[cfg(feature = "host-pg")]
pub mod vis_snapkey;
#[cfg(feature = "host-pg")]
pub mod zoneoff;

pub use sift_pg_core::sys::root::{
    SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, extent, filter, format_ux, host_alloc_in, range, span,
    tidbridge, tidbridge_probe,
};
#[cfg(feature = "testing")]
pub use sift_pg_core::sys::root::{SIFT_SB_PAGES, SIFT_SB_SHIFT};
