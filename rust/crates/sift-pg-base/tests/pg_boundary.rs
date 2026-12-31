#![cfg(all(feature = "host-pg", feature = "testing"))]

#[path = "common/no_server.rs"]
mod no_server;

#[test]
fn host_error_reads_only_initialized_prefixes() {
    use sift_abi::{SiftErrBuf, SiftErrBufUninit, SiftStatus};
    use sift_pg_base::guard;
    let mut buf = SiftErrBufUninit::new();
    buf.msg[0].write(b'x');
    buf.msg_len = 1;
    buf.detail[0].write(b'y');
    buf.detail_len = 1;
    buf.hint[0].write(b'z');
    buf.hint_len = 1;
    let status = SiftStatus::ErrInvalidParam;
    buf.status = status as u32;
    let mut out = SiftErrBuf::zero();
    // SAFETY: each length describes exactly one initialized byte.
    unsafe {
        let error = guard::err_from_uninit(status, &buf);
        guard::write_error(&mut out, &error);
    }
    let mut expected = SiftErrBuf::zero();
    expected.set(status, "x", "y", "z");
    assert_eq!(guard::err_from_buf(status, &expected).kind(), guard::err_from_buf(status, &out).kind());
}

#[test]
fn null_lists_have_no_cells_or_remaining_items() {
    use core::ptr::null;
    use sift_pg_base::pg::{self, ast};
    // SAFETY: PostgreSQL represents an empty list with null.
    unsafe {
        assert_eq!(pg::list_len(null()), 0);
        assert!(pg::list_nth::<u8>(null(), usize::MAX).is_none());
        assert!(pg::list_nth_int(null(), 0).is_none());
        assert!(pg::list_nth_oid(null(), 0).is_none());
        assert_eq!(pg::list_iter::<u8>(null()).len(), 0);
        assert_eq!(pg::list_oids(null()).next(), None);
        assert_eq!(ast::list_iter_int(null()).next(), None);
        assert_eq!(ast::list_iter_ptr::<u8>(null()).next(), None);
        assert_eq!(ast::list_iter_oid(null()).next(), None);
        assert!(ast::var_info(null()).is_none());
        assert!(ast::bms_is_empty(null()));
        assert_eq!(ast::bms_iter(null()).next(), None);
    }
}

#[test]
fn host_try_forwards_errors_and_catches_unwinds() {
    use sift_abi::{SiftErrBuf, SiftStatus};
    use sift_pg_base::guard::run_host_try;
    let mut out = SiftErrBuf::zero();
    // SAFETY: out is initialized and exclusively available to the outer guard.
    unsafe {
        let status = run_host_try(&mut out, |eb| {
            eb.set_args(5, 3);
            SiftStatus::ErrArenaFull
        });
        assert_eq!(status, SiftStatus::ErrArenaFull);
        assert_eq!((out.arg0, out.arg1), (5, 3));
        assert_eq!(run_host_try(&mut out, |_| panic!("callback")), SiftStatus::ErrPanic);
    }
}
