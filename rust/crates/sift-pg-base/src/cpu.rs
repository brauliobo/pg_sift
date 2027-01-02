use crate::abi::engine::{CAtomicSiftCpu, CSiftCpu};
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};
const SIFT_MAX_REBINDS: usize = 32;
#[unsafe(no_mangle)]
pub static sift_cpu: CAtomicSiftCpu =
    CAtomicSiftCpu { flags: AtomicU32::new(0), detected: AtomicI32::new(0), active: AtomicI32::new(0) };
#[inline]
pub fn active() -> c_int {
    sift_cpu.active.load(Ordering::Relaxed)
}
static REBINDS: [AtomicPtr<()>; SIFT_MAX_REBINDS] = [const { AtomicPtr::new(ptr::null_mut()) }; SIFT_MAX_REBINDS];
static NREBINDS: AtomicI32 = AtomicI32::new(0);
#[inline]
fn cpu_ptr() -> *const CSiftCpu {
    (&raw const sift_cpu).cast::<CSiftCpu>()
}
pub fn run_rebinds() {
    let n = (NREBINDS.load(Ordering::Acquire).max(0) as usize).min(SIFT_MAX_REBINDS);
    for slot in &REBINDS[..n] {
        let raw = slot.load(Ordering::Acquire);
        if !raw.is_null() {
            // SAFETY: every non-null slot was stored by `sift_cpu_register` from a valid callback.
            unsafe {
                let fn_ptr: unsafe extern "C" fn(*const CSiftCpu) =
                    *(&raw const raw).cast::<unsafe extern "C" fn(*const CSiftCpu)>();
                fn_ptr(cpu_ptr());
            }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpu_register(fn_cb: unsafe extern "C" fn(*const CSiftCpu)) {
    let idx = NREBINDS.load(Ordering::Acquire).max(0) as usize;
    if idx < SIFT_MAX_REBINDS {
        REBINDS[idx].store((fn_cb as *const ()).cast_mut(), Ordering::Release);
        NREBINDS.store((idx + 1) as c_int, Ordering::Release);
    }
    unsafe { fn_cb(cpu_ptr()) };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_simd_level_name(level: c_int) -> *const c_char {
    match level {
        ..=0 => c"scalar".as_ptr(),
        _ if cfg!(target_arch = "aarch64") => c"neon".as_ptr(),
        1 => c"avx2".as_ptr(),
        _ => c"avx512".as_ptr(),
    }
}
