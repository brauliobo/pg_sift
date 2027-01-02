//! `catch_unwind` FFI guard and panic hook.
//!
//! Guarantees that no Rust panic ever unwinds across an `extern "C"` boundary
//! into PostgreSQL, SQLite, or MariaDB.

use core::any::Any;
use core::ffi::{CStr, c_char, c_void};
use core::panic::AssertUnwindSafe;
use std::panic;
use std::sync::Once;

use crate::callback::HostCallback;
use crate::kept::{self, LAST_PANIC};
use sift_abi::SiftErrBuf;
pub use sift_abi::SiftStatus;
use sift_host::SiftError;

static PANIC_HOOK_ONCE: Once = Once::new();

/// The texts with which `core` panics right before the process aborts: stable Rust cannot ask a hook whether its panic unwinds.
const ABORTING: [&str; 7] = [
    "panic in a function that cannot unwind",
    "panic in a destructor during cleanup",
    "unsafe precondition(s) violated",
    "misaligned pointer dereference",
    "null pointer dereference occurred",
    "null reference produced",
    "trying to construct an enum from an invalid value",
];

/// Installs the process-wide panic hook once during `sift_rs_init()`.
///
/// Captures panic payload and file:line into thread-local storage without
/// writing unstructured noise to the host's stderr. A panic that aborts the
/// process is written there, after the panic that led to it: nothing reads the
/// storage of a dead process.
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
            if ABORTING.iter().any(|text| out.contains(text)) {
                report_abort(&out);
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

fn panic_text() -> String {
    LAST_PANIC.with(|cell| cell.try_borrow().map(|text| text.clone()).unwrap_or_default())
}

#[cold]
#[inline(never)]
fn report_abort(panic: &str) {
    use std::io::Write;
    let before = panic_text();
    let _ = writeln!(std::io::stderr(), "sift fatal: {panic}; the panic before it: {before}");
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
        let result = match panic::catch_unwind(AssertUnwindSafe(|| call(data))) {
            Ok(result) => result,
            Err(payload) => return report_panic(err_out.as_mut(), payload),
        };
        if result.is_ok() && !kept::any() { SiftStatus::Ok } else { settle_ffi(err_out.as_mut(), result) }
    }
}

#[cold]
#[inline(never)]
fn settle_ffi(mut err: Option<&mut SiftErrBuf>, result: Result<(), SiftError>) -> SiftStatus {
    let st = result
        .map_or_else(|e| err.as_deref_mut().map_or_else(|| e.status(), |eb| write_to(eb, &e)), |()| SiftStatus::Ok);
    let st = kept::settle(st, err);
    #[cfg(not(feature = "host-pg"))]
    kept::take();
    st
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
        let func = unsafe { core::mem::ManuallyDrop::take(&mut *data.cast::<core::mem::ManuallyDrop<F>>()) };
        func()
    }
    let mut f = core::mem::ManuallyDrop::new(f);
    // SAFETY: `f` is read and consumed exactly once by `invoke::<F>` inside `run_ffi_raw`.
    unsafe { run_ffi_raw(err_out, (&raw mut f).cast::<u8>(), invoke::<F>) }
}

/// Safe [`run_ffi`] taking an optional `&mut SiftErrBuf`.
#[inline]
pub fn run_ffi_opt<F: FnOnce() -> Result<(), SiftError>>(err_out: Option<&mut SiftErrBuf>, f: F) -> SiftStatus {
    // SAFETY: `err_out` is None (null) or a valid writable `SiftErrBuf`.
    unsafe { run_ffi(err_out.map_or(core::ptr::null_mut(), core::ptr::from_mut), f) }
}

/// Safe [`run_ffi`] taking a `&mut SiftErrBuf`.
#[inline]
pub fn run_ffi_ref<F: FnOnce() -> Result<(), SiftError>>(err_out: &mut SiftErrBuf, f: F) -> SiftStatus {
    // SAFETY: `err_out` is a valid writable `SiftErrBuf`.
    unsafe { run_ffi(core::ptr::from_mut(err_out), f) }
}

