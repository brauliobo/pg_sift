//! SIMD dispatch registry (`src/core/cpu.h`): the CPU state and the kernel tables' rebind callbacks.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};

use crate::abi::engine::{CAtomicSiftCpu, CSiftCpu};

const SIFT_MAX_REBINDS: usize = 32;

/// Global runtime CPU capability state (`extern PGDLLIMPORT SiftCpu sift_cpu;`).
#[unsafe(no_mangle)]
pub static sift_cpu: CAtomicSiftCpu = CAtomicSiftCpu {
    flags: AtomicU32::new(0),
    detected: AtomicI32::new(0),
    active: AtomicI32::new(0),
};

static REBINDS: [AtomicPtr<c_void>; SIFT_MAX_REBINDS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; SIFT_MAX_REBINDS];
static NREBINDS: AtomicI32 = AtomicI32::new(0);

#[inline]
fn cpu_ptr() -> *const CSiftCpu {
    (&raw const sift_cpu).cast::<CSiftCpu>()
}

unsafe fn invoke_rebind(raw: *mut c_void) {
    if raw.is_null() {
        return;
    }
    let fn_ptr: unsafe extern "C" fn(*const CSiftCpu) =
        // SAFETY: only non-null `SiftDispatchRebind` pointers are stored in `REBINDS`.
        unsafe { *(&raw const raw).cast::<unsafe extern "C" fn(*const CSiftCpu)>() };
    // SAFETY: `cpu_ptr()` points to static `sift_cpu` with matching `CSiftCpu` layout.
    unsafe { fn_ptr(cpu_ptr()) };
}

/// Runs every registered rebind callback against the current `sift_cpu`.
pub fn run_rebinds() {
    let n = (NREBINDS.load(Ordering::Acquire).max(0) as usize).min(SIFT_MAX_REBINDS);
    for slot in &REBINDS[..n] {
        // SAFETY: every slot `< n` holds a valid `SiftDispatchRebind` function pointer.
        unsafe { invoke_rebind(slot.load(Ordering::Acquire)) };
    }
}

/// Registers a SIMD dispatch rebind callback and invokes it immediately (`sift_cpu_register`).
///
/// # Safety
/// `fn_cb` must be a valid function pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cpu_register(fn_cb: unsafe extern "C" fn(*const CSiftCpu)) {
    let idx = NREBINDS.load(Ordering::Acquire).max(0) as usize;
    if idx < SIFT_MAX_REBINDS {
        REBINDS[idx].store(fn_cb as *const () as *mut c_void, Ordering::Release);
        NREBINDS.store((idx + 1) as c_int, Ordering::Release);
    }
    // SAFETY: `cpu_ptr()` points to static `sift_cpu`.
    unsafe { fn_cb(cpu_ptr()) };
}

/// Returns the architecture-appropriate name for `level` (`sift_simd_level_name`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_simd_level_name(level: c_int) -> *const c_char {
    match level {
        ..=0 => c"scalar".as_ptr(),
        _ if cfg!(target_arch = "aarch64") => c"neon".as_ptr(),
        1 => c"avx2".as_ptr(),
        _ => c"avx512".as_ptr(),
    }
}
