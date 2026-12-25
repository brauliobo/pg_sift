//! F2 FSM, Manifest, ColDelta, and Root `col/f2` live C-ABI cutover
//! (`host-pg`), backed by `sift-f2-fsm`, `sift-f2-manifest`, `sift-f2-part`,
//! And `sift-f2-wire`, with thin `SIFT_HOST_TRY`-guarded C host hooks so
//! PostgreSQL `siglongjmp` never unwinds across a Rust stack frame.

pub mod col_delta_core;
pub mod col_delta_diff;
pub mod col_delta_idx;
pub mod col_delta_overlay;
pub mod col_vac_sparse;
pub mod core_ext_vis;
pub mod fm_entry_ffi;
pub mod fm_leaf;
pub mod fsm_entry_ffi;
pub mod fsm_quarantine;
pub mod fsm_rehome_coalesce;
pub mod fsm_release_guard;
pub mod fsm_shrink;
pub mod manifest_tail_xlog;
pub mod manifest_tierdir;

use core::ffi::{c_char, c_void};
pub(crate) use sift_abi::hash::SIFT_FIB64;
pub(crate) use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::{
    BLCKSZ, Crc32cHasher, SIFT_PAGE_CRC_FROM, SIFT_PAGE_CRC_OFF, SIFT_PAGE_DATA_OFFSET,
    SIFT_PAGE_SPECIAL_OFFSET, SiftPageType,
};
use sift_host::SiftError;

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

pub(crate) use self::fm_leaf::{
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
