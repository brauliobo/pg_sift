#[path = "common/no_server.rs"]
mod no_server;
use sift_pg_base::guard::ErrorText;

use sift_abi::SiftErrBuf;
use sift_host::{SiftError, corrupt_data, corrupt_index};
use sift_pg_base::guard::{SiftStatus, call_host, host_out, install_panic_hook, result_out, run_ffi};
use std::hint::black_box;
use std::process::Command;

#[test]
#[cfg_attr(miri, ignore = "runs the test binary as a child process")]
fn a_panic_that_aborts_the_process_is_written_to_stderr() {
    extern "C" fn callback() {
        panic!("state already borrowed");
    }
    if let Ok(kind) = std::env::var("SIFT_ABORT_IN_CHILD") {
        install_panic_hook();
        match kind.as_str() {
            "callback" => callback(),
            // SAFETY: none: the compiler's null check aborts the child, which is what the parent reads.
            _ => unsafe {
                black_box(&*black_box(core::ptr::null::<u8>()));
            },
        }
    }
    let cases = [
        ("callback", ["panic in a function that cannot unwind; the panic before it: ", ": state already borrowed"]),
        ("null", ["sift fatal: ", ": null reference produced"]),
    ];
    for (kind, expected) in cases {
        let child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["a_panic_that_aborts_the_process_is_written_to_stderr", "--exact", "--nocapture"])
            .env("SIFT_ABORT_IN_CHILD", kind)
            .output()
            .expect("child test");
        let text = String::from_utf8_lossy(&child.stderr);
        assert!(!child.status.success(), "{kind}");
        assert!(expected.iter().all(|part| text.contains(part)) && text.contains("guard.rs:"), "{kind}: {text}");
    }
}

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
            Err(sift_host::SiftErrorKind::ArenaFull { requested: 12, remaining: 3 })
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
        Err(SiftError::new(sift_host::SiftErrorKind::ArenaFull { requested: 8, remaining: 2 }))
    });
    assert!(matches!(
        result.as_ref().map_err(SiftError::kind),
        Err(sift_host::SiftErrorKind::ArenaFull { requested: 8, remaining: 2 })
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
            Err(sift_host::SiftErrorKind::ArenaFull { requested: 12, remaining: 3 })
        ));
        SiftStatus::ErrArenaFull
    }

    let mut calls = 0;
    let result = sift_pg_base::host_result!(outer(&mut calls));
    assert_eq!(calls, 1);
    assert!(matches!(
        result.as_ref().map_err(SiftError::kind),
        Err(sift_host::SiftErrorKind::ArenaFull { requested: 23, remaining: 7 })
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
fn a_panic_in_a_host_call_leaves_no_error_in_other_calls() {
    fn descend(level: u32) {
        let result = call_host(|eb| {
            assert_eq!(eb.arg0, 0);
            eb.arg0 = level;
            let caught = std::panic::catch_unwind(|| {
                let _ = call_host(|eb| {
                    eb.set(SiftStatus::ErrOom, "lost", "", "");
                    eb.arg0 = 99;
                    panic!("boom in call_host");
                });
            });
            assert!(caught.is_err());
            if level > 1 {
                descend(level - 1);
            }
            assert_eq!((eb.arg0, eb.text_bytes()[0].len()), (level, 0));
            SiftStatus::Ok
        });
        assert!(result.is_ok());
    }

    descend(17);
    descend(1);
}

#[repr(align(8))]
#[derive(Debug, PartialEq, Eq)]
struct AlignedZst;

#[test]
fn opt_slice_guards_null_zero_misaligned_overflow_and_zst() {
    let mut backing = [0u64; 4];
    let byte_ptr = backing.as_mut_ptr().cast::<u8>();
    // SAFETY: offset by 1 byte inside `backing` produces an intentionally misaligned `*const u64`.
    let misaligned_const = unsafe { byte_ptr.add(1).cast::<u64>() };
    let misaligned_mut = unsafe { byte_ptr.add(1).cast::<u64>() };
    let zst_aligned = core::ptr::NonNull::<AlignedZst>::dangling().as_ptr();
    // SAFETY: offset by 1 byte inside `backing` is misaligned for 8-byte aligned ZST.
    let zst_misaligned = unsafe { byte_ptr.add(1).cast::<AlignedZst>() };

    // SAFETY: invalid pointers/lengths are rejected before `slice::from_raw_parts(_mut)`.
    unsafe {
        assert!(sift_pg_base::guard::opt_slice::<u64>(core::ptr::null(), 4).is_empty());
        assert!(sift_pg_base::guard::opt_slice(backing.as_ptr(), 0).is_empty());
        assert!(sift_pg_base::guard::opt_slice(misaligned_const, 2).is_empty());
        assert!(sift_pg_base::guard::opt_slice(backing.as_ptr(), usize::MAX / 2).is_empty());
        assert!(sift_pg_base::guard::opt_slice(zst_misaligned, 4).is_empty());
        assert_eq!(sift_pg_base::guard::opt_slice(zst_aligned, 3).len(), 3);
        assert_eq!(sift_pg_base::guard::opt_slice(backing.as_ptr(), 4).len(), 4);

        assert!(sift_pg_base::guard::opt_slice_mut::<u64>(core::ptr::null_mut(), 4).is_empty());
        assert!(sift_pg_base::guard::opt_slice_mut(backing.as_mut_ptr(), 0).is_empty());
        assert!(sift_pg_base::guard::opt_slice_mut(misaligned_mut, 2).is_empty());
        assert!(sift_pg_base::guard::opt_slice_mut(backing.as_mut_ptr(), usize::MAX / 2).is_empty());
        let s = sift_pg_base::guard::opt_slice_mut(backing.as_mut_ptr(), 2);
        s[0] = 11;
        s[1] = 22;
    }
    assert_eq!(backing[..2], [11, 22]);
}

#[test]
fn copy_opt_guards_null_zero_self_misaligned_and_overflow() {
    let mut buf = [1u32, 2, 3, 4];
    let mut dst = [0u32; 4];
    let raw = buf.as_mut_ptr().cast::<u8>();
    // SAFETY: 1-byte offset inside `buf` is misaligned for `u32`.
    let mis = unsafe { raw.add(1).cast::<u32>() };

    // SAFETY: guarded edge cases return early; valid copy covers disjoint 4-element slices.
    unsafe {
        sift_pg_base::guard::copy_opt::<u32>(core::ptr::null(), dst.as_mut_ptr(), 4);
        sift_pg_base::guard::copy_opt(buf.as_ptr(), core::ptr::null_mut(), 4);
        sift_pg_base::guard::copy_opt(buf.as_ptr(), dst.as_mut_ptr(), 0);
        sift_pg_base::guard::copy_opt(buf.as_ptr(), buf.as_mut_ptr(), 4);
        sift_pg_base::guard::copy_opt(mis, dst.as_mut_ptr(), 2);
        sift_pg_base::guard::copy_opt(buf.as_ptr(), dst.as_mut_ptr(), usize::MAX / 2);
        assert_eq!(dst, [0, 0, 0, 0]);
        sift_pg_base::guard::copy_opt(buf.as_ptr(), dst.as_mut_ptr(), 4);
    }
    assert_eq!(dst, [1, 2, 3, 4]);
}

#[test]
fn take_raw_box_and_reclaim_vec_guard_edge_cases() {
    let mut slot = Box::into_raw(Box::new(123u64));
    // SAFETY: `slot` came from `Box::into_raw`; second reclaim sees null.
    unsafe {
        assert_eq!(sift_pg_base::guard::take_raw_box::<u64>(core::ptr::null_mut()), None);
        let reclaimed = sift_pg_base::guard::take_raw_box_opt(&mut slot);
        assert_eq!(reclaimed.as_deref(), Some(&123u64));
        assert!(slot.is_null());
        assert_eq!(sift_pg_base::guard::take_raw_box_opt(&mut slot), None);
    }

    let mut backing = [0u64; 2];
    // SAFETY: 1-byte offset inside `backing` is misaligned for `u64`.
    let mis = unsafe { backing.as_mut_ptr().cast::<u8>().add(1).cast::<u64>() };
    // SAFETY: invalid metadata returns empty `Vec` without calling `Vec::from_raw_parts`.
    unsafe {
        assert!(sift_pg_base::guard::reclaim_vec::<u64>(core::ptr::null_mut(), 1, 1).is_empty());
        assert!(sift_pg_base::guard::reclaim_vec(backing.as_mut_ptr(), 0, 0).is_empty());
        assert!(sift_pg_base::guard::reclaim_vec(backing.as_mut_ptr(), 5, 2).is_empty());
        assert!(sift_pg_base::guard::reclaim_vec(mis, 1, 2).is_empty());
        assert!(sift_pg_base::guard::reclaim_vec(backing.as_mut_ptr(), 1, usize::MAX / 2).is_empty());
    }

    let mut ptr = core::ptr::null_mut();
    let mut len = 99usize;
    let mut cap = 99usize;
    // SAFETY: null `out_ptr` drops the `Vec` cleanly and zeroes `len`/`cap`.
    unsafe {
        sift_pg_base::guard::export_vec_parts(vec![1u8, 2, 3], core::ptr::null_mut(), &mut len, &mut cap);
        assert_eq!((len, cap), (0, 0));
        sift_pg_base::guard::export_vec_parts(vec![4u8, 5, 6], &mut ptr, &mut len, &mut cap);
        let roundtrip = sift_pg_base::guard::reclaim_vec(ptr, len, cap);
        assert_eq!(roundtrip, vec![4u8, 5, 6]);
    }
}

#[test]
fn zero_slice_cstring_lossy_and_warn_slots_edge_cases() {
    let mut raw = core::mem::MaybeUninit::<[u64; 4]>::uninit();
    // SAFETY: `raw` is writable for 4 `u64`s; overflow and null calls are no-ops.
    unsafe {
        sift_pg_base::zero::zero_slice::<u64>(core::ptr::null_mut(), 4);
        sift_pg_base::zero::zero_slice(raw.as_mut_ptr().cast::<u64>(), usize::MAX);
        sift_pg_base::zero::zero_slice(raw.as_mut_ptr().cast::<u64>(), 4);
        assert_eq!(raw.assume_init(), [0u64; 4]);
    }

    assert_eq!(sift_pg_base::cstr::cstring_lossy("ok").as_bytes(), b"ok");
    assert_eq!(sift_pg_base::cstr::cstring_lossy(b"a\0b\0c").as_bytes(), b"a b c");

    assert!(sift_pg_base::guard::warn_due_in_slots(&mut [], 1, 100, 10));
    let mut slots = [(0u32, 0i64); 2];
    assert!(sift_pg_base::guard::warn_due_in_slots(&mut slots, 7, 100, 50));
    assert!(!sift_pg_base::guard::warn_due_in_slots(&mut slots, 7, 120, 50));
    assert!(sift_pg_base::guard::warn_due_in_slots(&mut slots, 7, 160, 50));
}

#[test]
fn host_callback_can_inspect_the_error_texts() {
    call_host(|eb| {
        assert!(eb.text_bytes().into_iter().all(|field| field.is_empty()));
        eb.set(SiftStatus::ErrSyntax, "first", "second", "third");
        assert_eq!(eb.texts(), ["first", "second", "third"]);
        eb.set_msg(b"x\0hidden");
        eb.set_detail(b"");
        eb.set_hint(&[0xff]);
        assert_eq!(eb.text_bytes(), [b"x".as_slice(), b"", &[0xff]]);
        assert_eq!(eb.texts(), ["x", "", ""]);
        eb.clear_header();
        assert_eq!(eb.texts(), ["", "", ""]);
        let repeated = "é".repeat(300);
        eb.set(SiftStatus::ErrLimit, &repeated, "detail", "hint");
        assert_eq!(eb.texts(), [&repeated[..510], "detail", "hint"]);
        SiftStatus::Ok
    })
    .unwrap();
}

#[test]
fn error_roundtrips_through_err_buf() {
    let err = SiftError::limit("too many entries", "Raise work_mem.");
    let mut eb = SiftErrBuf::default();
    err.write_text_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrLimit as u32);
    let decoded = sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb);
    assert_eq!(decoded, err);

    let arena = SiftError::arena_full(64, 16);
    arena.write_text_to_buf(&mut eb);
    assert_eq!((eb.arg0, eb.arg1), (64, 16));
    assert_eq!(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb), arena);

    let sql_err = SiftError::host_sqlstate(0x0500_0005, "temporary file size exceeds \"temp_file_limit\" (3072kB)");
    sql_err.write_text_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrHostPropagate as u32);
    assert_eq!(eb.arg0, 0x0500_0005);
    assert_eq!(sift_pg_base::guard::err_from_buf(SiftStatus::from_u32(eb.status), &eb), sql_err);
}

#[test]
fn corruption_errors_preserve_status_message_and_detail() {
    for err in [corrupt_data("payload"), corrupt_index("index")] {
        let err = err.with_detail("offset");
        let mut buf = SiftErrBuf::default();
        err.write_text_to_buf(&mut buf);
        let restored = sift_pg_base::guard::err_from_buf(err.status(), &buf);
        assert_eq!(restored.kind(), err.kind());
    }
}

#[test]
fn a_damage_report_keeps_the_detail_of_the_place_that_found_it() {
    let named = "sift index \"i\" is corrupted";
    for (error, text) in [
        (corrupt_index("bad page"), "bad page"),
        (corrupt_index("bad page").with_detail("byte 7"), "bad page (byte 7)"),
        (corrupt_index(named).with_detail("byte 7 of a bad page"), "byte 7 of a bad page"),
    ] {
        let mut buf = SiftErrBuf::default();
        error.write_text_to_buf(&mut buf);
        assert_eq!((error.damage_text().as_ref(), sift_pg_base::guard::damage_of(&buf).msg_str()), (text, text));
    }
}
