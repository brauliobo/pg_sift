//! Shared ABI types, page helpers, and host wrappers for `f2::manifest`.

use core::ffi::c_void;

use sift_abi::{HostRel, SIFT_RS_BLCKSZ};
use sift_f2_fsm::FsmStats;
use sift_f2_fsm::wire::SIFT_FSM_NCLASSES;
use sift_f2_manifest::part_tail::PartTailView;
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftL0Bounds};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

pub use sift_abi::ffi::CSiftExtent;
/// C-ABI mirror of `SiftFsmSlabTable` header (`src/core/f2/fsm/fsm.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmSlabTableHdr {
    pub nslabs: u32,
    pub chain: u32,
}

/// C-ABI mirror of `SiftFsmStats` (`src/core/f2/fsm/fsm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmStats {
    pub class_blocks: [u64; SIFT_FSM_NCLASSES],
    pub class_extents: [u32; SIFT_FSM_NCLASSES],
    pub meta_free: u64,
    pub meta_total: u64,
    pub struct_pending_blocks: u64,
    pub meta_idle: u64,
    pub quarantine_blocks: u64,
    pub tail_blocks: u64,
    pub quarantine_extents: u32,
    pub pages: u32,
}

impl From<FsmStats> for CSiftFsmStats {
    fn from(s: FsmStats) -> Self {
        Self {
            class_blocks: s.class_blocks,
            class_extents: s.class_extents,
            meta_free: s.meta_free,
            meta_total: s.meta_total,
            struct_pending_blocks: s.struct_pending_blocks,
            meta_idle: s.meta_idle,
            quarantine_blocks: s.quarantine_blocks,
            tail_blocks: s.tail_blocks,
            quarantine_extents: s.quarantine_extents,
            pages: s.pages,
        }
    }
}

/// C-ABI mirror of `SiftTailCoarse` (`src/core/f2/fsm/fsm.h`, 48 bytes).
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

/// C-ABI mirror of `SiftPartTailView` (`src/core/f2/manifest/tail.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartTailView {
    pub tail_blk: u32,
    pub tail_gen: u64,
    pub tail_seq: u64,
    pub tail_ver: u16,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
    pub tail_backed: bool,
    pub has_col_delta: bool,
    pub cd_entries: *mut c_void,
    pub ncd_entries: i32,
    pub cd_cov: *mut c_void,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
    pub cd_mask: u32,
}

impl CSiftPartTailView {
    pub fn none(tail_backed: bool) -> Self {
        Self {
            tail_blk: sift_abi::pg::INVALID_BLOCK_NUMBER,
            tail_gen: 0,
            tail_seq: 0,
            tail_ver: 0,
            l0_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            l0_pages: 0,
            l0_rows: 0,
            pd_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            pd_pages: 0,
            pd_recs: 0,
            col_delta: SiftColDeltaAnchor::none(),
            l0_bounds: SiftL0Bounds::default(),
            tail_backed,
            has_col_delta: false,
            cd_entries: core::ptr::null_mut(),
            ncd_entries: 0,
            cd_cov: core::ptr::null_mut(),
            ncd_cov: 0,
            cd_cov_complete: false,
            cd_mask: 0,
        }
    }

    pub fn to_core(&self) -> PartTailView {
        PartTailView::from(self)
    }
}

impl From<PartTailView> for CSiftPartTailView {
    fn from(tv: PartTailView) -> Self {
        let mut out = Self::none(tv.tail_backed);
        out.tail_blk = tv.tail_blk.as_u32();
        out.tail_gen = tv.tail_gen;
        out.tail_seq = tv.tail_seq;
        out.tail_ver = tv.tail_ver;
        out.l0_head = tv.l0_head.as_u32();
        out.l0_pages = tv.l0_pages;
        out.l0_rows = tv.l0_rows;
        out.pd_head = tv.pd_head.as_u32();
        out.pd_pages = tv.pd_pages;
        out.pd_recs = tv.pd_recs;
        out.col_delta = tv.col_delta;
        out.l0_bounds = tv.l0_bounds;
        out.has_col_delta = tv.has_col_delta;
        out
    }
}

impl From<&CSiftPartTailView> for PartTailView {
    fn from(v: &CSiftPartTailView) -> Self {
        Self {
            tail_backed: v.tail_backed,
            has_col_delta: v.has_col_delta,
            tail_blk: BlockNo::new(v.tail_blk),
            l0_head: BlockNo::new(v.l0_head),
            pd_head: BlockNo::new(v.pd_head),
            tail_gen: v.tail_gen,
            tail_seq: v.tail_seq,
            tail_ver: v.tail_ver,
            l0_pages: v.l0_pages,
            l0_rows: v.l0_rows,
            pd_pages: v.pd_pages,
            pd_recs: v.pd_recs,
            col_delta: v.col_delta,
            l0_bounds: v.l0_bounds,
        }
    }
}

