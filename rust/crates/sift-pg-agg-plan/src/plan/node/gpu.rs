use core::ffi::c_void;
use core::ptr;
use sift_agg_vexpr::gpu::{CpuGranule, lookup_cpu_granule};
use sift_gpu::vk_types::SIFT_VK_RETRY_WORDS;

static EMPTY_RETRY_MASK: [u64; SIFT_VK_RETRY_WORDS] = [0; SIFT_VK_RETRY_WORDS];

pub unsafe extern "C" fn sift_rs_gpu_cpu_rows_cb(arg: *const c_void, generation: u64, granule: u32) -> *const u64 {
    let Some(partial) = (unsafe { arg.cast::<Vec<CpuGranule<'_>>>().as_ref() }) else { return ptr::null() };
    match lookup_cpu_granule(partial, generation, granule) {
        None => ptr::null(),
        Some(g) => g.mask.unwrap_or(&EMPTY_RETRY_MASK).as_ptr(),
    }
}
