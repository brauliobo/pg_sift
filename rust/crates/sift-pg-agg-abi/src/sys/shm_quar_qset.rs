//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys shm quar qset).

use core::ffi::c_void;
use core::sync::atomic::AtomicU32;
use core::sync::atomic::AtomicU64;
use sift_shm::RelFileLocator;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CQSetView {
    pub raw: *mut c_void,
    pub spin_lock: *mut c_void,
    pub generation: *mut AtomicU64,
    pub dsa_state: *mut AtomicU32,
    pub n: *mut u32,
    pub cap: *mut u32,
    pub hcap: *mut u32,
    pub dsa_lock: *mut c_void,
    pub rel_dp: *mut u64,
    pub at_dp: *mut u64,
    pub inline_rel: *mut RelFileLocator,
}
