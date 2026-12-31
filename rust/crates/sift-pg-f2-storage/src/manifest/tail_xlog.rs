use super::{INVALID_BLOCK_NUMBER, page_init_part, page_layout_ok, page_opaque_type, page_seal, page_set_used};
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
        && if a.delta_head_blkno != INVALID_BLOCK_NUMBER { a.npages >= 1 } else { a.npages == 0 }
}
fn tail_data(page: &[u8; BLCKSZ]) -> CSiftPartTailPageData {
    const { assert!(SIFT_PAGE_DATA_OFFSET + size_of::<CSiftPartTailPageData>() <= BLCKSZ) };
    // SAFETY: the data lies in the page, and integers take every byte pattern.
    unsafe { page.as_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<CSiftPartTailPageData>().read_unaligned() }
}
fn set_tail_data(page: &mut [u8; BLCKSZ], data: &CSiftPartTailPageData) {
    // SAFETY: the data lies in the page, and a tail page has no padding.
    unsafe { page.as_mut_ptr().add(SIFT_PAGE_DATA_OFFSET).cast::<CSiftPartTailPageData>().write_unaligned(*data) }
}
pub(crate) fn part_tail_apply(page: &mut [u8; BLCKSZ], r: &CSiftXlPartTailSet) {
    let old = tail_data(page);
    let (magic, version, flags, crc32c, pad, l0_bounds) = if r.is_new != 0 {
        page_init_part(page, SiftPageType::PartTail as u16, r.pgen, r.part_id);
        (SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_VER, 0, 0, 0, r.l0_bounds)
    } else {
        let bounds = if old.version >= SIFT_PART_TAIL_VER { r.l0_bounds } else { old.l0_bounds };
        (old.magic, old.version, old.flags, old.crc32c, old.pad, bounds)
    };
    let data = CSiftPartTailPageData {
        magic,
        version,
        flags,
        crc32c,
        pad,
        tail_seq: r.tail_seq,
        l0_head: r.l0_head,
        l0_pages: r.l0_pages,
        l0_rows: r.l0_rows,
        pd_head: r.pd_head,
        pd_pages: r.pd_pages,
        pd_recs: r.pd_recs,
        col_delta: r.col_delta,
        l0_bounds,
    };
    set_tail_data(page, &data);
    page_set_used(
        page,
        if version >= SIFT_PART_TAIL_VER { SIFT_PART_TAIL_SIZE } else { SIFT_PART_TAIL_LEGACY_SIZE } as u32,
    );
    page_seal(page);
}
/// `page` is a whole page that this backend may write.
pub unsafe fn sift_part_tail_apply(page: *mut u8, rec: *const CSiftXlPartTailSet) {
    unsafe { part_tail_apply(&mut *page.cast(), &*rec) }
}
/// The record in `data`; what an older one lacks is zero.
fn tail_record(data: &[u8]) -> CSiftXlPartTailSet {
    let mut bytes = [0u8; size_of::<CSiftXlPartTailSet>()];
    bytes[..data.len()].copy_from_slice(data);
    // SAFETY: the bytes have the size of the record, and integers take every byte pattern.
    unsafe { ptr::read_unaligned(bytes.as_ptr().cast()) }
}
pub(crate) fn part_tail_parse(data: &[u8]) -> Result<CSiftXlPartTailSet, SiftError> {
    let len = data.len();
    if len != size_of::<CSiftXlPartTailSet>() && len != SIFT_XL_PART_TAIL_LEGACY_SIZE {
        return Err(SiftError::corrupt_other_data(format!(
            "sift part tail record of {len} bytes (expected {} or {SIFT_XL_PART_TAIL_LEGACY_SIZE})",
            size_of::<CSiftXlPartTailSet>()
        )));
    }
    let r = tail_record(data);
    if r.tail_seq == 0
        || (r.is_new != 0 && r.pgen == 0)
        || !anchor_sane(&r.col_delta)
        || (r.l0_bounds.flags & !SIFT_L0B_FLAGS_KNOWN) != 0
    {
        return Err(SiftError::corrupt_other_data(format!(
            "sift part tail record has invalid payload (part {} seq {})",
            r.part_id, r.tail_seq
        )));
    }
    Ok(r)
}
pub(crate) fn part_tail_check_redo_page(page: &[u8; BLCKSZ], part_id: u32) -> Result<(), SiftError> {
    let op_pid = u32::from_ne_bytes([page[8180], page[8181], page[8182], page[8183]]);
    let pt = tail_data(page);
    if !page_layout_ok(page)
        || page_opaque_type(page) != SiftPageType::PartTail as u16
        || op_pid != part_id
        || pt.magic != SIFT_PART_TAIL_MAGIC
        || (pt.version != SIFT_PART_TAIL_VER && pt.version != SIFT_PART_TAIL_VER_LEGACY)
    {
        return Err(SiftError::corrupt_other_data(format!(
            "sift part tail redo target page is invalid (part {part_id})"
        )));
    }
    Ok(())
}
pub(crate) fn part_tail_desc(data: &[u8]) -> String {
    let len = data.len();
    if data.is_empty() {
        return "full page image".to_owned();
    }
    if !(SIFT_XL_PART_TAIL_LEGACY_SIZE..=size_of::<CSiftXlPartTailSet>()).contains(&len) {
        return format!("short record of {len} bytes");
    }
    let rec = tail_record(data);
    let l0b_flags = if len == size_of::<CSiftXlPartTailSet>() { rec.l0_bounds.flags } else { 0 };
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
}
