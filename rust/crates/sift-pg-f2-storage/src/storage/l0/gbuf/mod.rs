pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod dv;
pub mod gbuf;
pub mod pin_cache;
pub mod slice;

use core::ffi::CStr;
pub use dv::*;
pub use gbuf::*;
pub use pin_cache::*;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use slice::*;
pub const SIFT_GBUF_SLICE_BATCH_BYTES: u64 = 4 << 20;
pub use crate::f2::storage::abi::consts::{SIFT_IOS_MAINT_SEQ, SIFT_IOS_SELECTIVE};
pub const SIFT_F2_POINT_READS: u16 = 64;
pub use crate::f2::storage::abi::consts::{SEC_GRANULES, SEC_TID_INDEX};
pub use sift_abi::ffi::CByteRange;
pub use sift_pg_table::types::CF2Cell;
const _: () = assert!(core::mem::size_of::<CByteRange>() == 16);
const _: () = assert!(core::mem::size_of::<CF2Cell>() == 40);
pub use self::sift_f2_pin_uncache as sift_r3_gb_pin_uncache;
pub use sift_pg_table::types::{CSiftF2GranuleBuf, CSiftF2PartPin};
#[inline]
pub unsafe fn sift_cache_delete_cx_raw(cx: Option<&sift_abi::HostMemCtx>) {
    if let Some(cx) = cx {
        unsafe { (crate::host::bindings().crt.sift_cache_delete_context)(cx.as_ptr()) }
    }
}
#[inline]
pub unsafe fn sift_cache_adopt_in_raw(cx: &sift_abi::HostMemCtx, parent: &sift_abi::HostMemCtx) {
    unsafe { (crate::host::bindings().crt.sift_cache_adopt_in)(cx.as_ptr(), parent.as_ptr()) };
}
#[inline]
pub unsafe fn sift_r3_gb_cache_create_cx_in(
    parent: &sift_abi::HostMemCtx,
    name: &CStr,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::HostMemCtx {
    let mut out = core::ptr::null_mut();
    let st = unsafe { sift_r3_host_cache_create_child(parent.as_ptr(), name.as_ptr(), &mut out, err) };
    if st == SiftStatus::Ok { out } else { core::ptr::null_mut() }
}
pub use crate::f2::storage::granule::core::sift_rs_granule_open_part as sift_r3_gb_granule_open_part_try;
pub use crate::f2::storage::root::stor::{
    sift_r3_gb_count_dv_full_load, sift_r3_gb_count_dv_v2_neg_hit, sift_r3_gb_lru_hold, sift_r3_gb_patch_try,
};
pub use crate::pg::externs::sift_r3_host_cache_create_child;
#[unsafe(no_mangle)]
pub static sift_vtbl_f2_storage_storage_l0_gbuf: sift_pg_base::FnTable<3> = sift_pg_base::FnTable([
    dv::sift_f2_pin_dv_granule as *const (),
    pin_cache::sift_f2_pin_release as *const (),
    pin_cache::sift_f2_pin_uncache as *const (),
]);
