use sift_abi::{SiftErrBuf, SiftStatus};
use sift_alloc::Budget;
use sift_host::SiftError;

#[test]
fn error_roundtrips_through_err_buf() {
    let err = SiftError::limit("too many entries", "Raise work_mem.");
    let mut eb = SiftErrBuf::default();
    err.write_text_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrLimit as u32);
    let decoded = SiftError::from_buf_text(SiftStatus::from_u32(eb.status), &eb);
    assert_eq!(decoded, err);

    let full = SiftError::from(Budget::new(10).charge(11).unwrap_err());
    assert_eq!(full.status(), SiftStatus::ErrLimit);
    assert_eq!(full.to_string(), "memory budget is full (11 bytes needed, 10 free)");

    let arena = SiftError::arena_full(64, 16);
    arena.write_text_to_buf(&mut eb);
    assert_eq!((eb.arg0, eb.arg1), (64, 16));
    assert_eq!(SiftError::from_buf_text(SiftStatus::from_u32(eb.status), &eb), arena);

    let sql_err = SiftError::host_sqlstate(0x0500_0005, "temporary file size exceeds \"temp_file_limit\" (3072kB)");
    sql_err.write_text_to_buf(&mut eb);
    assert_eq!(eb.status, SiftStatus::ErrHostPropagate as u32);
    assert_eq!(eb.arg0, 0x0500_0005);
    assert_eq!(SiftError::from_buf_text(SiftStatus::from_u32(eb.status), &eb), sql_err);
}
