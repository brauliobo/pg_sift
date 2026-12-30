use core::ffi::c_char;
use core::sync::atomic::{AtomicUsize, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::{SiftError, SiftErrorKind};
use sift_pg_base::cstr::write_cstr_buf;
use sift_pg_base::guard::{
    check_status, drop_raw_box, drop_raw_box_opt, err_from_buf, result_to_status, status_out,
};
use sift_pg_base::pg::mem::{
    alloc_typed_with, checked_array_bytes, checked_grow_cap, grow_typed_with, zero_grown_tail,
};

#[test]
fn checked_array_bytes_guards_overflow_and_isize_max() {
    assert_eq!(checked_array_bytes::<u64>(0).ok(), Some(0));
    assert_eq!(checked_array_bytes::<u64>(10).ok(), Some(80));
    assert_eq!(checked_array_bytes::<()>(1234).ok(), Some(0));
    assert!(checked_array_bytes::<()>(isize::MAX as usize + 1).is_err());
    assert!(checked_array_bytes::<u64>(usize::MAX).is_err());
    assert!(checked_array_bytes::<u64>((isize::MAX as usize / 8) + 1).is_err());
    assert_eq!(
        checked_array_bytes::<u64>(isize::MAX as usize / 8).ok(),
        Some((isize::MAX as usize / 8) * 8)
    );
}

#[test]
fn checked_grow_cap_doubles_clamps_and_rejects_excess() {
    assert_eq!(checked_grow_cap(0, 0, 1024).ok(), Some(1));
    assert_eq!(checked_grow_cap(4, 5, 1024).ok(), Some(8));
    assert_eq!(checked_grow_cap(4, 100, 1024).ok(), Some(100));
    assert_eq!(checked_grow_cap(600, 700, 1024).ok(), Some(1024));
    assert_eq!(
        checked_grow_cap(usize::MAX / 2 + 1, 10, 1024).ok(),
        Some(1024)
    );
    assert!(checked_grow_cap(4, 2048, 1024).is_err());
    assert!(checked_grow_cap(4, isize::MAX as usize + 1, usize::MAX).is_err());
}

#[test]
fn alloc_and_grow_typed_with_enforce_overflow_and_zero_tail() {
    let mut called = false;
    let err = alloc_typed_with::<u64>(usize::MAX, |_, _| {
        called = true;
        Ok(core::ptr::null_mut())
    });
    assert!(err.is_err());
    assert!(!called, "allocator must not run when byte size overflows");

    let mut backing = vec![0xAAu64; 2];
    let mut got_align = 0usize;
    let mut got_bytes = 0usize;
    let ptr = alloc_typed_with::<u64>(2, |bytes, align| {
        got_bytes = bytes;
        got_align = align;
        Ok(backing.as_mut_ptr().cast::<u8>())
    });
    assert!(ptr.is_ok());
    assert_eq!(got_bytes, 16);
    assert_eq!(got_align, core::mem::align_of::<u64>());

    let mut grown = vec![0xFFu64; 6];
    grown[0] = 11;
    grown[1] = 22;
    let err_grow = grow_typed_with::<u64>(backing.as_mut_ptr(), usize::MAX / 2, |_, _| {
        Ok(grown.as_mut_ptr().cast::<u8>())
    });
    assert!(err_grow.is_err());

    let out = grow_typed_with::<u64>(backing.as_mut_ptr(), 6, |_raw, bytes| {
        assert_eq!(bytes, 48);
        Ok(grown.as_mut_ptr().cast::<u8>())
    });
    assert!(out.is_ok());
    zero_grown_tail(&mut grown, 2);
    assert_eq!(grown, vec![11, 22, 0, 0, 0, 0]);
}

#[test]
fn result_to_status_status_out_and_check_status_roundtrip() {
    let mut eb = SiftErrBuf::default();
    let mut out = 0u64;
    // SAFETY: `eb` and `out` are live writable stack locals.
    unsafe {
        assert_eq!(result_to_status(&mut eb, Ok(())), SiftStatus::Ok);
        assert_eq!(
            status_out(Ok(42u64), &mut out, &mut eb),
            SiftStatus::Ok
        );
        assert_eq!(out, 42);

        // Null `out` pointer is safely ignored on Ok.
        assert_eq!(
            status_out(Ok(99u64), core::ptr::null_mut(), &mut eb),
            SiftStatus::Ok
        );

        let err = SiftError::invalid("bad parameter");
        let st = result_to_status(&mut eb, Err(err));
        assert_eq!(st, SiftStatus::ErrInvalidParam);
        assert_eq!(eb.msg_str(), "bad parameter");

        let checked = check_status(st, &eb);
        assert!(matches!(
            checked.as_ref().map_err(SiftError::kind),
            Err(SiftErrorKind::InvalidParam { msg }) if msg == "bad parameter"
        ));
        assert!(check_status(SiftStatus::Ok, &eb).is_ok());

        // Error path does not overwrite `out`.
        let st2 = status_out::<u64>(Err(SiftError::oom("oom", "hint")), &mut out, &mut eb);
        assert_eq!(st2, SiftStatus::ErrOom);
        assert_eq!(out, 42);
        assert_eq!(eb.msg_str(), "oom");

        // Null `err_out` still returns the status code without UB.
        assert_eq!(
            result_to_status(core::ptr::null_mut(), Err(SiftError::invalid("x"))),
            SiftStatus::ErrInvalidParam
        );
    }

    let mut arena_eb = SiftErrBuf::default();
    arena_eb.set_args(512, 64);
    let arena_err = err_from_buf(SiftStatus::ErrArenaFull, &arena_eb);
    assert!(matches!(
        arena_err.kind(),
        SiftErrorKind::ArenaFull {
            requested: 512,
            remaining: 64
        }
    ));
}

#[test]
fn write_cstr_buf_handles_empty_truncation_and_nul_termination() {
    let mut buf = [0x55u8; 8];
    assert_eq!(write_cstr_buf(&mut [], b"abc"), 0);
    assert_eq!(write_cstr_buf(&mut buf[..0], b"abc"), 0);
    assert_eq!(buf[0], 0x55);

    assert_eq!(write_cstr_buf(&mut buf[..1], b"abc"), 0);
    assert_eq!(buf[0], 0);

    assert_eq!(write_cstr_buf(&mut buf[..4], b"abcdef"), 3);
    assert_eq!(&buf[..4], b"abc\0");

    assert_eq!(write_cstr_buf(&mut buf[..8], b"hi"), 2);
    assert_eq!(&buf[..3], b"hi\0");
    let _ = 0 as c_char;
}

#[test]
fn drop_raw_box_opt_is_idempotent_and_catches_panicking_drop() {
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct PanickingDrop;
    impl Drop for PanickingDrop {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::Relaxed);
            panic!("drop panic must not unwind across FFI");
        }
    }

    let mut slot = Box::into_raw(Box::new(PanickingDrop));
    // SAFETY: `slot` came from `Box::into_raw`; second call sees null and is a no-op.
    unsafe {
        drop_raw_box_opt(&mut slot);
        assert!(slot.is_null());
        drop_raw_box_opt(&mut slot);
        drop_raw_box::<PanickingDrop>(core::ptr::null_mut());
    }
    assert_eq!(DROPS.load(Ordering::Relaxed), 1);
}
