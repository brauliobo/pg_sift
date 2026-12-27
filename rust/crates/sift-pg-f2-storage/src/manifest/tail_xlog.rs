use super::{
    INVALID_BLOCK_NUMBER, page_init_part, page_layout_ok, page_opaque_type, page_seal,
    page_set_used,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_f2_manifest::wire::SiftColDeltaAnchor;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;
const SIFT_PART_TAIL_MAGIC: u32 = 0x5054_414C;
const SIFT_PART_TAIL_VER_LEGACY: u16 = 1;
use crate::f2::manifest::common::SIFT_PART_TAIL_VER;
const SIFT_PART_TAIL_LEGACY_SIZE: usize = 88;
pub(crate) use sift_pg_table::types::SIFT_PART_TAIL_SIZE;
const SIFT_XL_PART_TAIL_LEGACY_SIZE: usize = 88;
use crate::abi::consts::SIFT_CDLA_KNOWN;
use crate::f2::manifest::common::{SIFT_COL_DELTA_ANCHOR_MAGIC, SIFT_COL_DELTA_ANCHOR_VER};
const SIFT_L0B_FLAGS_KNOWN: u32 = 0x0F;
pub use sift_pg_table::types::{CSiftPartTailPageData, CSiftXlPartTailSet};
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
pub unsafe extern "C" fn sift_part_tail_apply(page: *mut u8, rec: *const CSiftXlPartTailSet) {
    unsafe {
        let buf = &mut *page.cast::<[u8; BLCKSZ]>();
        let r = &*rec;
        let pt_ptr: *mut CSiftPartTailPageData = buf.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET).cast();
        if r.is_new != 0 {
            page_init_part(buf, SiftPageType::PartTail as u16, r.pgen, r.part_id);
            ptr::write_bytes(pt_ptr, 0, 1);
            (*pt_ptr).magic = SIFT_PART_TAIL_MAGIC;
            (*pt_ptr).version = SIFT_PART_TAIL_VER;
        }
        let pt = &mut *pt_ptr;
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
}
pub(crate) unsafe fn sift_rs_part_tail_parse(
    rec: *mut CSiftXlPartTailSet,
    data: *const u8,
    len: usize,
) -> Result<(), SiftError> {
    unsafe {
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
        ptr::write_bytes(rec, 0, 1);
        ptr::copy_nonoverlapping(data, rec.cast::<u8>(), len);
        let r = &*rec;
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
    }
}
pub(crate) unsafe fn sift_rs_part_tail_check_redo_page(
    page: *const u8,
    part_id: u32,
) -> Result<(), SiftError> {
    unsafe {
        let buf = &*page.cast::<[u8; BLCKSZ]>();
        let op_pid = u32::from_ne_bytes([buf[8180], buf[8181], buf[8182], buf[8183]]);
        let pt = &*buf
            .as_ptr()
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<CSiftPartTailPageData>();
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
    }
}
pub(crate) unsafe fn sift_rs_part_tail_desc(
    data: *const u8,
    len: usize,
    dst: *mut c_char,
    cap: usize,
) -> c_int {
    unsafe {
        let text = if data.is_null() || len == 0 {
            "full page image".to_owned()
        } else if len < SIFT_XL_PART_TAIL_LEGACY_SIZE || len > size_of::<CSiftXlPartTailSet>() {
            format!("short record of {len} bytes")
        } else {
            let mut rec_bytes = [0u8; size_of::<CSiftXlPartTailSet>()];
            ptr::copy_nonoverlapping(data, rec_bytes.as_mut_ptr(), len);
            let rec: CSiftXlPartTailSet =
                ptr::read_unaligned(rec_bytes.as_ptr().cast::<CSiftXlPartTailSet>());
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
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
        n as c_int
    }
}
