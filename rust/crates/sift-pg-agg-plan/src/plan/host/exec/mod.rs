#[cfg(feature = "host-pg")]
pub mod aggregate;
#[cfg(feature = "host-pg")]
pub mod bridge;
#[cfg(feature = "host-pg")]
pub mod hybrid;
#[cfg(feature = "host-pg")]
pub mod leaf;
#[cfg(feature = "host-pg")]
pub mod runtime;
pub use crate::pg::p2u;
#[inline]
pub fn u2p(v: u64) -> *mut sift_abi::PgNode {
    core::ptr::with_exposed_provenance_mut(v as usize)
}
