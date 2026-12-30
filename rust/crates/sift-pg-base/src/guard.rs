//! `catch_unwind` FFI guard and panic hook.
//!
//! Guarantees that no Rust panic ever unwinds across an `extern "C"` boundary
//! into PostgreSQL, SQLite, or MariaDB.

use core::any::Any;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::{CStr, c_char, c_void};
use core::panic::AssertUnwindSafe;
use std::panic;
use std::sync::Once;

use crate::callback::{Callback, HostCallback};
use sift_abi::SiftErrBuf;
#[cfg(feature = "host-pg")]
use sift_abi::SiftErrBufUninit;
pub use sift_abi::SiftStatus;
use sift_host::SiftError;

static PANIC_HOOK_ONCE: Once = Once::new();

thread_local! {
    static LAST_PANIC: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Installs the process-wide panic hook once during `sift_rs_init()`.
///
/// Captures panic payload and file:line into thread-local storage without
/// writing unstructured noise to the host's stderr.
pub fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        panic::set_hook(Box::new(|info| {
            let mut out = String::with_capacity(192);
            if let Some(loc) = info.location() {
                use core::fmt::Write;
                let _ = write!(out, "{}:{}: ", loc.file(), loc.line());
            }
            if let Some(s) = info.payload().downcast_ref::<&str>() {
                out.push_str(s);
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                out.push_str(s);
            } else {
                out.push_str("rust panic");
            }
            LAST_PANIC.with(|cell| {
                if let Ok(mut buf) = cell.try_borrow_mut() {
                    buf.clear();
                    buf.push_str(&out);
                }
            });
        }));
    });
}

/// Non-generic core of [`run_ffi`] so `catch_unwind` and error-reporting glue
/// are monomorphized once across the workspace without emitting vtables.
///
/// # Safety
/// - `err_out` must be null or a valid, writable, properly aligned `*mut SiftErrBuf`.
/// - `call(data)` must be valid to invoke once.
#[inline(never)]
pub unsafe fn run_ffi_raw(
    err_out: *mut SiftErrBuf,
    data: *mut u8,
    call: unsafe fn(*mut u8) -> Result<(), SiftError>,
) -> SiftStatus {
    // SAFETY: guaranteed by `run_ffi_raw`'s safety contract.
    unsafe {
        match panic::catch_unwind(AssertUnwindSafe(|| call(data))) {
            Ok(Ok(())) => SiftStatus::Ok,
            Ok(Err(e)) => report_error(err_out, e),
            Err(payload) => report_panic(err_out, payload),
        }
    }
}

