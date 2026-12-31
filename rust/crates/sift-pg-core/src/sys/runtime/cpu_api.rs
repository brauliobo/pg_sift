use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, Ordering};
const HAVE_NEON_BOOL: bool = cfg!(target_arch = "aarch64");
pub const SIFT_SIMD_MAX_C: c_int = if cfg!(target_arch = "aarch64") { 1 } else { 2 };
const SIFT_SIMD_AUTO: c_int = SIFT_SIMD_MAX_C + 1;
use sift_abi::SiftRsCpu;
pub use sift_pg_base::abi::engine::{CAtomicSiftCpu, CSiftCpu};
use sift_pg_base::cpu::run_rebinds;
pub use sift_pg_base::cpu::{sift_cpu, sift_cpu_register, sift_simd_level_name};
static SIMD_GUC: AtomicI32 = AtomicI32::new(SIFT_SIMD_AUTO);
unsafe extern "C" {
    fn sift_host_register_simd_guc(var: *mut c_int, boot: c_int, assign: unsafe extern "C" fn(c_int, *mut c_void));
}
fn apply_level() {
    let det = sift_cpu.detected.load(Ordering::Relaxed);
    let guc = SIMD_GUC.load(Ordering::Relaxed);
    let active = guc.min(det);
    sift_cpu.active.store(active, Ordering::Relaxed);
    sift_simd::rebind(&SiftRsCpu {
        flags: sift_cpu.flags.load(Ordering::Relaxed),
        detected: det as u32,
        active: active as u32,
    });
    run_rebinds();
}
unsafe extern "C" fn simd_assign(newval: c_int, _extra: *mut c_void) {
    SIMD_GUC.store(newval, Ordering::Relaxed);
    apply_level();
}
pub extern "C" fn sift_cpu_init() {
    let flags = sift_simd::cpu::detect_flags();
    sift_cpu.flags.store(flags, Ordering::Relaxed);
    let det = sift_col_am::spool::cpu_level_from_flags(flags, HAVE_NEON_BOOL);
    sift_cpu.detected.store(det, Ordering::Relaxed);
    unsafe { sift_host_register_simd_guc(SIMD_GUC.as_ptr(), SIFT_SIMD_AUTO, simd_assign) };
    apply_level();
}
pub unsafe extern "C" fn sift_cpu_parse_level(name: *const c_char) -> c_int {
    unsafe { sift_rs_cpu_parse_level(name, HAVE_NEON_BOOL) }
}
pub extern "C" fn sift_cpu_set_level(level: c_int) {
    SIMD_GUC.store(level, Ordering::Relaxed);
    apply_level();
}
unsafe fn sift_rs_cpu_parse_level(name: *const c_char, have_neon: bool) -> c_int {
    let opt = if name.is_null() { None } else { Some(unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("")) };
    sift_col_am::spool::cpu_parse_level(opt, have_neon)
}
