//! Live C-ABI cutover replacing `src/core/f2/manifest/tail_xlog.c`.
//!
//! Format 2.3 `SIFT_PT_PART_TAIL` WAL payload validation, page apply,
//! redo target check, and WAL record formatting.

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftL0Bounds};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;

use crate::ffi_guard;

use super::{
    INVALID_BLOCK_NUMBER, page_init_part, page_layout_ok, page_opaque_type, page_seal,
    page_set_used,
};

const SIFT_PART_TAIL_MAGIC: u32 = 0x5054_414C;
const SIFT_PART_TAIL_VER_LEGACY: u16 = 1;
use crate::f2::manifest::common::SIFT_PART_TAIL_VER;
const SIFT_PART_TAIL_LEGACY_SIZE: usize = 88;
const SIFT_PART_TAIL_SIZE: usize = 208;
const SIFT_XL_PART_TAIL_LEGACY_SIZE: usize = 88;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDLA_KNOWN;
use crate::f2::manifest::common::SIFT_COL_DELTA_ANCHOR_MAGIC;
use crate::f2::manifest::common::SIFT_COL_DELTA_ANCHOR_VER;
const SIFT_L0B_FLAGS_KNOWN: u32 = 0x0F;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXlPartTailSet {
    pub pgen: u64,
    pub tail_seq: u64,
    pub part_id: u32,
    pub is_new: u8,
    pub pad: [u8; 3],
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
}

const _: () = assert!(size_of::<CSiftXlPartTailSet>() == 208);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftPartTailPageData {
    pub(crate) magic: u32,
    pub(crate) version: u16,
    pub(crate) flags: u16,
    pub(crate) crc32c: u32,
    pub(crate) pad: u32,
    pub(crate) tail_seq: u64,
    pub(crate) l0_head: u32,
    pub(crate) l0_pages: u32,
    pub(crate) l0_rows: u64,
    pub(crate) pd_head: u32,
    pub(crate) pd_pages: u32,
    pub(crate) pd_recs: u64,
    pub(crate) col_delta: SiftColDeltaAnchor,
    pub(crate) l0_bounds: SiftL0Bounds,
}

const _: () = assert!(size_of::<CSiftPartTailPageData>() == SIFT_PART_TAIL_SIZE);

#[inline]
const fn anchor_sane(a: &SiftColDeltaAnchor) -> bool {
    a.magic == SIFT_COL_DELTA_ANCHOR_MAGIC
        && a.version == SIFT_COL_DELTA_ANCHOR_VER
        && a.pad == 0
        && (a.flags & !SIFT_CDLA_KNOWN) == 0
        && if a.delta_head_blkno != INVALID_BLOCK_NUMBER {
            a.npages >= 1
        } else {
            a.npages == 0
        }
}

/// Direct C-ABI export replacing `sift_part_tail_apply`.
///
/// # Safety
/// `page` must point to a writable `BLCKSZ`-byte page; `rec` must be valid.
pub(crate) unsafe extern "C" fn sift_part_tail_apply(
    page: *mut u8,
    rec: *const CSiftXlPartTailSet,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let buf = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let r = unsafe { &*rec };
    let pt_ptr: *mut CSiftPartTailPageData =
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { buf.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET).cast() };
    if r.is_new != 0 {
        page_init_part(buf, SiftPageType::PartTail as u16, r.pgen, r.part_id);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::write_bytes(pt_ptr, 0, 1);
            (*pt_ptr).magic = SIFT_PART_TAIL_MAGIC;
            (*pt_ptr).version = SIFT_PART_TAIL_VER;
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pt = unsafe { &mut *pt_ptr };
    pt.tail_seq = r.tail_seq;
    pt.l0_head = r.l0_head;
    pt.l0_pages = r.l0_pages;
    pt.l0_rows = r.l0_rows;
    pt.pd_head = r.pd_head;
    pt.pd_pages = r.pd_pages;
    pt.pd_recs = r.pd_recs;
    pt.col_delta = r.col_delta;
    if pt.version >= SIFT_PART_TAIL_VER {
        pt.l0_bounds = r.l0_bounds;
        page_set_used(buf, SIFT_PART_TAIL_SIZE as u32);
    } else {
        page_set_used(buf, SIFT_PART_TAIL_LEGACY_SIZE as u32);
    }
    page_seal(buf);
}