/// Executes `f` inside `catch_unwind`, translating `Result<(), SiftError>` and
/// panics into `(SiftStatus, SiftErrBuf)`.
///
/// # Safety
/// `err_out` must be either null or a valid, writable, properly aligned
/// `*mut SiftErrBuf` for the duration of this call.
#[inline]
pub unsafe fn run_ffi<F>(err_out: *mut SiftErrBuf, f: F) -> SiftStatus
where
    F: FnOnce() -> Result<(), SiftError>,
{
    unsafe fn invoke<F: FnOnce() -> Result<(), SiftError>>(data: *mut u8) -> Result<(), SiftError> {
        // SAFETY: `data` points to an initialized, aligned `ManuallyDrop<F>` invoked at most once.
        let func = unsafe {
            core::mem::ManuallyDrop::take(&mut *data.cast::<core::mem::ManuallyDrop<F>>())
        };
        func()
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: `f` is read and consumed exactly once by `invoke::<F>` inside `run_ffi_raw`.
    unsafe { run_ffi_raw(err_out, (&raw mut f).cast::<u8>(), invoke::<F>) }
}

/// C function that calls `tramp(arg)` inside a `PG_TRY()` frame and stores a PostgreSQL error in `err`.
pub type TryEntry = unsafe extern "C" fn(
    tramp: HostCallback,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Runs `f` through the C try frame `enter`. A panic in `f` unwinds and drops its values below the
/// `extern "C"` boundary, `enter` returns normally, and the panic becomes [`SiftStatus::ErrPanic`] in `err`.
///
/// # Safety
/// `err` must be null or a valid, writable `SiftErrBuf`, and `enter` must call its trampoline at most once.
/// `f` must not hold values that need `Drop` across a PostgreSQL call that can throw.
pub unsafe fn try_in_frame<T, F: FnOnce() -> T>(
    enter: TryEntry,
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, Option<T>) {
    struct Call<T, F> {
        func: Option<F>,
        out: Option<std::thread::Result<T>>,
    }
    unsafe extern "C" fn tramp<T, F: FnOnce() -> T>(arg: *mut c_void) {
        // SAFETY: `arg` is the `Call<T, F>` on the stack of `try_in_frame`, which outlives `enter`.
        unsafe {
            Callback::<Call<T, F>>::invoke(arg, |call| {
                call.out = call
                    .func
                    .take()
                    .map(|func| panic::catch_unwind(AssertUnwindSafe(func)));
            });
        }
    }
    let mut call = Call {
        func: Some(f),
        out: None,
    };
    // SAFETY: `tramp::<T, F>` matches `call`, and the caller upholds the contracts of `enter` and `err`.
    unsafe {
        let st = enter(tramp::<T, F>, Callback::new(&mut call).as_arg(), err);
        match call.out {
            Some(Ok(value)) if st.is_ok() => (st, Some(value)),
            Some(Err(payload)) if st.is_ok() => (report_panic(err, payload), None),
            _ => (st, None),
        }
    }
}

/// [`try_in_frame`] with a leased error buffer.
///
/// # Safety
/// As [`try_in_frame`].
pub unsafe fn try_result<T, F: FnOnce() -> T>(enter: TryEntry, f: F) -> Result<T, SiftError> {
    let mut out = None;
    call_host(|eb| {
        // SAFETY: `eb` is leased for this call and the caller upholds the rest of the contract.
        let (st, value) = unsafe { try_in_frame(enter, eb, f) };
        out = value;
        st
    })?;
    out.ok_or_else(|| SiftError::invariant("a try frame returned without calling its function"))
}

/// # Safety
/// `err_out` must be null or a valid, writable `SiftErrBuf`.
#[cold]
#[inline(never)]
unsafe fn report_error(err_out: *mut SiftErrBuf, e: SiftError) -> SiftStatus {
    // SAFETY: caller upholds `err_out` contract.
    unsafe { write_error(err_out, &e) }
}

/// Generates compact raw-pointer byte-offset accessor functions for opaque C structs.
#[macro_export]
macro_rules! ptr_field_accessors {
    ($( $vis:vis fn $name:ident ( $p:ident : *mut $base:ty ) -> *mut $ty:ty = @$off:expr ; )*) => {
        $(
            #[inline]
            $vis fn $name($p: *mut $base) -> *mut $ty {
                // SAFETY: caller guarantees `$p` is valid for byte offset `$off`.
                unsafe { $p.byte_add($off).cast() }
            }
        )*
    };
    (val; $( $vis:vis fn $name:ident ( $p:ident : *const $base:ty ) -> $ty:ty = @$off:expr ; )*) => {
        $(
            #[inline]
            $vis fn $name($p: *const $base) -> $ty {
                // SAFETY: caller guarantees `$p` is valid for byte offset `$off`.
                unsafe { *$p.byte_add($off).cast() }
            }
        )*
    };
}

/// Frees `p` via `sift_host_free` if non-null.
///
/// # Safety
/// `p` must be null or a valid host-allocated pointer.
#[inline]
pub unsafe fn free_opt<T>(p: *mut T) {
    if !p.is_null() {
        // SAFETY: caller upholds `p` allocation contract.
        unsafe { crate::c::sift_host_free(p) };
    }
}

/// Reclaims a `Box<T>` previously leaked via `Box::into_raw`, returning `None` if `p` is null.
///
/// # Safety
/// When `p` is non-null, it must have been produced by `Box::into_raw` for `T`
/// and must not be reclaimed or dereferenced again after this call.
#[inline]
pub unsafe fn take_raw_box<T: ?Sized>(p: *mut T) -> Option<Box<T>> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `p` came from `Box::into_raw::<T>` and is uniquely owned.
        Some(unsafe { Box::from_raw(p) })
    }
}

/// Replaces `*slot` with null and reclaims the `Box<T>` it pointed to, returning `None` if null.
///
/// # Safety
/// When `*slot` is non-null and aligned, it must have been produced by `Box::into_raw` for `T`
/// and must not have another owning alias.
#[inline]
pub unsafe fn take_raw_box_opt<T>(slot: &mut *mut T) -> Option<Box<T>> {
    let p = core::mem::replace(slot, core::ptr::null_mut());
    if p.is_null() || !p.is_aligned() {
        return None;
    }
    // SAFETY: caller guarantees `p` came from `Box::into_raw::<T>` and is uniquely owned.
    unsafe { take_raw_box(p) }
}

