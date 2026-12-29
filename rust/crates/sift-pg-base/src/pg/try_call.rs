//! Single-frame `PG_TRY()` / `PG_CATCH()` wrapper for direct PostgreSQL C calls.
//!
//! Prefer wrapping an entire multi-step Rust operation in ONE [`pg_try_call`] rather
//! than per-call, and omit `pg_try_call` entirely for non-throwing PG functions and
//! `sift_pg_sys` struct field reads/writes.

use core::ffi::c_void as RawTryArg;
use core::mem::MaybeUninit;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

/// Executes `f` inside a single PostgreSQL `PG_TRY()` / `PG_CATCH()` frame.
///
/// If any PostgreSQL C function called inside `f` raises `ereport(ERROR)`, the C
/// `PG_CATCH` block captures it into `SiftErrBuf` and returns `Err(SiftError)`
/// instead of `siglongjmp`-ing across Rust frames.
///
/// # Safety
/// Code inside `f` must not hold live Rust values whose `Drop` impls must run if
/// PostgreSQL `siglongjmp`s on `ereport(ERROR)` (use plain data or PostgreSQL
/// memory-context allocations inside `f`).
pub unsafe fn pg_try_call<T, F: FnOnce() -> T>(f: F) -> Result<T, SiftError> {
    struct PgTryCallState<T, F> {
        func: Option<F>,
        out: MaybeUninit<T>,
    }
    unsafe extern "C" fn tramp<T, F: FnOnce() -> T>(arg: *mut RawTryArg) {
        // SAFETY: `arg` addresses the caller's live stack `PgTryCallState<T, F>` for the
        // duration of `sift_host_try_thunk`.
        let state = unsafe { &mut *arg.cast::<PgTryCallState<T, F>>() };
        if let Some(func) = state.func.take() {
            state.out.write(func());
        }
    }
    let mut state = PgTryCallState {
        func: Some(f),
        out: MaybeUninit::uninit(),
    };
    crate::guard::call_host(|eb| {
        // SAFETY: `tramp` consumes `state.func` at most once and writes `state.out`
        // before returning to `sift_host_try_thunk`.
        unsafe {
            crate::pg::externs::sift_host_try_thunk(
                tramp::<T, F>,
                (&raw mut state).cast(),
                eb as *mut SiftErrBuf,
            )
        }
    })?;
    // SAFETY: `call_host` returned `Ok(())`, which only happens when `tramp` ran to
    // completion and initialized `state.out`.
    Ok(unsafe { state.out.assume_init() })
}
