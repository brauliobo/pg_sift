//! The `sift.gpu*` settings of this session.
use core::ffi::{CStr, c_char};
use core::sync::atomic::{AtomicI32, AtomicPtr, Ordering};
pub use sift_gpu::scan_exec::GPU_MODE_AUTO;
use sift_gpu::scan_exec::{GPU_MODE_OFF, GPU_MODE_ON};
#[unsafe(no_mangle)]
pub static sift_gpu_mode: AtomicI32 = AtomicI32::new(GPU_MODE_OFF);
#[unsafe(no_mangle)]
pub static sift_gpu_min_rows: AtomicI32 = AtomicI32::new(1_000_000);
#[unsafe(no_mangle)]
pub static sift_gpu_cache_mb: AtomicI32 = AtomicI32::new(256);
#[unsafe(no_mangle)]
pub static sift_gpu_device: AtomicPtr<c_char> = AtomicPtr::new(core::ptr::null_mut());
/// `off`, `auto` or `on`, as [`sift_gpu::scan_exec`] numbers them.
pub fn mode() -> i32 {
    sift_gpu_mode.load(Ordering::Relaxed)
}
pub fn is_off() -> bool {
    mode() == GPU_MODE_OFF
}
/// `sift.gpu = on` also takes a software device.
pub fn is_forced() -> bool {
    mode() == GPU_MODE_ON
}
pub fn min_rows() -> i32 {
    sift_gpu_min_rows.load(Ordering::Relaxed)
}
pub fn cache_mb() -> i32 {
    sift_gpu_cache_mb.load(Ordering::Relaxed)
}
pub fn work_mem_kb() -> i32 {
    unsafe { sift_pg_sys::pg::work_mem }
}
/// The name of the device to use; empty for the best one.
pub fn device() -> String {
    let name = sift_gpu_device.load(Ordering::Relaxed);
    // SAFETY: a setting is NULL or a C string that stays until the next statement sets it.
    if name.is_null() { String::new() } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() }
}