/// Drops a `Box<T>` previously leaked via `Box::into_raw` (no-op if null).
///
/// Catches any panic in `T::drop` so destructors invoked from `extern "C"`
/// callbacks never unwind across the FFI boundary.
///
/// # Safety
/// When `p` is non-null, it must have been produced by `Box::into_raw` for `T`
/// and must not be dropped or dereferenced again after this call.
#[inline]
pub unsafe fn drop_raw_box<T: ?Sized>(p: *mut T) {
    if !p.is_null() {
        // SAFETY: caller upholds `take_raw_box` ownership contract.
        crate::ffi_catch_or!((), drop(unsafe { take_raw_box(p) }));
    }
}

/// Atomically clears `*slot` to null and drops the `Box<T>` it pointed to (no-op if null),
/// making double-free structurally impossible.
///
/// # Safety
/// When `*slot` is non-null and aligned, it must have been produced by `Box::into_raw` for `T`
/// and must not have another owning alias.
#[inline]
pub unsafe fn drop_raw_box_opt<T>(slot: &mut *mut T) {
    let p = core::mem::replace(slot, core::ptr::null_mut());
    if !p.is_null() && p.is_aligned() {
        // SAFETY: caller upholds `drop_raw_box` ownership contract.
        unsafe { drop_raw_box(p) };
    }
}

/// Allocates a heap-resident fixed-size array `Box<[T; N]>` directly on the heap
/// without staging `[T; N]` on the stack.
pub fn boxed_array<T, const N: usize>(mut init: impl FnMut() -> T) -> Box<[T; N]> {
    let mut v = Vec::with_capacity(N);
    for _ in 0..N {
        v.push(init());
    }
    match v.into_boxed_slice().try_into() {
        Ok(b) => b,
        Err(_) => diverge_abort("boxed_array"),
    }
}

/// Initializes an optional output slot without dropping its previous contents.
///
/// # Safety
/// A non-null, aligned `out` must be writable for one `T`.
#[inline]
pub unsafe fn write_opt<T>(out: *mut T, val: T) {
    if !out.is_null() && out.is_aligned() {
        // SAFETY: caller upholds `out` contract.
        unsafe { out.write(val) };
    }
}

/// Writes `e` into `err_out` (if non-null) and returns its `SiftStatus`.
///
/// # Safety
/// `err_out` must be null or a valid, writable `SiftErrBuf`.
#[cold]
#[inline(never)]
pub unsafe fn write_error(err_out: *mut SiftErrBuf, e: &SiftError) -> SiftStatus {
    // SAFETY: caller upholds `err_out` contract.
    if let Some(eb) = unsafe { err_out.as_mut() } {
        e.write_to_buf(eb);
    }
    e.status()
}

/// Checks a `(SiftStatus, &SiftErrBuf)` pair from a host call, returning `Ok(())`
/// for `SiftStatus::Ok` or `Err(err_from_buf(st, eb))` otherwise.
#[inline]
pub fn check_status(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    st.into_result().map_err(|err| err_from_buf(err, eb))
}

/// Translates `Result<(), SiftError>` into `SiftStatus`, writing any error into
/// `err_out` (if non-null).
///
/// # Safety
/// `err_out` must be null or a valid, writable, properly aligned `*mut SiftErrBuf`.
#[inline]
pub unsafe fn result_to_status(
    err_out: *mut SiftErrBuf,
    res: Result<(), SiftError>,
) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        // SAFETY: caller upholds `err_out` contract.
        Err(e) => unsafe { write_error(err_out, &e) },
    }
}

/// Translates `Result<T, SiftError>` into `SiftStatus`, writing the `Ok` value into
/// `out` (if non-null and aligned) or the `Err` into `err_out` (if non-null).
///
/// # Safety
/// - `out` must be null or a valid, aligned, writable pointer to `T`.
/// - `err_out` must be null or a valid, writable, properly aligned `*mut SiftErrBuf`.
#[inline]
pub unsafe fn status_out<T>(
    res: Result<T, SiftError>,
    out: *mut T,
    err_out: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds `out` and `err_out` contracts; `write_opt` checks null & alignment.
    unsafe {
        match res {
            Ok(val) => {
                write_opt(out, val);
                SiftStatus::Ok
            }
            Err(e) => write_error(err_out, &e),
        }
    }
}

pub use crate::pg::error::check_interrupts;