/// Checks PG interrupts via `CAbiHost`.
pub(crate) fn check_c_interrupts() -> Result<(), SiftError> {
    if crate::c_host::CAbiHost.interrupt_pending() {
        crate::c_host::CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}

/// Non-null immutable pointer unwrap returning `InvalidParam` on null.
///
/// # Safety
/// `p` must be null or point to a valid readable `T`.
pub(crate) unsafe fn req_ref<'a, T>(p: *const T, fn_name: &str) -> Result<&'a T, SiftError> {
    // SAFETY: caller upholds pointer validity when non-null.
    unsafe { p.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{fn_name}: null pointer"),
    })
}

/// Non-null mutable pointer unwrap returning `InvalidParam` on null.
///
/// # Safety
/// `p` must be null or point to a valid writable `T`.
pub(crate) unsafe fn req_mut<'a, T>(p: *mut T, fn_name: &str) -> Result<&'a mut T, SiftError> {
    // SAFETY: caller upholds pointer validity when non-null.
    unsafe { p.as_mut() }.ok_or_else(|| SiftError::InvalidParam {
        msg: format!("{fn_name}: null output pointer"),
    })
}

/// Optional writable page buffer unwrap.
///
/// # Safety
/// When non-null, `page` must point to `SIFT_RS_BLCKSZ` writable bytes.
pub(crate) unsafe fn opt_page_mut<'a>(
    page: *mut u8,
    label: &str,
) -> Result<Option<&'a mut [u8; SIFT_RS_BLCKSZ]>, SiftError> {
    if page.is_null() {
        Ok(None)
    } else {
        // SAFETY: caller guarantees `page` holds `SIFT_RS_BLCKSZ` writable bytes.
        Ok(Some(unsafe { page_mut(page, label) }?))
    }
}

/// Reads a `BLCKSZ` page and unwraps one writable output pointer.
///
/// # Safety
/// `page` must point to `SIFT_RS_BLCKSZ` readable bytes and `out` to a writable `T`.
pub(crate) unsafe fn page_ref_and_out<'a, T>(
    page: *const u8,
    out: *mut T,
    fn_name: &str,
) -> Result<(&'a [u8; SIFT_RS_BLCKSZ], &'a mut T), SiftError> {
    // SAFETY: caller guarantees valid `page` and `out`.
    unsafe { Ok((page_ref(page, fn_name)?, req_mut(out, fn_name)?)) }
}

pub(crate) fn require_rel(rel: *mut HostRel, fn_name: &str) -> Result<RelHandle, SiftError> {
    if rel.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: relation handle must not be null"),
        });
    }
    Ok(RelHandle::from_raw(rel))
}

/// # Safety
/// `page` must be non-null and point to `SIFT_RS_BLCKSZ` readable bytes.
pub(crate) unsafe fn page_ref<'a>(
    page: *const u8,
    fn_name: &str,
) -> Result<&'a [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: page pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `page` points to `SIFT_RS_BLCKSZ` readable bytes.
    Ok(unsafe { &*page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}

/// # Safety
/// `page` must be non-null and point to `SIFT_RS_BLCKSZ` writable bytes.
pub(crate) unsafe fn page_mut<'a>(
    page: *mut u8,
    fn_name: &str,
) -> Result<&'a mut [u8; SIFT_RS_BLCKSZ], SiftError> {
    if page.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: page pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `page` points to `SIFT_RS_BLCKSZ` writable bytes.
    Ok(unsafe { &mut *page.cast::<[u8; SIFT_RS_BLCKSZ]>() })
}

/// Null-safe input slice helper returning `&[]` when `n == 0` and an error if `n > 0` with null `ptr`.
///
/// # Safety
/// When `n > 0`, `ptr` must point to `n` valid readable `T` values.
pub(crate) unsafe fn in_slice<'a, T>(
    ptr: *const T,
    n: usize,
    label: &str,
) -> Result<&'a [T], SiftError> {
    if n == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(SiftError::InvalidParam {
            msg: format!("{label}: pointer must not be null"),
        });
    }
    // SAFETY: caller guarantees `ptr` holds `n` readable `T` values.
    Ok(unsafe { core::slice::from_raw_parts(ptr, n) })
}

