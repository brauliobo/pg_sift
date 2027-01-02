//! Single-frame `PG_TRY()` / `PG_CATCH()` wrapper for direct PostgreSQL C calls.
//!
//! Prefer wrapping an entire multi-step Rust operation in ONE [`pg_try_call`] rather
//! than per-call, and omit `pg_try_call` entirely for non-throwing PG functions and
//! `sift_pg_sys` struct field reads/writes.

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

/// Executes `f` inside a single PostgreSQL `PG_TRY()` / `PG_CATCH()` frame.
///
/// If any PostgreSQL C function called inside `f` raises `ereport(ERROR)`, the C
/// `PG_CATCH` block captures it into `SiftErrBuf` and returns `Err(SiftError)`
/// instead of `siglongjmp`-ing across Rust frames. A panic in `f` returns `Err` as well.
///
/// # Safety
/// Code inside `f` must not hold live Rust values whose `Drop` impls must run if
/// PostgreSQL `siglongjmp`s on `ereport(ERROR)` (use plain data or PostgreSQL
/// memory-context allocations inside `f`).
pub unsafe fn pg_try_call<T, F: FnOnce() -> T>(f: F) -> Result<T, SiftError> {
    // SAFETY: `sift_host_try_thunk` calls its trampoline once; the caller upholds the rest.
    unsafe { crate::guard::try_result(crate::pg::externs::sift_host_try_thunk, f) }
}

/// Executes `f` inside a single PostgreSQL `PG_TRY()` / `PG_CATCH()` frame,
/// writing any caught error into `err` and returning [`sift_abi::SiftStatus`].
///
/// # Safety
/// Same as [`pg_try_call`]: `f` must not hold live values with non-trivial `Drop`
/// across a throwing PG call, and `err` must be a valid writable `SiftErrBuf`.
#[inline]
pub unsafe fn pg_try_eb<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> sift_abi::SiftStatus {
    // SAFETY: as `pg_try_call`, with the caller's `err`.
    unsafe { crate::guard::try_in_frame(crate::pg::externs::sift_host_try_thunk, err, f, |st| st) }
        .err()
        .unwrap_or(sift_abi::SiftStatus::Ok)
}

/// Executes `f` inside `PG_TRY()` / `PG_CATCH()`, returning `(SiftStatus, T)` with `default` on error.
///
/// # Safety
/// Same as [`pg_try_eb`].
#[inline]
pub unsafe fn pg_try_eb_or<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, default: T, f: F) -> (sift_abi::SiftStatus, T) {
    // SAFETY: as `pg_try_eb`.
    match unsafe { crate::guard::try_in_frame(crate::pg::externs::sift_host_try_thunk, err, f, |st| st) } {
        Ok(out) => (sift_abi::SiftStatus::Ok, out),
        Err(st) => (st, default),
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
    // SAFETY: the caller vouches for `cx`, `err` and `f`; the context that was current comes back.
    unsafe {
        let prev = (!cx.is_null()).then(|| crate::pg::mcxt_switch(cx));
        let (_, val) = pg_try_eb_or(err, fallback, f);
        if let Some(prev) = prev {
            crate::pg::mcxt_switch(prev);
        }
        val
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

/// Generates compact `unsafe fn name(args...) -> Result<Ret, SiftError>` (or safe `fn` with `safe`)
/// wrappers backed by [`pg_try_call`].
#[macro_export]
macro_rules! pg_try_res_fns {
    (@one [$($unsafety:tt)?] $(#[$meta:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;) => {
        $(#[$meta])*
        #[inline]
        #[allow(unused_braces)]
        $vis $($unsafety)? fn $name($($arg: $ty),*) -> Result<$ret, sift_host::SiftError> {
            unsafe { $crate::pg::pg_try_call(|| $body) }
        }
    };
    () => {};
    ($(#[$meta:meta])* $vis:vis safe $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; $($rest:tt)*) => {
        $crate::pg_try_res_fns!(@one [] $(#[$meta])* $vis $name($($arg: $ty),*) -> $ret => $body;);
        $crate::pg_try_res_fns!($($rest)*);
    };
    ($(#[$meta:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; $($rest:tt)*) => {
        $crate::pg_try_res_fns!(@one [unsafe] $(#[$meta])* $vis $name($($arg: $ty),*) -> $ret => $body;);
        $crate::pg_try_res_fns!($($rest)*);
    };
}

/// Generates compact non-throwing `unsafe fn name(args...) -> Ret` (or safe `fn` with `safe`) wrappers.
#[macro_export]
macro_rules! pg_plain_fns {
    (@one [$($unsafety:tt)?] $(#[$meta:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;) => {
        $(#[$meta])*
        #[inline]
        #[allow(unused_braces)]
        $vis $($unsafety)? fn $name($($arg: $ty),*) -> $ret {
            unsafe { $body }
        }
    };
    () => {};
    ($(#[$meta:meta])* $vis:vis safe $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; $($rest:tt)*) => {
        $crate::pg_plain_fns!(@one [] $(#[$meta])* $vis $name($($arg: $ty),*) -> $ret => $body;);
        $crate::pg_plain_fns!($($rest)*);
    };
    ($(#[$meta:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr; $($rest:tt)*) => {
        $crate::pg_plain_fns!(@one [unsafe] $(#[$meta])* $vis $name($($arg: $ty),*) -> $ret => $body;);
        $crate::pg_plain_fns!($($rest)*);
    };
}
