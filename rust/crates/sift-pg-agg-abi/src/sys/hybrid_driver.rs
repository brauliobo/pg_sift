//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys crt host hybrid driver).

use crate::plan_hybrid_sel::SiftGranuleSelC as CSiftGranuleSel;
use core::ffi::c_int;
use core::ffi::c_void;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHybridBatch {
    pub tid: *const u64,
    pub live: *const u64,
    pub score: *const f32,
    pub maybe: *const u64,
    pub n: c_int,
    pub part_slot: u16,
    pub local_g: u32,
    pub exact_vis: bool,
    pub vm_trusted: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    pub vm_arg: *mut c_void,
    pub cols: *const c_void,
    pub sel: *const CSiftGranuleSel,
}

pub type SiftHybridSink = unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch);

pub type SiftHybridHeapCheck = unsafe extern "C" fn(*mut c_void, u64, bool) -> bool;

pub type SiftHybridBatchCheck =
    unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch, *mut u64);

pub type SiftHybridHitFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut f32) -> bool;

pub type SiftHybridPageFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u64) -> bool;
