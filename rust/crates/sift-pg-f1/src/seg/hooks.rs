pub(crate) use self::sift_r3_f1bm_colz_decompress as sift_colz_decompress;
use crate::abi::consts::ACCESS_SHARE_LOCK;
pub(crate) use crate::core::chunk_dec::sift_rs_cchunk_decode as sift_r3_cchunk_decode;
pub(crate) use crate::core::unit_read::sift_rs_cunit_chunk as sift_r3_cunit_chunk;
pub(crate) use crate::ks::run::{
    sift_rs_ks_close as sift_r3_keystore_close, sift_rs_ks_string as sift_r3_keystore_string,
};
use crate::seg::SiftColSegmentC;
pub(crate) use crate::seg::core_exports::{
    sift_rs_cseg_unit as sift_r3_cseg_unit, sift_rs_cseg_unit_fill as sift_r3_cseg_unit_fill,
    sift_rs_cseg_unit_head as sift_r3_cseg_unit_head, sift_rs_seg_read as sift_r3_seg_read,
    sift_rs_seg_read_stream as sift_r3_seg_read_stream, sift_rs_unit_dirty as sift_r3_unit_dirty,
};
pub(crate) use crate::seg::dict_exports::{
    sift_rs_cseg_dict as sift_r3_cseg_dict, sift_rs_cseg_dict_get as sift_r3_cseg_dict_get,
    sift_rs_seg_dict_look as sift_r3_seg_dict_look,
};
pub(crate) use crate::seg::gorder::core_exports::{
    sift_rs_cseg_gorder_chunk as sift_r3_cseg_gorder_chunk, sift_rs_cseg_gorder_ngroups as sift_r3_cseg_gorder_ngroups,
    sift_rs_cseg_gorder_range as sift_r3_cseg_gorder_range, sift_rs_cseg_gorder_slot as sift_r3_cseg_gorder_slot,
    sift_rs_seg_gord_grp_read as sift_r3_seg_gord_grp_read, sift_rs_seg_gord_probe_ok as sift_r3_seg_gord_probe_ok,
};
pub(crate) use crate::seg::gorder::scan::{
    sift_rs_seg_gord_addrs as sift_r3_seg_gord_addrs, sift_rs_seg_gord_seek as sift_r3_seg_gord_seek,
};
pub(crate) use crate::seg::points::{
    sift_rs_seg_point_list_count as sift_r3_seg_point_list_count,
    sift_rs_seg_point_list_read as sift_r3_seg_point_list_read, sift_rs_seg_tid_slot_read as sift_r3_seg_tid_slot_read,
};
use crate::seg::segment::Segment;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub static mut sift_test_seg_flip_at: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_col_gorder_decoded: i64;
    pub fn sift_r3_seg_note_corrupt_rel(seg: *const SiftColSegmentC);
}
pub(crate) use crate::leaf::segment_callbacks::{
    sift_r3_f1bm_colz_decompress, sift_r3_live_audit, sift_r3_live_corrupt_report, sift_r3_live_repair,
    sift_r3_make_stringinfo, sift_r3_sr_point,
};
#[inline]
pub(crate) unsafe fn seg_direct_status(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    st: SiftStatus,
) -> SiftStatus {
    if st == SiftStatus::ErrCorruptIndex {
        unsafe { sift_r3_seg_note_corrupt_rel(seg) };
    }
    st
}
pub(crate) unsafe fn seg_direct_result<T>(
    seg: *const sift_pg_col::host::types::SiftColSegmentC,
    res: Result<T, SiftError>,
) -> Result<T, SiftError> {
    if let Err(ref e) = res
        && e.status() == SiftStatus::ErrCorruptIndex
    {
        unsafe { sift_r3_seg_note_corrupt_rel(seg) };
    }
    res
}
pub(crate) use crate::seg::core::sift_cseg_unit_of_sb as sift_r3_cseg_unit_of_sb;
#[inline]
pub unsafe fn sift_r3_keystore_open_epoch(
    oid: u32,
    epoch: u32,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::ks::run::sift_rs_ks_open_epoch(oid, ACCESS_SHARE_LOCK, u64::from(epoch), out, err) }
}
/// Runs `read` and reports to the backend when it finds damage.
pub(crate) fn seg_checked<'s, T>(
    seg: Segment<'s>,
    read: impl FnOnce(Segment<'s>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    // SAFETY: the segment is open.
    unsafe { seg_direct_result(seg.as_ptr(), read(seg)) }
}
