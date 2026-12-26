//! C-ABI data shared by aggregate execution and `sift-ffi` (f2 source store ops prefetch).

use crate::shared::col_f2_gpu_plan::CSiftGpuDictView;
use crate::shared::col_f2_gpu_plan::CSiftGpuPlan;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_abi::HostMemCtx;
use sift_gpu::SiftVkKey;
use sift_gpu::SiftVkTabKey;

/// C-ABI mirror of `SiftGpuOps` (`src/core/store/ops.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuOps {
    pub plan: unsafe extern "C" fn(*const c_void, *mut HostMemCtx) -> *mut c_void,
    pub free: unsafe extern "C" fn(*mut CSiftGpuPlan),
    pub load: unsafe extern "C" fn(
        *mut c_void,
        u32,
        u32,
        u64,
        *const u8,
        *mut u32,
        *mut *const i8,
    ) -> bool,
    pub unload: unsafe extern "C" fn(*mut CSiftGpuPlan),
    pub keys: unsafe extern "C" fn(*const CSiftGpuPlan, *mut SiftVkKey),
    pub tab_key: unsafe extern "C" fn(*const CSiftGpuPlan, u32, u32, *mut SiftVkTabKey),
    pub part: unsafe extern "C" fn(*const CSiftGpuPlan, u32, *mut u32, *mut u32),
    pub dict: unsafe extern "C" fn(*const CSiftGpuPlan, u32, c_int) -> CSiftGpuDictView,
    pub locate: unsafe extern "C" fn(*const CSiftGpuPlan, u32, *mut u32, *mut u64, *mut u32),
    pub covers: unsafe extern "C" fn(*const CSiftGpuPlan, u64) -> bool,
}
