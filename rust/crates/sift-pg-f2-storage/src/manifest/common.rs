pub use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_host::{Host, RelHandle, SiftError};
/// C-ABI mirror of `SiftFsmSlabTable` header (`src/core/f2/meta.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmSlabTableHdr {
    pub nslabs: u32,
    pub chain: u32,
}
pub use sift_pg_table::types::CSiftFsmStats;
/// C-ABI mirror of `SiftTailCoarse` (`src/core/f2/meta.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTailCoarse {
    pub reusable: u64,
    pub quarantine: u64,
    pub meta_free: u64,
    pub struct_pending: u64,
    pub beyond_hw: u64,
    pub total: u64,
}
pub use sift_pg_table::types::CSiftPartTailView;
pub(crate) fn check_c_interrupts() -> Result<(), SiftError> {
    if crate::c::CAbiHost.interrupt_pending() {
        crate::c::CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}
pub(crate) unsafe fn req_ref<'a, T>(p: *const T, fn_name: &str) -> Result<&'a T, SiftError> {
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::invalid(format!("{fn_name}: null pointer")))
}
pub(crate) unsafe fn req_mut<'a, T>(p: *mut T, fn_name: &str) -> Result<&'a mut T, SiftError> {
    unsafe { p.as_mut() }
        .ok_or_else(|| SiftError::invalid(format!("{fn_name}: null output pointer")))
}
pub(crate) unsafe fn opt_page_mut<'a>(
    page: *mut u8,
    label: &str,
) -> Result<Option<&'a mut [u8; SIFT_RS_BLCKSZ]>, SiftError> {
    if page.is_null() {
        Ok(None)
    } else {
        Ok(Some(unsafe { page_mut(page, label) }?))
    }
}
pub(crate) unsafe fn page_ref_and_out<'a, T>(
    page: *const u8,
    out: *mut T,
    fn_name: &str,
) -> Result<(&'a [u8; SIFT_RS_BLCKSZ], &'a mut T), SiftError> {
    unsafe { Ok((page_ref(page, fn_name)?, req_mut(out, fn_name)?)) }
}
pub(crate) fn require_rel(rel: *mut HostRel, fn_name: &str) -> Result<RelHandle, SiftError> {
    if rel.is_null() {
        return Err(SiftError::invalid(format!(
            "{fn_name}: relation handle must not be null"
        )));
    }
    Ok(RelHandle::from_raw(rel))
}
pub(crate) unsafe fn page_ref<'a>(
    page: *const u8,
    fn_name: &str,
) -> Result<&'a [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::invalid(format!(
            "{fn_name}: page pointer must not be null"
        )));
    }
    Ok(unsafe { &*page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}
pub(crate) unsafe fn page_mut<'a>(
    page: *mut u8,
    fn_name: &str,
) -> Result<&'a mut [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::invalid(format!(
            "{fn_name}: page pointer must not be null"
        )));
    }
    Ok(unsafe { &mut *page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}
pub(crate) unsafe fn in_slice<'a, T>(
    ptr: *const T,
    n: usize,
    label: &str,
) -> Result<&'a [T], SiftError> {
    if n == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(SiftError::invalid(format!(
            "{label}: pointer must not be null"
        )));
    }
    Ok(unsafe { sift_pg_base::guard::opt_slice(ptr, n) })
}
pub(crate) unsafe fn write_out_slice<T: Copy>(
    items: &[T],
    out: *mut T,
    out_cap: usize,
    out_n: *mut u32,
    fn_name: &str,
) -> Result<(), SiftError> {
    unsafe {
        let Some(n_dst) = out_n.as_mut() else {
            return Err(SiftError::invalid(format!(
                "{fn_name}: out_n must not be null"
            )));
        };
        if items.len() > out_cap {
            return Err(SiftError::range(format!(
                "{fn_name}: {} items exceed output capacity {out_cap}",
                items.len()
            )));
        }
        if !items.is_empty() {
            if out.is_null() {
                return Err(SiftError::invalid(format!(
                    "{fn_name}: out must not be null"
                )));
            }
            sift_pg_base::guard::write_slice(out, items.as_ref());
        }
        *n_dst = items.len() as u32;
        Ok(())
    }
}
pub(crate) use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub(crate) use sift_f2_wire::page_ops::{sift_fmix64, sift_tid_block_bit};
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
#[inline]
pub(crate) fn err_from_buf_u32(raw: u32, eb: &SiftErrBuf) -> SiftError {
    let st = match raw {
        1 => SiftStatus::ErrCorruptIndex,
        2 => SiftStatus::ErrCorruptData,
        5 => SiftStatus::ErrLimit,
        6 => SiftStatus::ErrUnsupported,
        8 => SiftStatus::ErrInvalidParam,
        14 => SiftStatus::ErrOom,
        15 => SiftStatus::ErrCanceled,
        20 => SiftStatus::ErrInvariant,
        _ => SiftStatus::ErrHostPropagate,
    };
    err_from_buf(st, eb)
}
pub use crate::guard::err_from_buf;
pub use crate::manifest::fm::sift_r3_current_mcxt;
pub(crate) use crate::manifest::fm::{
    sift_r3_alloc_size_valid, sift_r3_gen_mcxt_create_try, sift_r3_mcxt_mem_allocated,
    sift_r3_mcxt_set_parent, sift_r3_palloc_try, sift_r3_pfree, sift_r3_repalloc_try,
    sift_r3_top_xact_mcxt,
};
pub use sift_f2_wire::page_ops::page_set_used;
pub(crate) use sift_f2_wire::page_ops::{
    page_get_used, page_init_part, page_layout_ok, page_opaque_flags, page_opaque_gen,
    page_opaque_type, page_seal, page_sum_ok,
};
pub use sift_pg_base::pg::server::{sift_r3_mcxt_delete, sift_r3_mcxt_reset};
#[inline]
pub(crate) unsafe fn try_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut u8, SiftError> {
    let p = unsafe { sift_r3_palloc_try(cx, bytes.max(1), zero, huge) }?;
    if p.is_null() {
        return Err(oom_err());
    }
    Ok(p)
}
#[inline]
pub(crate) unsafe fn try_realloc(
    ptr: *mut u8,
    bytes: usize,
    huge: bool,
) -> Result<*mut u8, SiftError> {
    let p = unsafe { sift_r3_repalloc_try(ptr, bytes.max(1), huge) }?;
    if p.is_null() {
        return Err(oom_err());
    }
    Ok(p)
}
pub use crate::abi::consts::{ACCESS_EXCLUSIVE_LOCK, EXCLUSIVE_LOCK, MAX_ALLOC_SIZE, SHARE_LOCK};
pub const SIFT_BLK_SCOPE: u32 = 11;
pub const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;
pub use crate::abi::consts::{
    SIFT_CD_ATT_TID_REMAP, SIFT_CDLA_INDEXED_DIR, SIFT_COL_DELTA_ANCHOR_MAGIC,
    SIFT_COL_DELTA_ANCHOR_VER,
};
pub const SIFT_COL_DELTA_MIN_LIVE_ATTRS: core::ffi::c_int = 2;
pub use crate::abi::consts::SIFT_F2_SPLIT_LOCK_BLKNO;
pub use crate::f2::consts::SIFT_COMPAT_PACK_OWNERS;
pub const SIFT_FSM_BLKNO: u32 = 1;
pub const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;
pub use crate::abi::consts::{SIFT_PART_CHANGE, SIFT_PART_TAIL_VER};
pub use crate::f2::consts::{SIFT_L0_SLAB_MAGIC, SIFT_WALK_EAGER};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmPageHdr {
    pub magic: u32,
    pub flags: u16,
    pub size_class: u16,
    pub crc32c: u32,
    pub nentries: u32,
    pub next_blk: u32,
    pub pad: u32,
}