/// C function that calls `tramp(arg)` inside a `PG_TRY()` frame and stores a PostgreSQL error in `err`.
pub type TryEntry = unsafe extern "C" fn(tramp: HostCallback, arg: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;

/// The call that a try frame makes, on the stack of [`try_in_frame`]. A taken `func` without `out` panicked or raised.
struct TryCall<T, F> {
    func: Option<F>,
    out: Option<T>,
}

unsafe extern "C" fn try_tramp<T, F: FnOnce() -> T>(arg: *mut c_void) {
    // SAFETY: `arg` is the `TryCall<T, F>` of `try_in_frame`, which outlives its frame.
    let TryCall { func, out } = unsafe { &mut *arg.cast::<TryCall<T, F>>() };
    if let Some(func) = func.take() {
        crate::ffi_catch_or!((), *out = Some(func()));
    }
}

/// Runs `f` through the C try frame `enter`. A panic in `f` unwinds and drops its values below the
/// `extern "C"` boundary, `enter` returns normally, and the panic becomes [`SiftStatus::ErrPanic`] in `err`.
/// `fail` makes the error from `err` before a value of `f` is dropped, which may run other guards.
///
/// # Safety
/// `err` must be null or a valid, writable `SiftErrBuf`, and `enter` must call its trampoline at most once.
/// `f` must not hold values that need `Drop` across a PostgreSQL call that can throw.
#[inline]
pub unsafe fn try_in_frame<T, E, F: FnOnce() -> T>(
    enter: TryEntry,
    err: *mut SiftErrBuf,
    f: F,
    fail: impl FnOnce(SiftStatus) -> E,
) -> Result<T, E> {
    let mut call = TryCall { func: Some(f), out: None };
    // SAFETY: `try_tramp::<T, F>` matches `call`, and the caller upholds the contracts of `enter` and `err`.
    unsafe {
        let mut st = enter(try_tramp::<T, F>, (&raw mut call).cast(), err);
        if !st.is_ok() || call.out.is_none() || kept::any() {
            st = settle_try(st, err.as_mut(), call.func.is_none(), call.out.is_some());
            if !st.is_ok() {
                return Err(fail(st));
            }
        }
        call.out.ok_or_else(|| fail(st))
    }
}

#[cold]
#[inline(never)]
fn settle_try(st: SiftStatus, mut err: Option<&mut SiftErrBuf>, called: bool, returned: bool) -> SiftStatus {
    match kept::settle(st, err.as_deref_mut()) {
        SiftStatus::Ok if !called => {
            let e = SiftError::invariant("a try frame returned without calling its function");
            err.map_or_else(|| e.status(), |eb| write_to(eb, &e))
        }
        SiftStatus::Ok if !returned => report_last_panic(err),
        st => st,
    }
}

/// [`try_in_frame`] with an error buffer of its own.
///
/// # Safety
/// As [`try_in_frame`].
pub unsafe fn try_result<T, F: FnOnce() -> T>(enter: TryEntry, f: F) -> Result<T, SiftError> {
    let mut buf = SiftErrBuf::uninit_header();
    let err = buf.as_mut_ptr();
    // SAFETY: the caller upholds the contract, and the buffer is used as in `call_host`.
    unsafe { try_in_frame(enter, err, f, |st| err_from_buf(st, &*err)) }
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
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn take_raw_box_opt<T>(slot: &mut *mut T) -> Option<Box<T>> {
    let p = core::mem::replace(slot, core::ptr::null_mut());
    if !usable(p, 1) {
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
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn write_opt<T>(out: *mut T, val: T) {
    if usable(out, 1) {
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
    unsafe { err_out.as_mut() }.map_or_else(|| e.status(), |eb| write_to(eb, e))
}

/// Writes the error to `eb` and returns its status.
pub fn write_to(eb: &mut SiftErrBuf, e: &SiftError) -> SiftStatus {
    e.write_text_to_buf(eb);
    #[cfg(feature = "host-pg")]
    if let Some(report) = e.report() {
        // SAFETY: the context of the running entry outlives the error.
        unsafe { crate::pg::report::attach(eb, report, None) };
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
pub unsafe fn result_to_status(err_out: *mut SiftErrBuf, res: Result<(), SiftError>) -> SiftStatus {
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
pub unsafe fn status_out<T>(res: Result<T, SiftError>, out: *mut T, err_out: *mut SiftErrBuf) -> SiftStatus {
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

pub(crate) fn report_panic(err_out: Option<&mut SiftErrBuf>, payload: Box<dyn Any + Send>) -> SiftStatus {
    drop(payload);
    report_last_panic(err_out)
}

fn report_last_panic(err: Option<&mut SiftErrBuf>) -> SiftStatus {
    if let Some(eb) = err {
        eb.set(SiftStatus::ErrPanic, &last_panic(), "", "");
    }
    SiftStatus::ErrPanic
}

/// Drops what a caught panic carries, out of the way of the code that did not panic.
#[cold]
#[inline(never)]
pub fn drop_payload(_: Box<dyn Any + Send>) {}

/// The text of the last panic of this thread.
pub(crate) fn last_panic() -> String {
    match panic_text() {
        text if text.is_empty() => "unexpected rust panic".into(),
        text => text,
    }
}

/// Converts a non-Ok `(SiftStatus, SiftErrBuf)` from a C host callback into [`SiftError`], which takes the report.
#[cold]
#[inline(never)]
pub fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    let error = SiftError::from_buf_text(st, eb, eb.texts());
    #[cfg(feature = "host-pg")]
    if let Some(data) = eb.take_report() {
        // SAFETY: the buffer owned the report.
        return error.with_report(unsafe { crate::pg::report::take(data) });
    }
    error
}

/// Only the bytes written by the error producer, without the trailing NUL.
pub trait ErrorText {
    fn text_bytes(&self) -> [&[u8]; 3];

    fn texts(&self) -> [&str; 3] {
        self.text_bytes().map(|bytes| core::str::from_utf8(bytes).unwrap_or(""))
    }

    fn msg_str(&self) -> &str {
        self.texts()[0]
    }

    fn detail_str(&self) -> &str {
        self.texts()[1]
    }

    fn hint_str(&self) -> &str {
        self.texts()[2]
    }
}

impl ErrorText for SiftErrBuf {
    fn text_bytes(&self) -> [&[u8]; 3] {
        self.text_prefixes().map(|prefix| {
            // SAFETY: the buffer keeps lengths private and publishes only initialized prefixes.
            let bytes = unsafe { opt_slice(prefix.as_ptr().cast::<u8>(), prefix.len()) };
            &bytes[..bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len())]
        })
    }
}

/// Keeps the original report in `eb` and supplies just the damage description.
pub fn damage_of(eb: &SiftErrBuf) -> SiftErrBuf {
    let status = SiftStatus::from_u32(eb.status);
    let mut damage = SiftErrBuf::zero();
    damage.set(status, &SiftError::from_buf_text(status, eb, eb.texts()).damage_text(), "", "");
    damage
}

/// For pointer outputs, assign through `*out = ptr` to update the slot.
#[inline]
pub fn result_out<T>(mut out: T, f: impl FnOnce(&mut T) -> Result<(), SiftError>) -> Result<T, SiftError> {
    f(&mut out)?;
    Ok(out)
}

/// For pointer outputs, pass `out` directly to a `*mut *mut T` parameter.
#[inline]
pub fn host_out<T>(mut output: T, call: impl FnOnce(&mut T, &mut SiftErrBuf) -> SiftStatus) -> Result<T, SiftError> {
    call_host(|err| call(&mut output, err))?;
    Ok(output)
}

/// Calls a status-returning host function with a trailing error buffer.
/// Arguments are evaluated once, while the buffer of the call exists.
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

/// The buffer lives on the stack with its header set. Its texts are only valid up to their lengths.
#[inline]
pub fn call_host(f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> Result<(), SiftError> {
    let mut buf = SiftErrBuf::uninit_header();
    let st = f(&mut buf);
    if st.is_ok() && !kept::any() { Ok(()) } else { settle_host(st, &mut buf) }
}

#[cold]
#[inline(never)]
fn settle_host(st: SiftStatus, buf: &mut SiftErrBuf) -> Result<(), SiftError> {
    check_status(kept::settle(st, Some(buf)), buf)
}

/// # Safety
/// `frame` is popped, `buf` holds the error of `st`, and the caller holds no value that needs `Drop`.
#[cfg(feature = "host-pg")]
#[cold]
#[inline(never)]
pub(crate) unsafe fn pg_call_settle(frame: *mut crate::pg::frame::CSiftFfiFrame, st: SiftStatus, buf: *mut SiftErrBuf) {
    // SAFETY: the caller upholds the contract, and the buffer is plain data that PostgreSQL copies before it jumps.
    unsafe {
        let st = kept::settle(st, buf.as_mut());
        if !st.is_ok() {
            kept::discard();
            crate::pg::externs::sift_pg_raise_status(frame.cast(), st, buf)
        }
    }
}

/// Runs `f` below `frame`, which names `rel`. The frame leaves the stack with `f`, also when a PostgreSQL error jumps
/// out of it.
///
/// # Safety
/// On the backend thread, with `frame` writable, and `f` holding no value that needs `Drop` across a call that can throw.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn framed<T, F: FnOnce() -> T>(
    frame: *mut crate::pg::frame::CSiftFfiFrame,
    rel: *mut sift_abi::HostRel,
    f: F,
) -> T {
    // SAFETY: push reports whether the nearest jump target already restores the private frame stack; otherwise the
    // trampoline matches the live call under a fresh catch. Normal return and a caught panic leave the frame on top.
    let out = unsafe {
        if crate::pg::frame::sift_ffi_frame_push(frame, rel) {
            let out = crate::ffi_catch_or!(None, Some(f()));
            crate::pg::frame::sift_ffi_frame_pop(frame);
            out
        } else {
            let mut call = TryCall { func: Some(f), out: None };
            crate::pg::frame::sift_ffi_frame_run(frame, try_tramp::<T, F>, (&raw mut call).cast());
            crate::pg::frame::sift_ffi_frame_pop(frame);
            call.out
        }
    };
    out.unwrap_or_else(|| diverge_abort("a framed call returned without a value"))
}

/// Runs a single `SIFT_HOST_TRY` callback inside `run_ffi`, forwarding errors to `err_out`.
///
/// # Safety
/// `err_out` must be null or a valid, writable `SiftErrBuf`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn run_host_try(err_out: *mut SiftErrBuf, f: impl FnOnce(&mut SiftErrBuf) -> SiftStatus) -> SiftStatus {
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
    let _ = writeln!(std::io::stderr(), "sift fatal: diverging call `{context}` returned unexpectedly");
    std::process::abort()
}

/// Whether `ptr` holds `len` elements to access: false for a null pointer, no elements, a misaligned
/// pointer or a size past `isize::MAX`. Test builds stop the process at the last two and name the caller.
#[inline(always)]
#[cfg_attr(feature = "testing", track_caller)]
pub fn usable<T>(ptr: *const T, len: usize) -> bool {
    if ptr.is_null() || len == 0 {
        return false;
    }
    let fits = ptr.is_aligned() && len.saturating_mul(core::mem::size_of::<T>()) <= isize::MAX as usize;
    #[cfg(feature = "testing")]
    if !fits {
        refuse(ptr.addr(), len, core::mem::align_of::<T>(), core::any::type_name::<T>());
    }
    fits
}

/// Aborts instead of panicking, so that no callback can turn the refusal into its fallback value.
#[cfg(feature = "testing")]
#[cold]
#[inline(never)]
#[track_caller]
fn refuse(addr: usize, len: usize, align: usize, ty: &'static str) -> ! {
    use std::io::Write;
    let at = core::panic::Location::caller();
    let past = addr % align;
    let _ = writeln!(
        std::io::stderr(),
        "sift fatal: {at}: {len} elements of {ty} at {past} bytes past an alignment of {align} cannot be accessed"
    );
    std::process::abort()
}

/// Converts a nullable `(ptr, len)` pair into an immutable slice (`&[]` if null, zero-length,
/// misaligned, or exceeding `isize::MAX` bytes).
///
/// # Safety
/// When `len > 0 && !ptr.is_null()`, `ptr` must be valid for `len` readable `T` elements.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if !usable(ptr, len) {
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
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn opt_slice_mut<'a, T>(ptr: *mut T, len: usize) -> &'a mut [T] {
    if !usable(ptr, len) {
        &mut []
    } else {
        // SAFETY: `ptr` is non-null, aligned for `T`, `len > 0`, byte size <= `isize::MAX`,
        // and caller guarantees `ptr` holds `len` valid writable elements.
        unsafe { core::slice::from_raw_parts_mut(ptr, len) }
    }
}

/// Converts a `(ptr, len)` pair into a slice, or `None` when `ptr` is null.
///
/// # Safety
/// When `len > 0 && !ptr.is_null()`, `ptr` must be valid for `len` readable `T` elements.
#[inline]
pub unsafe fn some_slice<'a, T>(ptr: *const T, len: usize) -> Option<&'a [T]> {
    (!ptr.is_null()).then(|| unsafe { opt_slice(ptr, len) })
}

/// Initializes a host output buffer from a Rust slice.
///
/// # Safety
/// For nonempty input with non-null `dst`, `dst` must be aligned and exclusively writable for `src.len()` elements.
#[inline]
#[cfg_attr(feature = "testing", track_caller)]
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
    let slots = unsafe { core::slice::from_raw_parts_mut(dst.cast::<core::mem::MaybeUninit<u8>>(), total) };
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
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn copy_opt<T>(src: *const T, dst: *mut T, len: usize) {
    if src.is_null() || dst.is_null() || core::ptr::eq(src, dst) || !usable(src, len) || !usable(dst, len) {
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
pub unsafe fn export_vec_parts(mut buf: Vec<u8>, out_ptr: *mut *mut u8, out_len: *mut usize, out_cap: *mut usize) {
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
#[cfg_attr(feature = "testing", track_caller)]
pub unsafe fn reclaim_vec<T>(ptr: *mut T, len: usize, cap: usize) -> Vec<T> {
    if !usable(ptr, cap) || len > cap {
        return Vec::new();
    }
    // SAFETY: `ptr` is non-null and aligned, `cap > 0`, `len <= cap`, byte capacity <= `isize::MAX`,
    // and caller upholds `Vec::from_raw_parts` ownership and allocation invariants.
    unsafe { Vec::from_raw_parts(ptr, len, cap) }
}

/// Rate-limits per-relation warnings in a small fixed LRU slot table.
pub fn warn_due_in_slots(slots: &mut [(u32, i64)], relid: u32, now_us: i64, interval_us: i64) -> bool {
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
        ::std::panic::catch_unwind(::core::panic::AssertUnwindSafe(|| {
            $crate::fault_point!();
            $body
        }))
        .unwrap_or_else(|payload| {
            $crate::guard::drop_payload(payload);
            $fallback
        })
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
