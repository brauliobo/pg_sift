use core::ffi::c_void;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::{Host, RelHandle, SiftError};
use sift_pg_base::c::CAbiHost;
use sift_pg_base::guard::run_ffi;
use std::panic;
static HANDLE_LIVE: AtomicU64 = AtomicU64::new(0);
static HANDLE_DROPPED: AtomicU64 = AtomicU64::new(0);
static UNWIND_DROPS: AtomicU64 = AtomicU64::new(0);
struct SelftestHandle {
    _tag: u64,
    _payload: Vec<u8>,
}
struct UnwindGuard;
impl Drop for UnwindGuard {
    fn drop(&mut self) {
        UNWIND_DROPS.fetch_add(1, Ordering::Relaxed);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_roundtrip(
    x: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let f = || {
            let slot = out.as_mut().ok_or_else(|| SiftError::InvalidParam {
                msg: "sift_rs_selftest_roundtrip: out pointer must not be null".to_owned(),
            })?;
            let pc = sift_simd::popcount_u64(x) as u64;
            *slot = x.wrapping_mul(3).wrapping_add(pc);
            Ok(())
        };
        run_ffi(err, f)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_panic(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            panic!("intentional phase 0 selftest panic");
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_host_err(
    rel: *mut HostRel,
    bad_blkno: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            let mut page = [0u8; SIFT_RS_BLCKSZ];
            CAbiHost.read_page(RelHandle::from_raw(rel), bad_blkno, &mut page)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_new(
    tag: u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut ptr: *mut c_void = core::ptr::null_mut();
    let st = unsafe {
        run_ffi(err, || {
            let payload = vec![(tag & 0xFF) as u8; 4096];
            let boxed = Box::new(SelftestHandle {
                _tag: tag,
                _payload: payload,
            });
            HANDLE_LIVE.fetch_add(1, Ordering::Relaxed);
            ptr = Box::into_raw(boxed).cast::<c_void>();
            Ok(())
        })
    };
    if st.is_ok() {
        ptr
    } else {
        core::ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_drop(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        let _boxed = unsafe { Box::from_raw(ptr.cast::<SelftestHandle>()) };
        HANDLE_LIVE.fetch_sub(1, Ordering::Relaxed);
        HANDLE_DROPPED.fetch_add(1, Ordering::Relaxed);
    }));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_counts(
    live_out: *mut u64,
    dropped_out: *mut u64,
    unwind_drops_out: *mut u64,
) {
    unsafe {
        if let Some(p) = live_out.as_mut() {
            *p = HANDLE_LIVE.load(Ordering::Relaxed);
        }
        if let Some(p) = dropped_out.as_mut() {
            *p = HANDLE_DROPPED.load(Ordering::Relaxed);
        }
        if let Some(p) = unwind_drops_out.as_mut() {
            *p = UNWIND_DROPS.load(Ordering::Relaxed);
        }
    }
}
#[unsafe(no_mangle)]
pub static sift_vtbl_sift_ffi_selftest: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    sift_rs_selftest_counts as *const ::core::ffi::c_void,
    sift_rs_selftest_handle_new as *const ::core::ffi::c_void,
    sift_rs_selftest_host_err as *const ::core::ffi::c_void,
    sift_rs_selftest_panic as *const ::core::ffi::c_void,
    sift_rs_selftest_roundtrip as *const ::core::ffi::c_void,
]);
