//! Panics caught in callbacks whose signature has no error.
//!
//! [`ffi_catch_keep!`](crate::ffi_catch_keep) returns a fallback to the C caller and keeps the panic of its thread here.
//! Every guard above the callback then fails with it, until it is raised as a PostgreSQL error or the transaction aborts.

use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

/// Threads that keep a panic, so a guard reads its thread's slot only after one.
static KEEPERS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    pub(crate) static LAST_PANIC: RefCell<String> = const { RefCell::new(String::new()) };
    static KEPT: RefCell<Option<KeptPanic>> = const { RefCell::new(None) };
}

struct KeptPanic {
    text: String,
    reported: bool,
}

/// Keeps the first panic of this thread.
#[cold]
#[inline(never)]
pub fn keep(text: String) {
    KEPT.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(KeptPanic { text, reported: false });
            KEEPERS.fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// Keeps the panic that this thread just caught.
#[cold]
#[inline(never)]
pub fn keep_last() {
    keep(crate::guard::last_panic());
}

fn log(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "sift: panic in a callback that cannot fail: {text}");
}

/// Takes the kept panic of this thread.
#[inline]
pub fn take() -> Option<String> {
    if !any() {
        return None;
    }
    take_kept().map(|kept| kept.text)
}

#[cold]
#[inline(never)]
fn take_kept() -> Option<KeptPanic> {
    let kept = KEPT.with_borrow_mut(Option::take);
    if kept.is_some() {
        KEEPERS.fetch_sub(1, Ordering::Relaxed);
    }
    kept
}

/// Forgets the kept panic of this thread once its transaction ended, and logs it when no guard failed with it.
pub fn discard() {
    if any()
        && let Some(kept) = take_kept()
        && !kept.reported
    {
        log(&kept.text);
    }
}

/// Whether any thread keeps a panic: the one test that a guard makes when nothing went wrong.
#[inline]
pub(crate) fn any() -> bool {
    KEEPERS.load(Ordering::Relaxed) != 0
}

/// Returns `st`, or [`SiftStatus::ErrPanic`] while this thread keeps a panic. A PostgreSQL error or a cancel stays.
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
    KEPT.with_borrow_mut(|slot| match slot {
        Some(kept) => {
            kept.reported = true;
            if let Some(eb) = err {
                eb.set(SiftStatus::ErrPanic, &kept.text, "", "");
            }
            SiftStatus::ErrPanic
        }
        None => st,
    })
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
