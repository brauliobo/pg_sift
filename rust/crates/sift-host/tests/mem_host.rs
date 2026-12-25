#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_abi::{SIFT_LOG_NOTICE, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_alloc::ArenaFull;
use sift_host::{Host, MemHost, RelHandle, SiftError, check_interrupts};

#[test]
fn error_roundtrips_through_err_buf() {
    let err = SiftError::limit("too many entries", "Raise work_mem.");
    let mut eb = SiftErrBuf::zeroed();
    err.write_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrLimit as u32);
    let decoded = SiftError::from_err_buf(SiftStatus::from_u32(eb.status), &eb);
    assert_eq!(decoded, err);

    let full: SiftError = ArenaFull {
        requested: 64,
        remaining: 16,
    }
    .into();
    full.write_to_buf(&mut eb);
    assert_eq!(eb.arg0, 64);
    assert_eq!(eb.arg1, 16);
    assert_eq!(
        SiftError::from_err_buf(SiftStatus::from_u32(eb.status), &eb),
        full
    );

    let sql_err = SiftError::HostSqlState {
        sqlstate: 0x0500_0005,
        msg: "temporary file size exceeds \"temp_file_limit\" (3072kB)".to_owned(),
        detail: String::new(),
        hint: String::new(),
    };
    sql_err.write_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrHostPropagate as u32);
    assert_eq!(eb.arg0, 0x0500_0005);
    assert_eq!(
        SiftError::from_err_buf(SiftStatus::from_u32(eb.status), &eb),
        sql_err
    );
}

#[test]
fn error_constructors_and_with_detail_roundtrip() {
    let cases = [
        (
            SiftError::corrupt_index("bad meta").with_detail("block 0"),
            SiftStatus::ErrCorruptIndex,
        ),
        (
            SiftError::corrupt_data("truncated payload").with_detail("len 4"),
            SiftStatus::ErrCorruptData,
        ),
        (
            SiftError::corrupt_other_data("bad tuple"),
            SiftStatus::ErrCorruptOtherData,
        ),
        (
            SiftError::corrupt_other_index("bad other idx"),
            SiftStatus::ErrCorruptOtherIndex,
        ),
        (SiftError::invalid("null arg"), SiftStatus::ErrInvalidParam),
        (SiftError::range("out of bounds"), SiftStatus::ErrRange),
        (SiftError::syntax("bad clause"), SiftStatus::ErrSyntax),
        (
            SiftError::oom("allocation failed", "Raise work_mem."),
            SiftStatus::ErrOom,
        ),
        (
            SiftError::work_mem("budget exceeded"),
            SiftStatus::ErrWorkMem,
        ),
        (SiftError::invariant("impossible"), SiftStatus::ErrInvariant),
        (
            SiftError::limit("too wide", "Reduce columns.").with_detail("got 999"),
            SiftStatus::ErrLimit,
        ),
    ];

    for (err, expected_status) in cases {
        assert_eq!(err.status(), expected_status);
        let mut eb = SiftErrBuf::zeroed();
        err.write_to_buf(&mut eb);
        assert_eq!(eb.status, expected_status as u32);
        let decoded = SiftError::from_err_buf(SiftStatus::from_u32(eb.status), &eb);
        assert_eq!(decoded, err);
    }
}

#[test]
fn mem_host_pages_interrupts_and_fault_injection() {
    let host = MemHost::new();
    assert!(check_interrupts(&host).is_ok());
    host.set_canceled(true);
    assert_eq!(check_interrupts(&host), Err(SiftError::Canceled));
    host.set_canceled(false);

    let mut page = [0u8; SIFT_RS_BLCKSZ];
    page[0] = 0x5A;
    page[SIFT_RS_BLCKSZ - 1] = 0xA5;
    host.put_page(7, page);

    let mut out = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(RelHandle::null(), 7, &mut out).unwrap();
    assert_eq!(out[0], 0x5A);
    assert_eq!(out[SIFT_RS_BLCKSZ - 1], 0xA5);

    host.set_fail_blkno(7);
    let err = host.read_page(RelHandle::null(), 7, &mut out).unwrap_err();
    assert_eq!(err.status(), SiftStatus::ErrHostPropagate);

    host.log(SIFT_LOG_NOTICE, "hello");
    assert_eq!(
        host.take_logs(),
        vec![(SIFT_LOG_NOTICE, "hello".to_owned())]
    );
}