/// Writes `items` into a caller-provided output buffer `out[0..out_cap]` and stores
/// `items.len()` into `out_n`, enforcing capacity and null checks.
///
/// # Safety
/// `out` must have room for `out_cap` writable `T` values when `items` is non-empty;
/// `out_n` must be writable.
pub(crate) unsafe fn write_out_slice<T: Copy>(
    items: &[T],
    out: *mut T,
    out_cap: usize,
    out_n: *mut u32,
    fn_name: &str,
) -> Result<(), SiftError> {
    // SAFETY: caller passes a valid writable `out_n`.
    let Some(n_dst) = (unsafe { out_n.as_mut() }) else {
        return Err(SiftError::InvalidParam {
            msg: format!("{fn_name}: out_n must not be null"),
        });
    };
    if items.len() > out_cap {
        return Err(SiftError::Range {
            msg: format!(
                "{fn_name}: {} items exceed output capacity {out_cap}",
                items.len()
            ),
        });
    }
    if !items.is_empty() {
        if out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: format!("{fn_name}: out must not be null"),
            });
        }
        // SAFETY: `out` has capacity `out_cap >= items.len()`.
        unsafe { core::ptr::copy_nonoverlapping(items.as_ptr(), out, items.len()) };
    }
    *n_dst = items.len() as u32;
    Ok(())
}

pub(crate) use sift_abi::hash::SIFT_FIB64;
pub(crate) use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{
    BLCKSZ, Crc32cHasher, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SiftPageType,
};

#[inline]
pub(crate) const fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}

#[inline]
pub(crate) const fn sift_tid_block_bit(tid: u64) -> u64 {
    1u64 << (((tid >> 16).wrapping_mul(SIFT_FIB64)) >> 58)
}

#[inline]
pub(crate) fn corrupt_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn corrupt_index_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[inline]
pub(crate) fn internal_err(msg: impl Into<String>) -> SiftError {
    SiftError::Invariant { msg: msg.into() }
}

#[inline]
pub(crate) fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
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

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    crate::guard::err_from_buf(st, eb)
}

#[inline]
pub(crate) fn page_get_used(page: &[u8; BLCKSZ]) -> u32 {
    let lower = u16::from_ne_bytes([page[12], page[13]]);
    u32::from(lower).saturating_sub(SIFT_PAGE_DATA_OFFSET as u32)
}

#[inline]
pub(crate) fn page_set_used(page: &mut [u8; BLCKSZ], n: u32) {
    let lower = (SIFT_PAGE_DATA_OFFSET as u32 + n) as u16;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
}

#[inline]
pub(crate) fn page_opaque_type(page: &[u8; BLCKSZ]) -> u16 {
    u16::from_ne_bytes([
        page[SIFT_PAGE_SPECIAL_OFFSET],
        page[SIFT_PAGE_SPECIAL_OFFSET + 1],
    ])
}

#[inline]
pub(crate) fn page_opaque_flags(page: &[u8; BLCKSZ]) -> u16 {
    u16::from_ne_bytes([
        page[SIFT_PAGE_SPECIAL_OFFSET + 2],
        page[SIFT_PAGE_SPECIAL_OFFSET + 3],
    ])
}

#[inline]
pub(crate) fn page_opaque_gen(page: &[u8; BLCKSZ]) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&page[SIFT_PAGE_SPECIAL_OFFSET + 8..SIFT_PAGE_SPECIAL_OFFSET + 16]);
    u64::from_ne_bytes(b)
}

#[inline]
pub(crate) fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let lower = u16::from_ne_bytes([page[12], page[13]]) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    special == SIFT_PAGE_SPECIAL_OFFSET
        && lower >= SIFT_PAGE_DATA_OFFSET
        && lower <= upper
        && upper <= special
        && (upper == special || page_opaque_type(page) == SiftPageType::FsmMeta as u16)
}

#[inline]
pub(crate) fn page_payload_crc(page: &[u8; BLCKSZ]) -> u32 {
    let used = page_get_used(page) as usize;
    let upper = u16::from_ne_bytes([page[14], page[15]]) as usize;
    let special = u16::from_ne_bytes([page[16], page[17]]) as usize;
    let mut h = Crc32cHasher::new();
    h.update(&page[SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_FROM..SIFT_PAGE_DATA_OFFSET + used]);
    h.update(&page[upper..special]);
    h.finalize()
}

#[inline]
pub(crate) fn page_seal(page: &mut [u8; BLCKSZ]) {
    let crc = page_payload_crc(page);
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    page[off..off + 4].copy_from_slice(&crc.to_ne_bytes());
}

