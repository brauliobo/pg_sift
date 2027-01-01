pub(crate) use crate::ks::run::{
    sift_rs_ks_close as sift_r3_keystore_close, sift_rs_ks_string as sift_r3_keystore_string,
};
use crate::seg::SiftColSegmentC;
use crate::seg::segment::Segment;
use sift_abi::SiftStatus;
use sift_host::SiftError;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub static mut sift_test_seg_flip_at: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_col_gorder_decoded: i64;
    pub fn sift_r3_seg_note_corrupt_rel(seg: *const SiftColSegmentC);
}
pub(crate) use crate::leaf::segment_callbacks::sift_r3_sr_point;
#[inline]
pub(crate) fn seg_direct_status(seg: &SiftColSegmentC, st: SiftStatus) -> SiftStatus {
    if st == SiftStatus::ErrCorruptIndex {
        unsafe { sift_r3_seg_note_corrupt_rel(seg) };
    }
    st
}
pub(crate) fn seg_direct_result<T>(seg: &SiftColSegmentC, res: Result<T, SiftError>) -> Result<T, SiftError> {
    if let Err(ref e) = res {
        seg_direct_status(seg, e.status());
    }
    res
}
/// Runs `read` and reports to the backend when it finds damage.
pub(crate) fn seg_checked<'s, T>(
    seg: Segment<'s>,
    read: impl FnOnce(Segment<'s>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    seg_direct_result(&seg, read(seg))
}
