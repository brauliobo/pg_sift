#[path = "common/no_server.rs"]
mod no_server;

use sift_abi::SiftStatus;
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::{ffi_catch_keep, guard, kept};

extern "C" fn callback(fails: bool) -> i32 {
    ffi_catch_keep!(-1, {
        assert!(!fails, "callback panic");
        7
    })
}

fn panic_text(result: Result<(), SiftError>) -> Option<String> {
    match result.err()?.kind() {
        SiftErrorKind::Panic { msg } => Some(msg.to_string()),
        _ => None,
    }
}

#[test]
fn a_callback_without_a_panic_keeps_nothing() {
    assert_eq!(callback(false), 7);
    assert!(guard::call_host(|_| SiftStatus::Ok).is_ok());
    assert_eq!(kept::take(), None);
}

#[test]
fn a_panic_in_a_callback_fails_every_guard_until_it_is_taken() {
    guard::install_panic_hook();
    let call = || {
        guard::call_host(|_| {
            callback(true);
            SiftStatus::Ok
        })
    };
    assert!(panic_text(call()).is_some_and(|text| text.contains("callback panic")));
    assert!(panic_text(guard::call_host(|_| SiftStatus::Ok)).is_some());
    assert!(kept::take().is_some_and(|error| error.to_string().contains("callback panic")));
    assert!(guard::call_host(|_| SiftStatus::Ok).is_ok());
}

#[test]
fn the_first_error_wins_and_a_host_error_stays() {
    kept::keep(SiftError::range("first"));
    kept::keep(SiftError::invalid("second"));
    assert_eq!(kept::settle(SiftStatus::ErrHostPropagate, None), SiftStatus::ErrHostPropagate);
    assert_eq!(kept::settle(SiftStatus::ErrCanceled, None), SiftStatus::ErrCanceled);
    assert_eq!(kept::settle(SiftStatus::ErrInvariant, None), SiftError::range("").status());
    assert_eq!(kept::take(), Some(SiftError::range("first")));
}

#[test]
fn a_panic_moves_from_a_worker_to_the_thread_that_waits_for_it() {
    let error = std::thread::spawn(|| {
        guard::install_panic_hook();
        callback(true);
        kept::take()
    })
    .join()
    .ok()
    .flatten();
    assert!(guard::call_host(|_| SiftStatus::Ok).is_ok());
    kept::keep(error.expect("the worker keeps its panic"));
    assert!(panic_text(guard::call_host(|_| SiftStatus::Ok)).is_some_and(|t| t.contains("callback panic")));
    kept::discard();
    assert!(guard::call_host(|_| SiftStatus::Ok).is_ok());
}

#[cfg(not(feature = "host-pg"))]
#[test]
fn embedded_callback_keeps_the_allocation_error_for_its_caller() {
    let error = SiftError::oom("mask allocation failed", "");
    let result = guard::call_host(|_| {
        let value: *mut u8 = unsafe { sift_pg_base::pg::error::callback_result(Err(error.clone())) };
        assert!(value.is_null());
        SiftStatus::Ok
    });
    assert_eq!(result, Err(error.clone()));
    assert_eq!(kept::take(), Some(error));
}
