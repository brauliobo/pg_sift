pub use crate::host::sift_cache_delete_context;
pub use crate::host::{
    sift_cache_adopt_in, sift_cache_commit, sift_cache_resync_context, sift_cache_room,
};
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod dv;
pub mod gbuf;
pub mod pin_cache;
pub mod slice;
use crate::f2::storage::abi::granule::CStrCell;
use core::ffi::{c_char, c_int, c_void};
pub use dv::*;
pub use gbuf::*;
pub use pin_cache::*;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
pub use slice::*;
pub const SIFT_GBUF_SLICE_BATCH_BYTES: u64 = 4 << 20;
pub use crate::f2::storage::abi::consts::{SIFT_IOS_MAINT_SEQ, SIFT_IOS_SELECTIVE};
pub const SIFT_F2_POINT_READS: u16 = 64;
pub use crate::f2::storage::abi::consts::{SEC_GRANULES, SEC_TID_INDEX};
pub use sift_abi::ffi::CByteRange;
/// C-ABI mirror of `SiftF2Cell` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Cell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: CStrCell,
}
const _: () = assert!(core::mem::size_of::<CByteRange>() == 16);
const _: () = assert!(core::mem::size_of::<CF2Cell>() == 40);
pub use self::{
    sift_cache_commit as sift_r3_gb_cache_commit,
    sift_cache_resync_context as sift_r3_gb_cache_resync_cx,
    sift_cache_room as sift_r3_gb_cache_room, sift_f2_pin_uncache as sift_r3_gb_pin_uncache,
};
pub use sift_pg_table::types::{CGbufPtr, CPinPtr};
#[inline]
pub unsafe fn sift_cache_delete_cx_raw(cx: *mut sift_abi::HostMemCtx) {
    unsafe { sift_cache_delete_context(cx) };
}
#[inline]
pub unsafe fn sift_cache_adopt_in_raw(
    cx: *mut sift_abi::HostMemCtx,
    parent: *mut sift_abi::HostMemCtx,
) {
    unsafe { sift_cache_adopt_in(cx, parent) };
}
pub use self::{
    sift_cache_adopt_in_raw as sift_r3_gb_cache_adopt_in,
    sift_cache_delete_cx_raw as sift_r3_gb_cache_delete_cx,
};
#[inline]
pub unsafe fn sift_r3_gb_cache_create_cx_in(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::HostMemCtx {
    let mut out = core::ptr::null_mut();
    let st = unsafe { sift_r3_host_cache_create_child(parent, name, &mut out, err) };
    if st == SiftStatus::Ok {
        out
    } else {
        core::ptr::null_mut()
    }
}
#[inline]
pub unsafe fn sift_r3_gb_part_read_bytes_no_page_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut pcopy = *part;
        pcopy.read_page = core::ptr::null_mut();
        pcopy.read_page_mask = 0;
        crate::guard::run_ffi(err, || {
            crate::f2::storage::part::base::read::sift_r3_part_read_bytes(
                rel,
                (&raw const pcopy),
                off,
                len,
                dst,
            )
        })
    }
}
#[inline]
pub unsafe fn sift_r3_gb_part_read_ranges_no_page_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    ranges: *const CByteRange,
    nr: c_int,
    dst: *mut c_void,
    mode: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut pcopy = *part;
        pcopy.read_page = core::ptr::null_mut();
        pcopy.read_page_mask = 0;
        crate::f2::storage::part::base::read::sift_r3_part_read_ranges(
            rel,
            (&raw const pcopy),
            ranges,
            nr,
            dst.cast(),
            mode,
            err,
        )
    }
}
pub use crate::f2::storage::granule::core::sift_rs_granule_open_part as sift_r3_gb_granule_open_part_try;
pub use crate::f2::storage::root::stor::{
    sift_r3_gb_count_dv_full_load, sift_r3_gb_count_dv_v2_neg_hit, sift_r3_gb_lru_hold,
    sift_r3_gb_patch_try,
};
pub(crate) use crate::pg::externs::sift_r3_host_cache_create_child;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_l0_gbuf: sift_pg_base::FnTable<4> =
    sift_pg_base::FnTable([
        dv::sift_f2_pin_dv as *const ::core::ffi::c_void,
        dv::sift_f2_pin_dv_granule as *const ::core::ffi::c_void,
        pin_cache::sift_f2_pin_release as *const ::core::ffi::c_void,
        pin_cache::sift_f2_pin_uncache as *const ::core::ffi::c_void,
    ]);
