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

    let sql_err = SiftError::new(sift_host::SiftErrorKind::HostSqlState {
        sqlstate: 0x0500_0005,
        msg: "temporary file size exceeds \"temp_file_limit\" (3072kB)".to_owned(),
        detail: String::new(),
        hint: String::new(),
    });
    sql_err.write_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrHostPropagate as u32);
    assert_eq!(eb.arg0, 0x0500_0005);
    assert_eq!(
        SiftError::from_err_buf(SiftStatus::from_u32(eb.status), &eb),
        sql_err
    );
}
