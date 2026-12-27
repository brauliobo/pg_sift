//! Phase 0 smoke/selftest `extern "C"` entrypoints (`feature = "testing"`).

use core::ffi::c_void;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicU64, Ordering};
use std::panic;

use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::{Host, RelHandle, SiftError};

use sift_pg_base::c_host::CAbiHost;
use sift_pg_base::guard::run_ffi;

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

/// Exercises C -> Rust -> C roundtrip + baseline SWAR `popcount_u64`.
///
/// # Safety
/// `out` and `err` must be null or valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_roundtrip(
    x: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let f = || {
        // SAFETY: caller provides a valid writable `out` pointer (or null, checked below).
        let slot = unsafe { out.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_selftest_roundtrip: out pointer must not be null".to_owned(),
        })?;
        let pc = sift_simd::popcount_u64(x) as u64;
        *slot = x.wrapping_mul(3).wrapping_add(pc);
        Ok(())
    };
    // SAFETY: caller upholds `err` contract.
    unsafe { run_ffi(err, f) }
}

/// Intentionally panics inside `run_ffi` to prove `catch_unwind` converts a
/// Rust panic into `SiftStatus::ErrPanic` without crashing the host process.
///
/// # Safety
/// `err` must be null or a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_panic(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: caller upholds `err` contract.
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            panic!("intentional phase 0 selftest panic");
        })
    }
}

/// Invokes `sift_host_buf_read` on an out-of-range block so PostgreSQL raises
/// inside `SIFT_HOST_TRY`, returns a non-OK `SiftStatus`, unwinds Rust via `?`
/// (running `Drop`), and re-raises the original PG `ErrorData` in C.
///
/// # Safety
/// `rel` must be a valid host relation handle; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_host_err(
    rel: *mut HostRel,
    bad_blkno: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds `err` contract.
    unsafe {
        run_ffi(err, || {
            let _guard = UnwindGuard;
            let mut page = [0u8; SIFT_RS_BLCKSZ];
            CAbiHost.read_page(RelHandle::from_raw(rel), bad_blkno, &mut page)?;
            Ok(())
        })
    }
}

/// Allocates a heap-backed Rust handle owned by a host `MemoryContextCallback`.
///
/// # Safety
/// `err` must be null or a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_new(
    tag: u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut ptr: *mut c_void = core::ptr::null_mut();
    // SAFETY: caller upholds `err` contract.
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

/// Infallible destructor registered with `SiftRsOwned` (`MemoryContextCallback`).
///
/// # Safety
/// `ptr` must be null or a pointer returned by `sift_rs_selftest_handle_new`
/// that has not yet been dropped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_handle_drop(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ptr` was returned by `sift_rs_selftest_handle_new` and is
        // dropped at most once (enforced by `SiftRsOwned` idempotency).
        let _boxed = unsafe { Box::from_raw(ptr.cast::<SelftestHandle>()) };
        HANDLE_LIVE.fetch_sub(1, Ordering::Relaxed);
        HANDLE_DROPPED.fetch_add(1, Ordering::Relaxed);
    }));
}

/// Reads handle and RAII unwind-drop telemetry for SQL regression tests.
///
/// # Safety
/// Each non-null pointer must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_selftest_counts(
    live_out: *mut u64,
    dropped_out: *mut u64,
    unwind_drops_out: *mut u64,
) {
    // SAFETY: each non-null pointer is caller-owned writable storage.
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
