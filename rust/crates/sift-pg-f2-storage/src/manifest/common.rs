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
use core::mem::MaybeUninit;
pub(crate) use sift_f2_wire::page::{
    SiftPageOpaque, page_init, page_kind, page_layout_ok, page_seal, page_set_used, page_sum_ok, page_used,
};
use sift_pg_base::pg::PgSlice;
pub use sift_pg_base::pg::server::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};

pub(crate) fn try_alloc<T>(cx: &HostMemCtx, len: usize, huge: bool) -> Result<PgSlice<'_, MaybeUninit<T>>, SiftError> {
    let bytes = len.checked_mul(size_of::<T>()).ok_or_else(oom_err)?;
    unsafe {
        let p = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::MemoryContextAllocExtended(cx.as_ptr(), bytes.max(1), i32::from(huge))
        })?;
        PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(p.cast(), len)).ok_or_else(oom_err)
    }
}
pub(crate) unsafe fn grow_array<'a, T>(
    cx: &'a HostMemCtx,
    old: &'a mut [MaybeUninit<T>],
    len: usize,
) -> Result<PgSlice<'a, MaybeUninit<T>>, SiftError> {
    if old.is_empty() { try_alloc(cx, len, false) } else { unsafe { try_realloc(old, len, false) } }
}
pub(crate) unsafe fn try_realloc<T>(
    old: &mut [MaybeUninit<T>],
    len: usize,
    huge: bool,
) -> Result<PgSlice<'_, MaybeUninit<T>>, SiftError> {
    use super::core_f2::Cf2Resize;
    let bytes = len.checked_mul(size_of::<T>()).ok_or_else(oom_err)?;
    let mut a = sift_pg_base::pg_leaf!(Cf2Resize; p0: old.as_mut_ptr().cast::<u8>(), u0: bytes.max(1) as u64, b0: huge);
    sift_pg_base::guard::call_host(|err| unsafe { a.call(err) })?;
    unsafe { PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(a.p1.cast(), len)) }.ok_or_else(oom_err)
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