/// # Safety
/// `err_out` must be null or a valid, writable `SiftErrBuf`.
#[cold]
#[inline(never)]
pub(crate) unsafe fn report_panic(
    err_out: *mut SiftErrBuf,
    _payload: Box<dyn Any + Send>,
) -> SiftStatus {
    LAST_PANIC.with(|cell| {
        let borrow = cell.try_borrow().ok();
        let text = match borrow.as_deref() {
            Some(msg) if !msg.is_empty() => msg.as_str(),
            _ => "unexpected rust panic",
        };
        // SAFETY: caller upholds `err_out` contract.
        if let Some(eb) = unsafe { err_out.as_mut() } {
            eb.set(SiftStatus::ErrPanic, text, "", "");
        }
    });
    SiftStatus::ErrPanic
}

/// Converts a non-Ok `(SiftStatus, SiftErrBuf)` from a C host callback into [`SiftError`].
#[cold]
#[inline(never)]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    match st {
        SiftStatus::ErrArenaFull => SiftError::new(sift_host::SiftErrorKind::ArenaFull {
            requested: eb.arg0,
            remaining: eb.arg1,
        }),
        _ => SiftError::from_err_buf(st, eb),
    }
}

/// Materializes a fully-initialized `SiftErrBuf` from a `SiftErrBufUninit` on
/// the cold error path by copying only the initialized header and written
/// string prefixes (`0..len`), so uninitialized payload bytes are never read.
///
/// # Safety
/// The C callback that produced a non-`Ok` status must have initialized at
/// least `eb.msg_len` bytes of `eb.msg`, `eb.detail_len` bytes of `eb.detail`,
/// and `eb.hint_len` bytes of `eb.hint` (or left the lengths at 0).
#[cfg(feature = "host-pg")]
#[cold]
#[inline(never)]
pub unsafe fn err_from_uninit(st: SiftStatus, eb: &SiftErrBufUninit) -> SiftError {
    let mut full = SiftErrBuf::zero();
    full.status = eb.status;
    full.arg0 = eb.arg0;
    full.arg1 = eb.arg1;
    let copy_part = |dst: &mut [u8], src: &[core::mem::MaybeUninit<u8>], len: u32| -> u32 {
        let n = (len as usize).min(dst.len().saturating_sub(1));
        if n > 0 {
            // SAFETY: caller guarantees `src[..n]` was written by the C error path.
            unsafe {
                copy_opt(src.as_ptr().cast::<u8>(), dst.as_mut_ptr(), n);
            }
            dst[n] = 0;
        }
        n as u32
    };
    full.msg_len = copy_part(&mut full.msg, &eb.msg, eb.msg_len);
    full.detail_len = copy_part(&mut full.detail, &eb.detail, eb.detail_len);
    full.hint_len = copy_part(&mut full.hint, &eb.hint, eb.hint_len);
    err_from_buf(st, &full)
}

const HOST_ERR_POOL_DEPTH: usize = 64;

struct HostErrPool {
    depth: Cell<usize>,
    bufs: [UnsafeCell<SiftErrBuf>; HOST_ERR_POOL_DEPTH],
}

impl HostErrPool {
    const fn new() -> Self {
        Self {
            depth: Cell::new(0),
            bufs: [const { UnsafeCell::new(SiftErrBuf::zero()) }; HOST_ERR_POOL_DEPTH],
        }
    }
}

#[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
// SAFETY: Production PostgreSQL call_host callbacks (SIFT_HOST_TRY -> PG C API) run strictly
// on the single backend thread; `testing` builds (including multi-threaded `test/unit` TSan)
// use `thread_local!` below.
unsafe impl Sync for HostErrPool {}

#[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
static HOST_ERR_POOL: HostErrPool = HostErrPool::new();

#[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
thread_local! {
    static HOST_ERR_POOL: HostErrPool = const { HostErrPool::new() };
}

#[cold]
#[inline(never)]
fn alloc_overflow_err_buf() -> Box<SiftErrBuf> {
    Box::<SiftErrBuf>::default()
}

/// For pointer outputs, assign through `*out = ptr` to update the slot.
#[inline]
pub fn result_out<T>(
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), SiftError>,
) -> Result<T, SiftError> {
    f(&mut out)?;
    Ok(out)
}

/// For pointer outputs, pass `out` directly to a `*mut *mut T` parameter.
#[inline]
pub fn host_out<T>(
    mut output: T,
    call: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus,
) -> Result<T, SiftError> {
    call_host(|err| call(&mut output, err))?;
    Ok(output)
}