#[inline]
pub(crate) fn page_sum_ok(page: &[u8; BLCKSZ]) -> bool {
    let used = page_get_used(page) as usize;
    if used < SIFT_PAGE_CRC_FROM {
        return false;
    }
    let off = SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_CRC_OFF;
    let stored = u32::from_ne_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]]);
    stored == page_payload_crc(page)
}

#[inline]
pub(crate) fn page_init_part(page: &mut [u8; BLCKSZ], ptype: u16, pgen: u64, part_id: u32) {
    page.fill(0);
    // Standard PG PageInit(page, BLCKSZ, sizeof(SiftPageOpaqueData))
    let lower = SIFT_PAGE_DATA_OFFSET as u16;
    let special = SIFT_PAGE_SPECIAL_OFFSET as u16;
    let pv: u16 = ((BLCKSZ as u16) & 0xFF00) | 4;
    page[12..14].copy_from_slice(&lower.to_ne_bytes());
    page[14..16].copy_from_slice(&special.to_ne_bytes());
    page[16..18].copy_from_slice(&special.to_ne_bytes());
    page[18..20].copy_from_slice(&pv.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET..SIFT_PAGE_SPECIAL_OFFSET + 2]
        .copy_from_slice(&ptype.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 2..SIFT_PAGE_SPECIAL_OFFSET + 4]
        .copy_from_slice(&0u16.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 4..SIFT_PAGE_SPECIAL_OFFSET + 8]
        .copy_from_slice(&part_id.to_ne_bytes());
    page[SIFT_PAGE_SPECIAL_OFFSET + 8..SIFT_PAGE_SPECIAL_OFFSET + 16]
        .copy_from_slice(&pgen.to_ne_bytes());
}

pub(crate) use super::fm_leaf::{
    sift_r3_alloc_size_valid, sift_r3_current_mcxt, sift_r3_gen_mcxt_create_try,
    sift_r3_mcxt_mem_allocated, sift_r3_mcxt_set_parent, sift_r3_palloc_try, sift_r3_pfree,
    sift_r3_repalloc_try, sift_r3_top_xact_mcxt,
};

unsafe extern "C" {
    pub(crate) fn sift_r3_mcxt_reset(cx: *mut HostMemCtx);
    pub(crate) fn sift_r3_mcxt_delete(cx: *mut HostMemCtx);
}

#[inline]
pub(crate) unsafe fn r3_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    huge: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_r3_palloc_try` is `SIFT_HOST_TRY`-guarded and writes error details to `eb`.
    let p = unsafe { sift_r3_palloc_try(cx, bytes.max(1), zero, huge, &mut eb) };
    if p.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            err_from_buf_u32(eb.status, &eb)
        } else {
            oom_err()
        });
    }
    Ok(p.cast())
}

#[inline]
pub(crate) unsafe fn r3_realloc(
    ptr: *mut c_void,
    bytes: usize,
    huge: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_r3_repalloc_try` is `SIFT_HOST_TRY`-guarded and writes error details to `eb`.
    let p = unsafe { sift_r3_repalloc_try(ptr, bytes.max(1), huge, &mut eb) };
    if p.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            err_from_buf_u32(eb.status, &eb)
        } else {
            oom_err()
        });
    }
    Ok(p.cast())
}

// Deduplicated domain constants.
#[allow(unused_imports)]
pub use crate::abi::consts::ACCESS_EXCLUSIVE_LOCK;
#[allow(unused_imports)]
pub use crate::abi::consts::EXCLUSIVE_LOCK;
#[allow(unused_imports)]
pub use crate::abi::consts::MAX_ALLOC_SIZE;
#[allow(unused_imports)]
pub use crate::abi::consts::SHARE_LOCK;
pub const SIFT_BLK_SCOPE: u32 = 11;
pub const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CDLA_INDEXED_DIR;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COL_DELTA_ANCHOR_MAGIC;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_COL_DELTA_ANCHOR_VER;
pub const SIFT_COL_DELTA_MIN_LIVE_ATTRS: core::ffi::c_int = 2;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_F2_SPLIT_LOCK_BLKNO;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_COMPAT_PACK_OWNERS;
pub const SIFT_FSM_BLKNO: u32 = 1;
pub const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_L0_SLAB_MAGIC;
pub const SIFT_PART_CHANGE: u32 = 0x51FA;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_PART_TAIL_VER;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_WALK_EAGER;

// Deduplicated domain structs.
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
