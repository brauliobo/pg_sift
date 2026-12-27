use super::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::sys::crt_dispatch::CXactCb;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CCacheKind;

pub type CSubXactCb = core::option::Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>;

#[repr(C)]
#[derive(Debug)]
pub struct CSiftParLeader {
    pub pcxt: *mut c_void,
    pub aux_workers: c_int,
    pub paced: bool,
    pub snapshot: *mut sift_abi::HostSnap,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub walusage: *mut c_void,
    pub bufferusage: *mut c_void,
}

#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::{CXidCache, CXidHorizonCache, CXidSlot};