/// Calls a status-returning host function with a trailing error buffer.
/// Arguments are evaluated once, inside the same buffer lease as the call.
#[macro_export]
macro_rules! host_result {
    ($($call:ident)::+($($arg:expr),* $(,)?)) => {
        $crate::guard::call_host(|err| $($call)::+($($arg,)* err))
    };
    (($callee:expr)($($arg:expr),* $(,)?)) => {
        $crate::guard::call_host(|err| ($callee)($($arg,)* err))
    };
    ($recv:ident.$method:ident($($arg:expr),* $(,)?)) => {
        $crate::guard::call_host(|err| $recv.$method($($arg,)* err))
    };
}

struct ErrBufLease(*mut SiftErrBuf);

impl ErrBufLease {
    #[inline]
    fn acquire() -> Self {
        Self(acquire_err_buf())
    }

    #[inline]
    fn finish(self, st: SiftStatus) -> Result<(), SiftError> {
        let eb = self.0;
        core::mem::forget(self);
        // SAFETY: `eb` was returned by the matching `acquire_err_buf`.
        unsafe { release_err_buf(eb, st) }
    }
}

impl Drop for ErrBufLease {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by the matching `acquire_err_buf` and is
        // exclusively leased until `release_err_buf` returns it to the pool.
        unsafe {
            (*self.0).clear_header();
            let _ = release_err_buf(self.0, SiftStatus::Ok);
        }
    }
}

/// Reentrant callbacks borrow distinct error buffers until the outer call returns.
#[inline]
pub fn call_host(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let lease = ErrBufLease::acquire();
    // SAFETY: `ErrBufLease::acquire` returns a valid, exclusively leased `SiftErrBuf`.
    let st = f(unsafe { &mut *lease.0 });
    lease.finish(st)
}

#[inline]
fn acquire_err_buf() -> *mut SiftErrBuf {
    #[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
    return HOST_ERR_POOL.acquire();
    #[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
    HOST_ERR_POOL.with(HostErrPool::acquire)
}

/// # Safety
/// `eb` must be the pointer returned by the matching [`acquire_err_buf`] call.
#[inline]
unsafe fn release_err_buf(eb: *mut SiftErrBuf, st: SiftStatus) -> Result<(), SiftError> {
    #[cfg(all(feature = "host-pg", not(feature = "testing"), not(test)))]
    return unsafe { HOST_ERR_POOL.release(eb, st) };
    #[cfg(any(not(feature = "host-pg"), feature = "testing", test))]
    HOST_ERR_POOL.with(|pool| unsafe { pool.release(eb, st) })
}

