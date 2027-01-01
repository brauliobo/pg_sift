use core::mem::{align_of, offset_of, size_of};

use sift_abi::{
    HostBuf, SIFT_RS_ERR_DETAIL_CAP, SIFT_RS_ERR_HINT_CAP, SIFT_RS_ERR_MSG_CAP, SiftErrBuf, SiftRsCpu, SiftStatus,
};

#[test]
fn abi_layouts_match_c_header() {
    assert_eq!(size_of::<SiftStatus>(), 4);
    assert_eq!(size_of::<HostBuf>(), 24);
    assert_eq!(align_of::<HostBuf>(), 8);
    assert_eq!(offset_of!(HostBuf, id), 0);
    assert_eq!(offset_of!(HostBuf, page), 8);
    assert_eq!(offset_of!(HostBuf, blkno), 16);
    assert_eq!(offset_of!(HostBuf, lock_mode), 20);
    assert_eq!(offset_of!(HostBuf, flags), 21);

    assert_eq!(size_of::<SiftRsCpu>(), 12);

    assert_eq!(
        size_of::<SiftErrBuf>(),
        8 + 6 * 4 + SIFT_RS_ERR_MSG_CAP + SIFT_RS_ERR_DETAIL_CAP + SIFT_RS_ERR_HINT_CAP
    );
    assert_eq!(align_of::<SiftErrBuf>(), 8);
    assert_eq!(offset_of!(SiftErrBuf, status), 8);
    assert_eq!(offset_of!(SiftErrBuf, arg0), 12);
    assert_eq!(offset_of!(SiftErrBuf, arg1), 16);
}

#[test]
fn err_buf_uninit_header_initializes_header_and_sentinels() {
    let mut eb = SiftErrBuf::uninit_header();
    assert_eq!(eb.status, SiftStatus::Ok as u32);
    assert_eq!(eb.arg0, 0);
    assert_eq!(eb.arg1, 0);
    assert_eq!(eb.text_prefixes().map(<[_]>::len), [0, 0, 0]);
    assert!(!eb.as_mut_ptr().is_null());
}

#[test]
fn err_buf_utf8_truncation_is_clean() {
    let mut eb = SiftErrBuf::default();
    let repeated = "é".repeat(300); // 600 bytes, 2 bytes per char
    eb.set(SiftStatus::ErrLimit, &repeated, "detail", "hint");
    assert_eq!(eb.status, SiftStatus::ErrLimit as u32);
    assert_eq!(eb.text_prefixes().map(<[_]>::len), [510, 6, 4]);
}

#[test]
fn status_roundtrip() {
    for raw in 0..=21 {
        let st = SiftStatus::from_u32(raw);
        assert_eq!(st as u32, raw);
    }
    assert_eq!(SiftStatus::from_u32(999), SiftStatus::ErrInvariant);
}
