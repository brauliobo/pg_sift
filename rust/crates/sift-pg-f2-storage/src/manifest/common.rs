use sift_abi::HostRel;
pub use sift_abi::ffi::CSiftExtent;
pub use sift_f2_manifest::manifest_common_abi_types::{
    CSiftFsmPageHdr, CSiftFsmSlabTableHdr, CSiftTailCoarse, SIFT_BLK_SCOPE, SIFT_CDENT_FLAG_TAG_BYTE,
    SIFT_FSM_PAGE_HDR_SIZE,
};
use sift_host::Host as _;
use sift_host::{RelHandle, SiftError};
pub use sift_pg_table::types::CSiftFsmStats;
pub use sift_pg_table::types::CSiftPartTailView;
pub(crate) fn check_c_interrupts() -> Result<(), SiftError> {
    if crate::c::CAbiHost.interrupt_pending() {
        crate::c::CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}
pub(crate) const fn rel_handle(rel: &HostRel) -> RelHandle {
    RelHandle::from_raw(rel.as_ptr())
}
use sift_abi::HostMemCtx;
pub(crate) use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;

pub(crate) use sift_abi::hash::{fmix64 as sift_fmix64, tid_block_bit};
#[inline]
pub fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}
#[inline]
pub(crate) fn corrupt_index_err(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(msg)
}
#[inline]
pub fn internal_err(msg: impl Into<String>) -> SiftError {
    SiftError::invariant(msg)
}
#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::oom("out of memory", String::new())
}
pub use crate::guard::err_from_buf;
pub(crate) use crate::manifest::fm::{
    sift_r3_gen_mcxt_create_try, sift_r3_mcxt_mem_allocated, sift_r3_mcxt_set_parent, sift_r3_pfree,
};
pub(crate) use sift_f2_wire::page::{
    SiftPageOpaque, page_init, page_kind, page_layout_ok, page_seal, page_set_used, page_sum_ok, page_used,
};
pub use sift_pg_base::pg::server::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
#[inline]
pub(crate) unsafe fn try_alloc(cx: &HostMemCtx, bytes: usize, zero: bool, huge: bool) -> Result<*mut u8, SiftError> {
    let flags = (if zero { 0x04 } else { 0 }) | (if huge { 0x01 } else { 0 });
    let p = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::MemoryContextAllocExtended(cx.as_ptr(), bytes.max(1), flags)
        })
    }?;
    if p.is_null() {
        return Err(oom_err());
    }
    Ok(p)
}
#[inline]
pub(crate) unsafe fn try_realloc(ptr: *mut u8, bytes: usize, huge: bool) -> Result<*mut u8, SiftError> {
    use super::core_f2::Cf2Resize;
    let mut a = sift_pg_base::pg_leaf!(Cf2Resize; p0: ptr, u0: bytes.max(1) as u64, b0: huge);
    sift_pg_base::guard::call_host(|err| unsafe { a.call(err) })?;
    let p = a.p1;
    if p.is_null() {
        return Err(oom_err());
    }
    Ok(p)
}
pub use crate::abi::consts::{ACCESS_EXCLUSIVE_LOCK, EXCLUSIVE_LOCK, MAX_ALLOC_SIZE, SHARE_LOCK};
pub use crate::abi::consts::{
    SIFT_CD_ATT_TID_REMAP, SIFT_CDLA_INDEXED_DIR, SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_VER,
};
pub const SIFT_COL_DELTA_MIN_LIVE_ATTRS: core::ffi::c_int = 2;
pub use crate::abi::consts::SIFT_F2_SPLIT_LOCK_BLKNO;
pub use crate::f2::consts::SIFT_COMPAT_PACK_OWNERS;
pub const SIFT_FSM_BLKNO: u32 = 1;
pub use crate::abi::consts::{SIFT_PART_CHANGE, SIFT_PART_TAIL_VER};
pub use crate::f2::consts::{SIFT_L0_SLAB_MAGIC, SIFT_WALK_EAGER};
