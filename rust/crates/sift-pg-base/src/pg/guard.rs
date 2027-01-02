use core::marker::PhantomData;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use super::caught::{PgError, fail_with_kept_panic};

unsafe extern "C-unwind" {
    pub(super) fn sift_guard(
        body: unsafe extern "C-unwind" fn(*mut u8),
        arg: *mut u8,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    /// Null before this process becomes a backend and after it has left shared memory. Only its main thread writes it.
    #[link_name = "MyProc"]
    safe static BACKEND: AtomicPtr<u8>;
}

static LIBRARY_STARTS: AtomicBool = AtomicBool::new(false);

/// Runs the start of the library, where [`guard`] also works in a server process that is not a backend yet.
///
/// # Safety
/// While the server preloads the library, `body` must call nothing that reads shared memory or the state of a backend.
pub unsafe fn while_library_starts(body: impl FnOnce()) {
    LIBRARY_STARTS.store(BACKEND.load(Ordering::Relaxed).is_null(), Ordering::Relaxed);
    body();
    LIBRARY_STARTS.store(false, Ordering::Relaxed);
}

/// Shows that a [`guard_with`] catches a PostgreSQL error raised here.
///
/// A safe wrapper of a short PostgreSQL call that can raise takes this token, so it cannot be called
/// outside a guard, and a loop of such calls needs one guard and no `unsafe`. A larger operation
/// guards itself and returns `Result` instead.
///
/// The token stays inside the closure that received it:
///
/// ```compile_fail
/// fn escape() {
///     // SAFETY: the body calls nothing.
///     let _ = unsafe { sift_pg_base::pg::guard_with(|pg| pg) };
/// }
/// ```
///
/// ```compile_fail,E0521
/// fn keep() {
///     let mut kept = None;
///     // SAFETY: the body calls nothing.
///     let _ = unsafe { sift_pg_base::pg::guard_with(|pg| kept = Some(pg)) };
/// }
/// ```
///
/// ```compile_fail,E0277
/// fn on_a_pool_thread<T: Send>(_: T) {}
/// fn send() {
///     // SAFETY: the body calls nothing.
///     let _ = unsafe { sift_pg_base::pg::guard_with(|pg| on_a_pool_thread(pg)) };
/// }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Pg<'g>(PhantomData<(fn(&'g ()) -> &'g (), *mut ())>);

/// Runs `body` and returns a PostgreSQL error raised in it as [`PgError`].
///
/// It refuses to run `body` in a process without a backend: while the server preloads the library, in the main process
/// of the server, and after a backend has left shared memory. So a safe function that calls PostgreSQL through a guard
/// may read what every backend has.
///
/// The current memory context, resource owner, error context stack and interrupt holdoff counts are
/// then what they were on entry. Locks, pins and other resources that `body` took stay with the
/// resource owner until the transaction or subtransaction rolls back.
///
/// PostgreSQL jumps out of `body` without running destructors. A closure that owns a value with a
/// destructor does not compile:
///
/// ```compile_fail,E0080
/// let owned = String::from("x");
/// let _ = sift_pg_base::pg::guard(move || owned.len());
/// ```
///
/// Inside the body, do not hold such a value across a PostgreSQL call either: create it before the
/// guard and borrow it, or return it. The standard library holds one too while it calls a closure:
/// `sort_by`, `retain`, `dedup_by`, `drain`, `extend` and the like must not call PostgreSQL from theirs,
/// or a jump leaves the collection half moved, and an element is dropped twice. For the same reason the body runs without `catch_unwind`: a frame
/// that waits to catch a panic must not be jumped over either. A panic passes through the C frame of
/// the guard, which restores the same state, and continues in the caller. A guard costs one `sigsetjmp`, so put it around a loop, not inside it.
#[inline]
pub fn guard<T, F: FnOnce() -> T>(body: F) -> Result<T, PgError> {
    // SAFETY: the body does not receive the token.
    unsafe { guard_with(|_| body()) }
}

/// A [`guard`] whose body can call the safe wrappers that take [`Pg`].
///
/// # Safety
/// While a function that takes the token runs, no frame between that function and this guard may hold
/// a value that needs `Drop`. This includes the frames of functions that `body` passes the token to,
/// and those of `sort_by`, `retain`, `dedup_by`, `drain` and other library functions that call a closure
/// while they move elements.
#[inline]
pub unsafe fn guard_with<T, F: for<'g> FnOnce(Pg<'g>) -> T>(body: F) -> Result<T, PgError> {
    const {
        assert!(!core::mem::needs_drop::<F>(), "a guarded closure must borrow values that need Drop");
    }
    struct GuardCall<T, F> {
        body: Option<F>,
        out: Option<T>,
    }
    unsafe extern "C-unwind" fn run<T, F: for<'g> FnOnce(Pg<'g>) -> T>(arg: *mut u8) {
        // SAFETY: `arg` is the state below, which only this call uses while the guard runs.
        let state = unsafe { &mut *arg.cast::<GuardCall<T, F>>() };
        if let Some(body) = state.body.take() {
            state.out = Some(body(Pg(PhantomData)));
        }
    }
    let mut state = GuardCall { body: Some(body), out: None };
    // SAFETY: `run` matches the type of `state` and is called once.
    unsafe { guard_raw(run::<T, F>, (&raw mut state).cast()) }?;
    state.out.ok_or_else(|| sift_host::SiftError::invariant("a guarded call did not finish").into())
}

/// Ends the process when another thread than the backend's calls PostgreSQL. The trace names the caller.
#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_wrong_thread() -> ! {
    use std::io::Write;
    let trace = std::backtrace::Backtrace::force_capture();
    let _ = writeln!(std::io::stderr(), "sift fatal: a worker thread called PostgreSQL\n{trace}");
    std::process::abort()
}

/// # Safety
/// `body(arg)` must be valid to call once.
#[inline(never)]
unsafe fn guard_raw(body: unsafe extern "C-unwind" fn(*mut u8), arg: *mut u8) -> Result<(), PgError> {
    if super::owned::in_destructor() {
        return Err(sift_host::SiftError::invariant(
            "a destructor called PostgreSQL while its memory context was being reset",
        )
        .into());
    }
    if BACKEND.load(Ordering::Relaxed).is_null() && !LIBRARY_STARTS.load(Ordering::Relaxed) {
        return Err(sift_host::SiftError::invariant("PostgreSQL was called in a process that is not a backend").into());
    }
    let mut buf = sift_abi::SiftErrBuf::uninit_header();
    // SAFETY: the caller upholds the contract of `body`, and nothing else runs between the error and its reader.
    unsafe {
        match sift_guard(body, arg, buf.as_mut_ptr()) {
            SiftStatus::Ok => fail_with_kept_panic(Ok(())),
            status => Err(crate::guard::err_from_buf(status, &buf).into()),
        }
    }
}