#[cfg(feature = "host-pg")]
#[cold]
#[inline(never)]
unsafe fn pg_call_raise_cold(frame: *mut u8, st: SiftStatus, lease: ErrBufLease) -> ! {
    // SAFETY: `lease.0` is valid and exclusively leased; copy out, clear, and release
    // the pool slot before `sift_pg_raise_status` longjmps out of Rust.
    let raised = unsafe {
        let eb = &mut *lease.0;
        let copy = *eb;
        eb.clear_header();
        copy
    };
    let _ = lease.finish(SiftStatus::Ok);
    // SAFETY: caller popped frame and dropped all Rust locals; `sift_pg_raise_status` diverges.
    unsafe { crate::pg::externs::sift_pg_raise_status(frame.cast(), st, &raised) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_call_with_err_buf(
    frame: *mut crate::pg::frame::CSiftFfiFrame,
    rel: *mut sift_abi::HostRel,
    data: *mut u8,
    call: unsafe fn(*mut u8, &mut SiftErrBuf) -> SiftStatus,
) {
    let lease = ErrBufLease::acquire();
    // SAFETY: pushes and pops the stack `SiftFfiFrame` around `call` with an exclusively leased `SiftErrBuf`.
    let st = unsafe {
        crate::pg::frame::sift_ffi_frame_push(frame, rel);
        let st = call(data, &mut *lease.0);
        crate::pg::frame::sift_ffi_frame_pop(frame);
        st
    };
    if st == SiftStatus::Ok {
        let _ = lease.finish(SiftStatus::Ok);
        return;
    }
    // SAFETY: `call` has returned and frame is popped; raises PG error after releasing lease.
    unsafe { pg_call_raise_cold(frame.cast::<u8>(), st, lease) }
}

#[cold]
#[inline(never)]
fn host_try_err_and_clear(st: SiftStatus, eb: &mut SiftErrBuf) -> SiftError {
    let err = err_from_buf(st, eb);
    eb.clear_header();
    err
}

#[cold]
#[inline(never)]
unsafe fn release_overflow_err_buf(eb: *mut SiftErrBuf, st: SiftStatus) -> Result<(), SiftError> {
    // SAFETY: `eb` was allocated via `Box::into_raw(alloc_overflow_err_buf())`.
    let eb = unsafe { Box::from_raw(eb) };
    if st.is_ok() {
        Ok(())
    } else {
        Err(err_from_buf(st, &eb))
    }
}

impl HostErrPool {
    #[inline]
    fn acquire(&self) -> *mut SiftErrBuf {
        let depth = self.depth.get();
        match self.bufs.get(depth) {
            Some(slot) => {
                self.depth.set(depth + 1);
                slot.get()
            }
            None => Box::into_raw(alloc_overflow_err_buf()),
        }
    }

    /// # Safety
    /// `eb` must be the pointer returned by the matching [`Self::acquire`] call.
    #[inline]
    unsafe fn release(&self, eb: *mut SiftErrBuf, st: SiftStatus) -> Result<(), SiftError> {
        let depth = self.depth.get();
        if depth > 0 {
            let prev = depth - 1;
            if let Some(slot) = self.bufs.get(prev)
                && core::ptr::eq(eb, slot.get())
            {
                self.depth.set(prev);
                if st.is_ok() {
                    return Ok(());
                }
                // SAFETY: `eb` is the leased pool slot for this depth.
                return Err(host_try_err_and_clear(st, unsafe { &mut *eb }));
            }
        }
        // SAFETY: fallback handles out-of-order release or heap-allocated overflow buffer.
        unsafe { self.release_slow(eb, st) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn release_slow(&self, eb: *mut SiftErrBuf, st: SiftStatus) -> Result<(), SiftError> {
        let base = self.bufs.as_ptr().addr();
        let size = core::mem::size_of_val(&self.bufs);
        let addr = eb.addr();
        if addr >= base && addr < base + size {
            let idx = (addr - base) / core::mem::size_of::<UnsafeCell<SiftErrBuf>>();
            self.depth.set(idx);
            if st.is_ok() {
                Ok(())
            } else {
                // SAFETY: `eb` is the leased pool slot for this depth.
                Err(host_try_err_and_clear(st, unsafe { &mut *eb }))
            }
        } else {
            // SAFETY: `eb` is outside `self.bufs`, so it was heap-allocated in `acquire`.
            unsafe { release_overflow_err_buf(eb, st) }
        }
    }
}

/// Runs a single `SIFT_HOST_TRY` callback inside `run_ffi`, forwarding errors to `err_out`.
///
/// # Safety
/// `err_out` must be null or a valid, writable `SiftErrBuf`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn run_host_try(
    err_out: *mut SiftErrBuf,
    f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus,
) -> SiftStatus {
    // SAFETY: caller upholds `err_out` contract.
    unsafe { run_ffi(err_out, || call_host(f)) }
}

/// Extracts a required C callback pointer, returning an invariant error if null.
#[inline]
pub fn require_cb<F>(cb: Option<F>, name: &'static str) -> Result<F, SiftError> {
    cb.ok_or_else(|| missing_cb_err(name))
}

#[cold]
#[inline(never)]
fn missing_cb_err(name: &'static str) -> SiftError {
    SiftError::invariant(format!("missing required C callback: {name}"))
}

/// Terminates the process if a diverging PostgreSQL error call unexpectedly
/// returns, preventing a Rust panic from unwinding across an `extern "C"` boundary.
#[cold]
#[inline(never)]
pub fn diverge_abort(context: &'static str) -> ! {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "sift fatal: diverging call `{context}` returned unexpectedly"
    );
    std::process::abort()
}

/// Converts a nullable `(ptr, len)` pair into an immutable slice (`&[]` if null, zero-length,
/// misaligned, or exceeding `isize::MAX` bytes).
///
/// # Safety
/// When `len > 0 && !ptr.is_null()`, `ptr` must be valid for `len` readable `T` elements.
#[inline]
pub unsafe fn opt_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0
        || ptr.is_null()
        || !ptr.is_aligned()
        || len.saturating_mul(core::mem::size_of::<T>()) > isize::MAX as usize
    {
        &[]
    } else {
        // SAFETY: `ptr` is non-null, aligned for `T`, `len > 0`, byte size <= `isize::MAX`,
        // and caller guarantees `ptr` holds `len` valid readable elements.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Converts a nullable `(ptr, len)` pair into a mutable slice (`&mut []` if null, zero-length,
/// misaligned, or exceeding `isize::MAX` bytes).
///
/// # Safety
/// Accepted ranges must contain initialized elements exclusively accessible for `'a`.
/// Use `MaybeUninit<T>` for uninitialized storage.
#[inline]
pub unsafe fn opt_slice_mut<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    if len == 0
        || ptr.is_null()
        || !ptr.is_aligned()
        || len.saturating_mul(core::mem::size_of::<T>()) > isize::MAX as usize
    {
        &mut []
    } else {
        // SAFETY: `ptr` is non-null, aligned for `T`, `len > 0`, byte size <= `isize::MAX`,
        // and caller guarantees `ptr` holds `len` valid writable elements.
        unsafe { core::slice::from_raw_parts_mut(ptr, len) }
    }
}

/// Initializes a host output buffer from a Rust slice.
///
/// # Safety
/// For nonempty input with non-null `dst`, `dst` must be aligned and exclusively writable for `src.len()` elements.
#[inline]
pub unsafe fn write_slice<T: Copy>(dst: *mut T, src: &[T]) {
    if !src.is_empty() && !dst.is_null() {
        // SAFETY: the caller supplies storage, which need not be initialized.
        unsafe { copy_opt(src.as_ptr(), dst, src.len()) };
    }
}

/// # Safety
/// When `dst` is non-null, it must be exclusively writable for `src.len()` bytes and a trailing NUL.
#[inline]
pub unsafe fn write_cstr(dst: *mut u8, src: &[u8]) {
    if dst.is_null() {
        return;
    }
    let Some(total) = src.len().checked_add(1) else {
        return;
    };
    if total > isize::MAX as usize {
        return;
    }
    // SAFETY: `dst` is non-null, `total <= isize::MAX`, and the caller supplies
    // storage for both the bytes and terminator.
    let slots =
        unsafe { core::slice::from_raw_parts_mut(dst.cast::<core::mem::MaybeUninit<u8>>(), total) };
    for (slot, byte) in slots.iter_mut().zip(src.iter().copied().chain([0])) {
        slot.write(byte);
    }
}

/// # Safety
/// A non-null pointer must reference a NUL-terminated string readable for `'a`.
#[inline]
pub unsafe fn opt_cstr<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

/// Reads a nullable NUL-terminated C string pointer into its raw byte slice,
/// returning `&[]` when `ptr` is null.
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string
/// readable for `'a`.
#[inline]
pub unsafe fn opt_cstr_bytes<'a>(ptr: *const c_char) -> &'a [u8] {
    if ptr.is_null() {
        return &[];
    }
    unsafe { CStr::from_ptr(ptr) }.to_bytes()
}

/// Copies `len` elements from `src` to `dst` when `len > 0` and both pointers
/// are non-null, avoiding Rust's `copy_nonoverlapping(NULL, NULL, 0)` UB.
///
/// # Safety
/// For distinct, non-null, aligned pointers and a byte size within `isize::MAX`,
/// `src` must be readable and `dst` writable for `len` elements. The regions may overlap.
#[inline]
pub unsafe fn copy_opt<T>(src: *const T, dst: *mut T, len: usize) {
    if len == 0
        || src.is_null()
        || dst.is_null()
        || core::ptr::eq(src, dst)
        || !src.is_aligned()
        || !dst.is_aligned()
        || len.saturating_mul(core::mem::size_of::<T>()) > isize::MAX as usize
    {
        return;
    }
    // SAFETY: both ranges are aligned and valid for the requested transfer.
    unsafe { core::ptr::copy(src, dst, len) };
}

/// Reads a nullable NUL-terminated C string pointer into `&str`, returning `""`
/// when `ptr` is null or contains invalid UTF-8.
///
/// # Safety
/// When `ptr` is non-null, it must point to a valid NUL-terminated C string
/// readable for `'a`.
#[inline]
pub unsafe fn cstr_or_empty<'a>(ptr: *const c_char) -> &'a str {
    unsafe { opt_cstr(ptr) }.unwrap_or("")
}

/// Transfers an owned `Vec<u8>` buffer to C via `(out_ptr, out_len, out_cap)`.
///
/// # Safety
/// `out_ptr`, `out_len`, and `out_cap` must be valid writable pointers.
#[inline]
pub unsafe fn export_vec_parts(
    mut buf: Vec<u8>,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) {
    let mut ptr = core::ptr::null_mut();
    let mut len = 0usize;
    let mut cap = 0usize;
    if !out_ptr.is_null() && out_ptr.is_aligned() {
        ptr = buf.as_mut_ptr();
        len = buf.len();
        cap = buf.capacity();
        core::mem::forget(buf);
    }
    // SAFETY: `write_opt` checks null and alignment for all three out pointers.
    unsafe {
        if !out_ptr.is_null() && out_ptr.is_aligned() {
            *out_ptr = ptr;
        }
        write_opt(out_len, len);
        write_opt(out_cap, cap);
    }
}

/// Reclaims a `Vec<T>` previously exported via `(ptr, len, cap)` (e.g. [`export_vec_parts`]).
///
/// Returns an empty `Vec` if `ptr` is null or misaligned, `cap == 0`, `len > cap`,
/// or `cap * size_of::<T>() > isize::MAX`, preventing `Vec::from_raw_parts` UB on
/// null/misaligned pointers, zero-capacity dangling pointers, or corrupt metadata.
///
/// # Safety
/// For inputs passing the checks above, `(ptr, len, cap)`
/// must have been produced by a `Vec<T>` using the global allocator and not yet reclaimed.
#[inline]
pub unsafe fn reclaim_vec<T>(ptr: *mut T, len: usize, cap: usize) -> Vec<T> {
    if ptr.is_null()
        || !ptr.is_aligned()
        || cap == 0
        || len > cap
        || cap.saturating_mul(core::mem::size_of::<T>()) > isize::MAX as usize
    {
        return Vec::new();
    }
    // SAFETY: `ptr` is non-null and aligned, `cap > 0`, `len <= cap`, byte capacity <= `isize::MAX`,
    // and caller upholds `Vec::from_raw_parts` ownership and allocation invariants.
    unsafe { Vec::from_raw_parts(ptr, len, cap) }
}

/// Reads an unaligned little-endian `u64` from `b[off..off + 8]`.
#[inline]
pub fn read_le_u64(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}

/// Rate-limits per-relation warnings in a small fixed LRU slot table.
pub fn warn_due_in_slots(
    slots: &mut [(u32, i64)],
    relid: u32,
    now_us: i64,
    interval_us: i64,
) -> bool {
    if slots.is_empty() {
        return true;
    }
    let mut at = 0usize;
    for i in 0..slots.len() {
        if slots[i].0 == relid {
            at = i;
            break;
        }
        if slots[i].1 < slots[at].1 {
            at = i;
        }
    }
    if slots[at].0 == relid && now_us.saturating_sub(slots[at].1) < interval_us {
        return false;
    }
    slots[at] = (relid, now_us);
    true
}

/// Selects the active SIMD kernel table pointer for effective level `eff`.
#[inline]
pub fn select_simd_table<T>(
    eff: u32,
    avx2_lvl: u32,
    avx512_lvl: u32,
    neon_lvl: u32,
    scalar: *const T,
    avx2: *const T,
    avx512: *const T,
    neon: *const T,
) -> *const T {
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    if eff >= neon_lvl {
        return neon;
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if eff == avx512_lvl {
            return avx512;
        }
        if eff == avx2_lvl {
            return avx2;
        }
    }
    let _ = (eff, avx2_lvl, avx512_lvl, neon_lvl, avx2, avx512, neon);
    scalar
}

/// Wraps an `extern "C"` entrypoint body in `run_ffi`.
#[macro_export]
macro_rules! ffi_guard {
    ($err:expr, $body:block) => {{
        let _err_out = $err;
        let _f = || $body;
        // SAFETY: the enclosing `unsafe extern "C" fn` upholds the C caller's
        // contract that `_err_out` is null or a valid writable `SiftErrBuf`.
        unsafe { $crate::guard::run_ffi(_err_out, _f) }
    }};
}

/// Runs an infallible FFI callback body inside `catch_unwind`, returning
/// `$fallback` if a panic occurs so unwinding never crosses `extern "C"`.
#[macro_export]
macro_rules! ffi_catch_or {
    ($fallback:expr, $body:expr) => {{
        ::std::panic::catch_unwind(::core::panic::AssertUnwindSafe(|| $body))
            .unwrap_or_else(|_| $fallback)
    }};
}

/// Stably compact a host buffer and return the length of its retained prefix.
#[inline]
pub fn retain_prefix<T: Copy>(items: &mut [T], mut keep: impl FnMut(&T) -> bool) -> usize {
    let mut len = 0;
    for i in 0..items.len() {
        if keep(&items[i]) {
            items[len] = items[i];
            len += 1;
        }
    }
    len
}
