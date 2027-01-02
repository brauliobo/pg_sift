//! Errors of callbacks whose signature has no error.
//!
//! [`ffi_catch_keep!`](crate::ffi_catch_keep) returns a fallback to the C caller and keeps the panic of its thread here, and
//! a callback that fails while its memory context is reset leaves its error here when the transaction goes on.
//! Every guard above the callback then fails with it, until it is raised as a PostgreSQL error or the transaction aborts.

use crate::backend_cell::StateCell;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SiftErrorKind};

/// Threads that keep an error, so a guard reads its thread's slot only after one.
static KEEPERS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    pub(crate) static LAST_PANIC: RefCell<String> = const { RefCell::new(String::new()) };
    static KEPT: StateCell<Option<KeptError>> = const { StateCell::new(None) };
}

struct KeptError {
    error: SiftError,
    reported: bool,
}

/// Keeps the first error of this thread.
#[cold]
#[inline(never)]
pub fn keep(error: SiftError) {
    KEPT.with(|kept| {
        kept.with_data(|slot| {
            if slot.is_none() {
                *slot = Some(KeptError { error, reported: false });
                KEEPERS.fetch_add(1, Ordering::Relaxed);
            }
        });
    });
}

/// Keeps the error of a cleanup or destructor whose signature cannot return a `Result`.
#[inline]
pub fn keep_err<T, E: Into<SiftError>>(res: Result<T, E>) {
    if let Err(error) = res {
        keep(error.into());
    }
}

/// Converts an allocation `Result` to `Option`, returning `None` on OOM so the caller can
/// spill or fall back while keeping any non-OOM PostgreSQL error (such as cancellation).
#[inline]
pub fn ok_or_keep_non_oom<T, E: Into<SiftError>>(res: Result<T, E>) -> Option<T> {
    match res {
        Ok(value) => Some(value),
        Err(error) => {
            let err = error.into();
            if err.status() != SiftStatus::ErrOom {
                keep(err);
            }
            None
        }
    }
}

/// Keeps the panic that this thread just caught.
#[cold]
#[inline(never)]
pub fn keep_last() {
    keep(SiftError::new(SiftErrorKind::Panic { msg: crate::guard::last_panic() }));
}

fn log(error: &SiftError) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "sift: error in a callback that cannot fail: {error}");
}

/// Takes the kept error of this thread.
#[inline]
pub fn take() -> Option<SiftError> {
    if !any() {
        return None;
    }
    take_kept().map(|kept| kept.error)
}

#[cold]
#[inline(never)]
fn take_kept() -> Option<KeptError> {
    let kept = KEPT.with(StateCell::take);
    if kept.is_some() {
        KEEPERS.fetch_sub(1, Ordering::Relaxed);
    }
    kept
}

/// Forgets the kept error of this thread once its transaction ended, and logs it when no guard failed with it.
pub fn discard() {
    if any()
        && let Some(kept) = take_kept()
        && !kept.reported
    {
        log(&kept.error);
    }
}

/// Whether any thread keeps an error: the one test that a guard makes when nothing went wrong.
#[inline]
pub fn any() -> bool {
    KEEPERS.load(Ordering::Relaxed) != 0
}

/// Returns `st`, or the status of the error that this thread keeps. A PostgreSQL error or a cancel stays.
#[inline]
pub fn settle(st: SiftStatus, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    if !any() {
        return st;
    }
    settle_kept(st, err)
}

#[cold]
#[inline(never)]
fn settle_kept(st: SiftStatus, err: Option<&mut SiftErrBuf>) -> SiftStatus {
    let of_postgres = !st.is_ok() && err.as_ref().is_some_and(|eb| eb.has_report());
    if of_postgres || matches!(st, SiftStatus::ErrHostPropagate | SiftStatus::ErrCanceled) {
        return st;
    }
    let reported = KEPT.with(|kept| {
        kept.with_data(|slot| {
            slot.as_mut().map(|kept| {
                kept.reported = true;
                kept.error.clone()
            })
        })
    });
    let Some(error) = reported else { return st };
    err.map_or_else(|| error.status(), |eb| crate::guard::write_to(eb, &error))
}

/// Runs the body of a callback whose signature has no error and whose default would lose or keep rows.
/// After a panic it returns `$fallback`, and the guard above the callback fails.
#[macro_export]
macro_rules! ffi_catch_keep {
    ($fallback:expr, $body:expr) => {
        match ::std::panic::catch_unwind(::core::panic::AssertUnwindSafe(|| {
            $crate::fault_point!();
            $body
        })) {
            Ok(value) => value,
            Err(_) => {
                $crate::kept::keep_last();
                $fallback
            }
        }
    };
}