/// Validates and decodes a `SiftXlPartTailSet` WAL record payload.
///
/// # Safety
/// `rec` must be writable; `data` valid for `len` bytes when non-null; `err` valid or null.
pub(crate) unsafe fn sift_rs_part_tail_parse(
    rec: *mut CSiftXlPartTailSet,
    data: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if data.is_null()
            || (len != size_of::<CSiftXlPartTailSet>() && len != SIFT_XL_PART_TAIL_LEGACY_SIZE)
        {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "sift part tail record of {len} bytes (expected {} or {SIFT_XL_PART_TAIL_LEGACY_SIZE})",
                    size_of::<CSiftXlPartTailSet>()
                ),
                detail: String::new(),
            });
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::write_bytes(rec, 0, 1);
            ptr::copy_nonoverlapping(data, rec.cast::<u8>(), len);
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let r = unsafe { &*rec };
        if r.tail_seq == 0
            || (r.is_new != 0 && r.pgen == 0)
            || !anchor_sane(&r.col_delta)
            || (r.l0_bounds.flags & !SIFT_L0B_FLAGS_KNOWN) != 0
        {
            return Err(SiftError::CorruptOtherData {
                msg: format!(
                    "sift part tail record has invalid payload (part {} seq {})",
                    r.part_id, r.tail_seq
                ),
                detail: String::new(),
            });
        }
        Ok(())
    })
}

/// Validates an existing redo target page before applying an in-place `SiftXlPartTailSet`.
///
/// # Safety
/// `page` must be a readable `BLCKSZ`-byte page; `err` valid or null.
pub(crate) unsafe fn sift_rs_part_tail_check_redo_page(
    page: *const u8,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let buf = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        let op_pid = u32::from_ne_bytes([buf[8180], buf[8181], buf[8182], buf[8183]]);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pt = unsafe {
            &*buf
                .as_ptr()
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<CSiftPartTailPageData>()
        };
        if !page_layout_ok(buf)
            || page_opaque_type(buf) != SiftPageType::PartTail as u16
            || op_pid != part_id
            || pt.magic != SIFT_PART_TAIL_MAGIC
            || (pt.version != SIFT_PART_TAIL_VER && pt.version != SIFT_PART_TAIL_VER_LEGACY)
        {
            return Err(SiftError::CorruptOtherData {
                msg: format!("sift part tail redo target page is invalid (part {part_id})"),
                detail: String::new(),
            });
        }
        Ok(())
    })
}

/// Formats `sift_part_tail_xlog_desc` text into `dst[..cap]` (NUL-terminated).
///
/// # Safety
/// `dst` must have `cap` writable bytes; `data` valid for `len` bytes when non-null.
pub(crate) unsafe fn sift_rs_part_tail_desc(
    data: *const u8,
    len: usize,
    dst: *mut c_char,
    cap: usize,
) -> c_int {
    let text = if data.is_null() || len == 0 {
        "full page image".to_owned()
    } else if len < SIFT_XL_PART_TAIL_LEGACY_SIZE || len > size_of::<CSiftXlPartTailSet>() {
        format!("short record of {len} bytes")
    } else {
        let mut rec_bytes = [0u8; size_of::<CSiftXlPartTailSet>()];
        // SAFETY: caller guarantees non-overlapping, valid, writable destination range.
        unsafe { ptr::copy_nonoverlapping(data, rec_bytes.as_mut_ptr(), len) };
        let rec: CSiftXlPartTailSet =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { ptr::read_unaligned(rec_bytes.as_ptr().cast::<CSiftXlPartTailSet>()) };
        let l0b_flags = if len >= size_of::<CSiftXlPartTailSet>() {
            rec.l0_bounds.flags
        } else {
            0
        };
        format!(
            "part {} new {} seq {} l0 {} ({}/{}) pd {} ({}/{}) cd {} ({}) l0b 0x{:x}",
            rec.part_id,
            rec.is_new,
            rec.tail_seq,
            rec.l0_head,
            rec.l0_pages,
            rec.l0_rows,
            rec.pd_head,
            rec.pd_pages,
            rec.pd_recs,
            rec.col_delta.delta_head_blkno,
            rec.col_delta.npages,
            l0b_flags
        )
    };
    if cap == 0 || dst.is_null() {
        return 0;
    }
    let bytes = text.as_bytes();
    let n = bytes.len().min(cap - 1);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
    n as c_int
}
