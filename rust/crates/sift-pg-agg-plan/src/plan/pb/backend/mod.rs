#[cfg(feature = "host-pg")]
pub mod cte_gsets;
#[cfg(feature = "host-pg")]
pub mod jstar_fuse;
#[cfg(feature = "host-pg")]
pub mod query;
#[cfg(feature = "host-pg")]
pub mod run;
#[cfg(feature = "host-pg")]
pub mod sift_range;
#[cfg(feature = "host-pg")]
pub mod win_scope;
use crate::plan::host::exec::bridge;
use core::ffi::c_void;
unsafe extern "C" {
    pub fn sift_ap_pb_cb(idx: u32) -> *mut c_void;
}
pub use crate::pg::node_ptr as u2p;
pub fn pb_cb(idx: u32) -> *mut sift_abi::PgNode {
    unsafe { sift_ap_pb_cb(idx).cast() }
}
