use core::ffi::c_void;
pub use sift_pg_agg_exec::abi::spec::{CSiftHybridBatch, SiftHybridSink};
pub type SiftHybridHeapCheck = unsafe extern "C" fn(*mut c_void, u64, bool) -> bool;
pub type SiftHybridBatchCheck =
    unsafe extern "C" fn(*mut c_void, *const CSiftHybridBatch, *mut u64);
pub type SiftHybridHitFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut f32) -> bool;
pub type SiftHybridPageFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u64) -> bool;
