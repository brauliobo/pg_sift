use super::host;
use super::wread::wbuf_walk_totals;
use crate::SiftSegEntry;
use crate::consts::{SIFT_PT_WBUFHEADER, SIFT_SEG_WBUF_OPEN, SIFT_WBUF_SUMMARY_MAGIC, SIFT_WBUF_SUMMARY_OFF};
use crate::text_index::TextIndex;
use core::cell::Cell;
use sift_abi::HostRel;
use sift_abi::bytes::{PageBytes, put_u32_at, put_u64_at, u32_at};
use sift_abi::ffi::CRelFileLocator;
use sift_bm25::wbuf_open_table::{
    SIFT_WBUF_HEADER_SIZE, SIFT_WBUF_SUMMARY_SEALED, WBUF_OPEN_SLOTS, WbufOpenSlot, WbufSummaryData,
    decode_wbuf_summary, init_open_slots, wbuf_open_add_with, wbuf_open_clear_with,
    wbuf_open_tag as pure_wbuf_open_tag, wbuf_open_totals_with,
};
use sift_f2_wire::page::{SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, page_layout_ok, page_set_used, page_used};
use sift_host::{BlockNo, RelHandle, SiftError};
use sift_page::{PageAt, PageEdit, PageEditor, PageId, PageSource, PinnedPage, payload};
use sift_pg_base::abi::consts::SIFT_LANES;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::pages::PgPages;
const _: () = assert!(SIFT_WBUF_HEADER_SIZE == 104);
const _: () = assert!(SIFT_WBUF_SUMMARY_OFF == 104);
const _: () = assert!(core::mem::size_of::<WbufSummaryData>() == 24);
#[derive(Copy, Clone)]
struct OpenTablePtr {
    base: *mut u8,
    stride: usize,
}
sift_pg_base::pg_backend_local! {
    static WBUF_OPEN_SHM: Cell<Option<OpenTablePtr>> = const { Cell::new(None) };
}
fn open_table() -> Result<OpenTablePtr, SiftError> {
    if let Some(t) = WBUF_OPEN_SHM.with(Cell::get) {
        return Ok(t);
    }
    let c = host::join_wbuf()?;
    let t = OpenTablePtr { base: c.base.cast::<u8>(), stride: c.stride as usize };
    WBUF_OPEN_SHM.with(|cell| cell.set(Some(t)));
    Ok(t)
}
#[inline]
fn slot_ref(t: OpenTablePtr, idx: usize) -> &'static WbufOpenSlot {
    unsafe { &*(t.base.add((idx & (WBUF_OPEN_SLOTS - 1)) * t.stride).cast::<WbufOpenSlot>()) }
}
pub(crate) unsafe fn init_open_table(base: &mut [core::mem::MaybeUninit<u8>], stride: usize) {
    let t = OpenTablePtr { base: base.as_mut_ptr().cast(), stride };
    init_open_slots(|i| slot_ref(t, i));
}
#[inline]
fn wbuf_open_tag(loc: &CRelFileLocator, seg_gen: u64) -> u64 {
    pure_wbuf_open_tag(loc.spc_oid, loc.db_oid, loc.rel_number, seg_gen)
}
pub(crate) fn wbuf_open_add(loc: &CRelFileLocator, seg_gen: u64, ndocs: u64, sum_dl: u64) -> Result<(), SiftError> {
    if seg_gen == 0 || (ndocs == 0 && sum_dl == 0) {
        return Ok(());
    }
    let t = open_table()?;
    wbuf_open_add_with(wbuf_open_tag(loc, seg_gen), ndocs, sum_dl, |i| slot_ref(t, i));
    Ok(())
}
pub(crate) fn wbuf_open_clear(loc: &CRelFileLocator, seg_gen: u64) -> Result<(), SiftError> {
    if seg_gen == 0 {
        return Ok(());
    }
    let t = open_table()?;
    wbuf_open_clear_with(wbuf_open_tag(loc, seg_gen), |i| slot_ref(t, i));
    Ok(())
}
pub(crate) fn wbuf_open_totals(loc: &CRelFileLocator, seg_gen: u64) -> Result<Option<(u64, u64)>, SiftError> {
    if seg_gen == 0 {
        return Ok(None);
    }
    let t = open_table()?;
    Ok(wbuf_open_totals_with(wbuf_open_tag(loc, seg_gen), |i| slot_ref(t, i)))
}
#[inline]
pub(super) fn index_pages(index: &HostRel) -> PgPages<'_> {
    // SAFETY: `index` stays open for the borrow; pins drop before the call returns.
    unsafe { PgPages::new(RelHandle::from_raw(index.as_ptr()), |_, _, _, found| found) }
}
#[inline]
pub(super) fn header_payload(page: &PageBytes, generation: u64) -> Option<&[u8]> {
    let op = page_layout_ok(page).then(|| SiftPageOpaque::decode(page))?;
    (op.page_type == SIFT_PT_WBUFHEADER && op.generation == generation)
        .then(|| &page[SIFT_PAGE_DATA_OFFSET..][..page_used(page)])
}
#[inline]
pub(super) fn write_summary_to_page(page: &mut PageBytes, summary: &WbufSummaryData, extend: bool) {
    let dst = &mut page[SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_SUMMARY_OFF..];
    put_u32_at(dst, 0, summary.magic);
    put_u32_at(dst, 4, summary.flags);
    put_u64_at(dst, 8, summary.ndocs);
    put_u64_at(dst, 16, summary.sum_dl);
    if extend {
        page_set_used(page, SIFT_WBUF_SUMMARY_OFF + core::mem::size_of::<WbufSummaryData>());
    }
}
#[inline]
pub(super) fn read_summary_from_page(slice: &[u8]) -> Option<WbufSummaryData> {
    decode_wbuf_summary(slice, SIFT_WBUF_SUMMARY_OFF, SIFT_WBUF_SUMMARY_MAGIC)
}
pub(crate) fn wbuf_stamp_summary(index: &TextIndex, entry: &SiftSegEntry) -> Result<(), SiftError> {
    let (loc, pages, at) = (index.locator(), index_pages(index), PageAt::main(entry.header_blk));
    let already = {
        let pin = pages.pin(at)?;
        let page = pin.read()?;
        header_payload(&page, entry.seg_gen).and_then(read_summary_from_page)
    };
    if already.is_some_and(|ex| (ex.flags & SIFT_WBUF_SUMMARY_SEALED) != 0) {
        return wbuf_open_clear(&loc, entry.seg_gen);
    }
    let (ndocs, sum_dl) = wbuf_walk_totals(index, entry)?;
    let mut edit = pages.edit()?;
    let slot = edit.change(at)?;
    if let Some(bytes) = header_payload(edit.page(slot), entry.seg_gen) {
        let cur = read_summary_from_page(bytes);
        let update = cur.is_some_and(|s| (s.flags & SIFT_WBUF_SUMMARY_SEALED) == 0);
        let append = cur.is_none() && bytes.len() == SIFT_WBUF_HEADER_SIZE;
        if update || append {
            let sum =
                WbufSummaryData { magic: SIFT_WBUF_SUMMARY_MAGIC, flags: SIFT_WBUF_SUMMARY_SEALED, ndocs, sum_dl };
            write_summary_to_page(edit.page_mut(slot), &sum, append);
            edit.commit()?;
        }
    }
    wbuf_open_clear(&loc, entry.seg_gen)
}
pub(crate) fn wbuf_summary(index: &TextIndex, entry: &SiftSegEntry) -> Result<(u64, u64, u64), SiftError> {
    let (npages, have) = {
        let pin = index_pages(index).pin(PageAt::main(entry.header_blk))?;
        let page = pin.read()?;
        let data = payload(BlockNo::new(entry.header_blk), &page, PageId::new(SIFT_PT_WBUFHEADER, entry.seg_gen))?;
        let npages = 1 + (0..SIFT_LANES).map(|i| u64::from(u32_at(data, 16 + i * 12))).sum::<u64>();
        (npages, read_summary_from_page(data))
    };
    if entry.kind == SIFT_SEG_WBUF_OPEN
        && let Some((ond, odl)) = wbuf_open_totals(&index.locator(), entry.seg_gen)?
    {
        let (base_d, base_dl) = have.map_or((0, 0), |s| (s.ndocs, s.sum_dl));
        return Ok((base_d + ond, base_dl + odl, npages));
    }
    if let Some(s) = have
        && (s.ndocs > 0
            || s.sum_dl > 0
            || (entry.kind != SIFT_SEG_WBUF_OPEN && (s.flags & SIFT_WBUF_SUMMARY_SEALED) != 0))
    {
        return Ok((s.ndocs, s.sum_dl, npages));
    }
    let (nd, dl) = wbuf_walk_totals(index, entry)?;
    Ok((nd, dl, npages))
}
