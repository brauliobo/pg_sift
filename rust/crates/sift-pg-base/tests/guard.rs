use sift_abi::SiftErrBuf;
use sift_host::SiftError;
use sift_pg_base::guard::{SiftStatus, call_host, host_out, result_out, run_ffi};

#[test]
fn nested_host_errors_preserve_outer_buffers() {
    fn descend(level: u32) {
        let result = call_host(|eb| {
            assert_eq!(eb.arg0, 0);
            eb.arg0 = level;
            if level > 1 {
                descend(level - 1);
            }
            SiftStatus::ErrArenaFull
        });
        assert!(
            matches!(result.as_ref().map_err(SiftError::kind), Err(sift_host::SiftErrorKind::ArenaFull { requested, .. }) if *requested == level)
        );
    }

    descend(17);
    descend(1);
}

#[test]
fn host_output_is_returned_only_on_success() {
    let result = host_out(7, |out, eb| {
        *out += 1;
        let nested = host_out(0, |partial, inner| {
            *partial = 42;
            inner.arg0 = 12;
            inner.arg1 = 3;
            SiftStatus::ErrArenaFull
        });
        assert!(matches!(
            nested.as_ref().map_err(SiftError::kind),
            Err(sift_host::SiftErrorKind::ArenaFull {
                requested: 12,
                remaining: 3
            })
        ));
        assert_eq!(eb.arg0, 0);
        SiftStatus::Ok
    });
    assert!(matches!(result, Ok(8)));
}

#[test]
fn typed_output_preserves_rust_errors() {
    let result = result_out(false, |out| {
        *out = true;
        Err(SiftError::new(sift_host::SiftErrorKind::ArenaFull {
            requested: 8,
            remaining: 2,
        }))
    });
    assert!(matches!(
        result.as_ref().map_err(SiftError::kind),
        Err(sift_host::SiftErrorKind::ArenaFull {
            requested: 8,
            remaining: 2
        })
    ));
}

#[test]
fn host_error_reaches_the_outer_frame_without_publishing_partial_output() {
    let mut err = SiftErrBuf::default();
    let mut published = 0;
    let call = || {
        published = host_out(0, |out, eb| {
            *out = 42;
            eb.set(SiftStatus::ErrHostPropagate, "message", "detail", "hint");
            eb.set_args(1234, 0);
            SiftStatus::ErrHostPropagate
        })?;
        Ok(())
    };
    // SAFETY: err is a live writable buffer for the duration of the call.
    let status = unsafe { run_ffi(&mut err, call) };
    assert_eq!(status, SiftStatus::ErrHostPropagate);
    assert_eq!(published, 0);
    assert_eq!(err.arg0, 1234);
    assert_eq!(err.msg_str(), "message");
    assert_eq!(err.detail_str(), "detail");
    assert_eq!(err.hint_str(), "hint");
}

#[test]
fn outer_frame_catches_a_panic_in_a_rust_output_callback() {
    let mut err = SiftErrBuf::default();
    let call = || result_out((), |_| panic!("callback panic"));
    // SAFETY: err is a live writable buffer for the duration of the call.
    let status = unsafe { run_ffi(&mut err, call) };
    assert_eq!(status, SiftStatus::ErrPanic);
    assert_eq!(err.status, status as u32);
    assert!(!err.msg_str().is_empty());
}

#[test]
fn host_call_evaluates_arguments_once_and_preserves_nested_errors() {
    fn fail(remaining: u32, err: &mut SiftErrBuf) -> SiftStatus {
        err.set_args(12, remaining);
        SiftStatus::ErrArenaFull
    }

    fn outer(calls: &mut u32, err: &mut SiftErrBuf) -> SiftStatus {
        err.set_args(23, 7);
        let result = sift_pg_base::host_result!(fail({
            *calls += 1;
            3
        }));
        assert!(matches!(
            result.as_ref().map_err(SiftError::kind),
            Err(sift_host::SiftErrorKind::ArenaFull {
                requested: 12,
                remaining: 3
            })
        ));
        SiftStatus::ErrArenaFull
    }

    let mut calls = 0;
    let result = sift_pg_base::host_result!(outer(&mut calls));
    assert_eq!(calls, 1);
    assert!(matches!(
        result.as_ref().map_err(SiftError::kind),
        Err(sift_host::SiftErrorKind::ArenaFull {
            requested: 23,
            remaining: 7
        })
    ));
}

#[test]
fn retained_prefix_matches_stable_filter_for_every_selection() {
    for len in 0..=8 {
        for mask in 0..1_u16 << len {
            let mut values: Vec<_> = (0..len).collect();
            let selected = |&i: &usize| mask & (1 << i) != 0;
            let expected: Vec<_> = values.iter().copied().filter(selected).collect();
            let count = sift_pg_base::guard::retain_prefix(&mut values, selected);
            assert_eq!(&values[..count], expected);
        }
    }
}

#[test]
fn call_host_panic_releases_pooled_and_overflow_err_bufs() {
    let mut base_addr = 0usize;
    let _ = call_host(|eb| {
        base_addr = core::ptr::from_mut(eb) as usize;
        SiftStatus::Ok
    });
    assert_ne!(base_addr, 0);

    for _ in 0..20 {
        let caught = std::panic::catch_unwind(|| {
            let _ = call_host(|eb| {
                eb.arg0 = 99;
                panic!("boom in pooled call_host");
            });
        });
        assert!(caught.is_err());
    }

    let mut after_addr = 0usize;
    let res = call_host(|eb| {
        assert_eq!(eb.arg0, 0, "pooled err buf header not cleared after panic");
        after_addr = core::ptr::from_mut(eb) as usize;
        SiftStatus::Ok
    });
    assert!(res.is_ok());
    assert_eq!(
        after_addr, base_addr,
        "pool depth leaked across panics in call_host"
    );

    fn descend_and_panic(depth: usize) {
        let _ = call_host(|_| {
            if depth == 0 {
                let caught = std::panic::catch_unwind(|| {
                    let _ = call_host(|_| panic!("boom in overflow call_host"));
                });
                assert!(caught.is_err());
            } else {
                descend_and_panic(depth - 1);
            }
            SiftStatus::Ok
        });
    }
    descend_and_panic(16);

    let mut final_addr = 0usize;
    let _ = call_host(|eb| {
        final_addr = core::ptr::from_mut(eb) as usize;
        SiftStatus::Ok
    });
    assert_eq!(final_addr, base_addr);
}
