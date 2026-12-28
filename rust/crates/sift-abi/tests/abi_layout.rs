use core::mem::{align_of, offset_of, size_of};

use sift_abi::{
    HostBuf, SIFT_RS_ERR_DETAIL_CAP, SIFT_RS_ERR_HINT_CAP, SIFT_RS_ERR_MSG_CAP, SiftErrBuf,
    SiftErrBufUninit, SiftHostBlockRead, SiftHostSliceCopy, SiftRsCpu, SiftStatus,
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
    assert_eq!(size_of::<SiftHostBlockRead>(), 8);
    assert_eq!(size_of::<SiftHostSliceCopy>(), 16);

    assert_eq!(
        size_of::<SiftErrBuf>(),
        6 * 4 + SIFT_RS_ERR_MSG_CAP + SIFT_RS_ERR_DETAIL_CAP + SIFT_RS_ERR_HINT_CAP
    );
    assert_eq!(offset_of!(SiftErrBuf, msg), 24);
    assert_eq!(offset_of!(SiftErrBuf, detail), 24 + SIFT_RS_ERR_MSG_CAP);
    assert_eq!(
        offset_of!(SiftErrBuf, hint),
        24 + SIFT_RS_ERR_MSG_CAP + SIFT_RS_ERR_DETAIL_CAP
    );

    assert_eq!(size_of::<SiftErrBufUninit>(), size_of::<SiftErrBuf>());
    assert_eq!(align_of::<SiftErrBufUninit>(), align_of::<SiftErrBuf>());
    assert_eq!(
        offset_of!(SiftErrBufUninit, status),
        offset_of!(SiftErrBuf, status)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, arg0),
        offset_of!(SiftErrBuf, arg0)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, arg1),
        offset_of!(SiftErrBuf, arg1)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, msg_len),
        offset_of!(SiftErrBuf, msg_len)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, detail_len),
        offset_of!(SiftErrBuf, detail_len)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, hint_len),
        offset_of!(SiftErrBuf, hint_len)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, msg),
        offset_of!(SiftErrBuf, msg)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, detail),
        offset_of!(SiftErrBuf, detail)
    );
    assert_eq!(
        offset_of!(SiftErrBufUninit, hint),
        offset_of!(SiftErrBuf, hint)
    );
}

#[test]
fn err_buf_uninit_header_initializes_header_and_sentinels() {
    let mut eb = SiftErrBuf::uninit_header();
    assert_eq!(eb.status, SiftStatus::Ok as u32);
    assert_eq!(eb.arg0, 0);
    assert_eq!(eb.arg1, 0);
    assert_eq!(eb.msg_len, 0);
    assert_eq!(eb.detail_len, 0);
    assert_eq!(eb.hint_len, 0);
    assert!(!eb.as_mut_ptr().is_null());
}

#[test]
fn err_buf_utf8_truncation_is_clean() {
    let mut eb = SiftErrBuf::default();
    let repeated = "é".repeat(300); // 600 bytes, 2 bytes per char
    eb.set(SiftStatus::ErrLimit, &repeated, "detail", "hint");
    assert_eq!(eb.status, SiftStatus::ErrLimit as u32);
    assert_eq!(eb.msg_len as usize, 510);
    assert_eq!(eb.msg[510], 0);
    assert_eq!(eb.msg_str().len(), 510);
    assert_eq!(eb.detail_str(), "detail");
    assert_eq!(eb.hint_str(), "hint");
}

#[test]
fn status_roundtrip() {
    for raw in 0..=21 {
        let st = SiftStatus::from_u32(raw);
        assert_eq!(st as u32, raw);
    }
    assert_eq!(SiftStatus::from_u32(999), SiftStatus::ErrInvariant);
}
