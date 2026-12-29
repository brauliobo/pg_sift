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

/// Executes `f` inside a single PostgreSQL `PG_TRY()` / `PG_CATCH()` frame,
/// writing any caught error into `err` and returning [`sift_abi::SiftStatus`].
///
/// # Safety
/// Same as [`pg_try_call`]: `f` must not hold live values with non-trivial `Drop`
/// across a throwing PG call, and `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub unsafe fn pg_try_eb<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> sift_abi::SiftStatus {
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut RawTryArg) {
        // SAFETY: `arg` addresses the caller's live stack `Option<F>` during `sift_host_try_thunk`.
        if let Some(func) = unsafe { &mut *arg.cast::<Option<F>>() }.take() {
            func();
        }
    }
    let mut slot = Some(f);
    // SAFETY: `sift_host_try_thunk` invokes `tramp` inside `PG_TRY`/`PG_CATCH` and writes `err`.
    unsafe { crate::pg::externs::sift_host_try_thunk(tramp::<F>, (&raw mut slot).cast(), err) }
}

/// Executes `f` inside `PG_TRY()` / `PG_CATCH()`, returning `(SiftStatus, T)` with `default` on error.
///
/// # Safety
/// Same as [`pg_try_eb`].
#[inline]
pub unsafe fn pg_try_eb_or<T, F: FnOnce() -> T>(
    err: *mut SiftErrBuf,
    default: T,
    f: F,
) -> (sift_abi::SiftStatus, T) {
    let mut out = MaybeUninit::<T>::uninit();
    let st = unsafe {
        pg_try_eb(err, || {
            out.write(f());
        })
    };
    if st == sift_abi::SiftStatus::Ok {
        (st, unsafe { out.assume_init() })
    } else {
        (st, default)
    }
}

/// Switches `CurrentMemoryContext` to `cx` (when non-null), runs `f` inside `PG_TRY()`,
/// and returns its value on `Ok` or `fallback` on error.
///
/// # Safety
/// Same as [`pg_try_eb`]; `cx` must be null or a valid `MemoryContext`.
#[inline]
pub unsafe fn pg_try_in_mcxt_or<T, F: FnOnce() -> T>(
    cx: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
    fallback: T,
    f: F,
) -> T {
    let prev = if cx.is_null() {
        core::ptr::null_mut()
    } else {
        unsafe { crate::pg::mcxt_switch(cx) }
    };
    let (_, val) = unsafe { pg_try_eb_or(err, fallback, f) };
    if !cx.is_null() {
        unsafe { crate::pg::mcxt_switch(prev) };
    }
    val
}

/// Executes `f` inside `PG_TRY()` / `PG_CATCH()`, writing its result into `out` on success
/// or `default` on error.
///
/// # Safety
/// Same as [`pg_try_call`].
#[inline]
pub unsafe fn pg_try_out<T, F: FnOnce() -> T>(
    out: &mut T,
    default: T,
    f: F,
) -> Result<(), SiftError> {
    match unsafe { pg_try_call(f) } {
        Ok(v) => {
            *out = v;
            Ok(())
        }
        Err(e) => {
            *out = default;
            Err(e)
        }
    }
}

/// Generates compact `unsafe fn name(args..., err: *mut SiftErrBuf) -> SiftStatus` wrappers
/// backed by [`pg_try_eb`].
#[macro_export]
macro_rules! pg_try_status_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[inline]
            #[allow(unused_braces)]
            $vis unsafe fn $name($($arg: $ty,)* err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus {
                unsafe { $crate::pg::pg_try_eb(err, || { $body; }) }
            }
        )*
    };
}

/// Generates compact `unsafe fn name(args..., err: *mut SiftErrBuf) -> (SiftStatus, Ret)` wrappers
/// backed by [`pg_try_eb_or`].
#[macro_export]
macro_rules! pg_try_eb_pair_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> ($ret:ty, $def:expr) => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[inline]
            #[allow(unused_braces)]
            $vis unsafe fn $name($($arg: $ty,)* err: *mut sift_abi::SiftErrBuf) -> (sift_abi::SiftStatus, $ret) {
                unsafe { $crate::pg::pg_try_eb_or(err, $def, || $body) }
            }
        )*
    };
}

/// Generates compact `unsafe fn name(args...) -> Result<Ret, SiftError>` wrappers
/// backed by [`pg_try_call`].
#[macro_export]
macro_rules! pg_try_res_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[inline]
            #[allow(unused_braces)]
            $vis unsafe fn $name($($arg: $ty),*) -> Result<$ret, sift_host::SiftError> {
                unsafe { $crate::pg::pg_try_call(|| $body) }
            }
        )*
    };
}

/// Generates compact non-throwing `unsafe fn name(args...) -> Ret` wrappers.
#[macro_export]
macro_rules! pg_plain_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            #[inline]
            #[allow(unused_braces)]
            $vis unsafe fn $name($($arg: $ty),*) -> $ret {
                unsafe { $body }
            }
        )*
    };
}
