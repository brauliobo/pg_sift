use super::host;
use crate::SiftSegEntry;
use crate::bm25::{DeadRows, sift_lane_bulkdelete, sift_lane_next, sift_lane_open, sift_lane_verify};
use crate::consts::{
    SIFT_SEG_WBUF_OPEN, SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_POS, SIFT_WBUF_FORMAT_WIDE, SIFT_WBUFPAGE_DELETED,
};
use crate::index_access::check_interrupts;
use crate::seg_abi::CItemPointerData;
use crate::text_index::TextIndex;
use core::cell::Cell;
use sift_abi::HostCallInfo;
use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at};
use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_asm::{PageFilter, WbufBloom, WbufDoc, WbufPage, WbufPageHost, WbufReaderDriver, WbufTotals};
use sift_bm25::wbuf_read::{
    SIFT_WBUF_DELETED, SIFT_WBUF_HDR_BASE, SIFT_WBUF_HDR_FIELD, SIFT_WBUF_HDR_WIDE, SIFT_WBUF_WIDE_WORDS,
    wbuf_accum_recs_fields, wbuf_collect_page_docs, wbuf_verify_page,
};
use sift_f1_store::lane::LaneCursor;
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
pub(super) use sift_f2_wire::page::{page_set_used, page_used};
use sift_host::SiftError;
#[repr(C)]
pub(super) struct WbufPageHeader {
    pub(super) next: u32,
    pub(super) ndocs: u16,
    pub(super) flags: u16,
    pub(super) sum_dl: u32,
    pub(super) _pad: u32,
    pub(super) bloom: [u64; 4],
}
#[repr(C)]
pub(super) struct WbufWideHeader {
    pub(super) base: WbufPageHeader,
    pub(super) wide: [u64; SIFT_WBUF_WIDE_WORDS],
}
#[repr(C)]
pub(super) struct WbufFieldHeader {
    pub(super) wide: WbufWideHeader,
    pub(super) sum_fdl: [u32; SIFT_MAX_FIELDS],
    pub(super) nfdocs: u32,
}
pub(super) const HDR_BASE: usize = core::mem::size_of::<WbufPageHeader>();
pub(super) const HDR_WIDE: usize = core::mem::size_of::<WbufWideHeader>();
pub(super) const HDR_FIELD: usize = core::mem::size_of::<WbufFieldHeader>();
const _: () = assert!(
    HDR_BASE == 48
        && HDR_BASE == SIFT_WBUF_HDR_BASE
        && core::mem::offset_of!(WbufPageHeader, bloom) == 16
        && HDR_WIDE == 1072
        && HDR_WIDE == SIFT_WBUF_HDR_WIDE
        && core::mem::offset_of!(WbufWideHeader, wide) == 48
        && HDR_FIELD == 1136
        && HDR_FIELD == SIFT_WBUF_HDR_FIELD
        && core::mem::offset_of!(WbufFieldHeader, sum_fdl) == 1072
        && core::mem::offset_of!(WbufFieldHeader, nfdocs) == 1128
        && hdr_size(0) == 48
        && hdr_size(SIFT_WBUF_FORMAT_WIDE) == 1072
        && hdr_size(SIFT_WBUF_FORMAT_FIELDS) == 1136
        && hdr_size(SIFT_WBUF_FORMAT_POS) == 1136
);
#[inline]
pub(crate) const fn hdr_size(format: u16) -> usize {
    if format >= SIFT_WBUF_FORMAT_FIELDS {
        HDR_FIELD
    } else if format >= SIFT_WBUF_FORMAT_WIDE {
        HDR_WIDE
    } else {
        HDR_BASE
    }
}
sift_pg_base::pg_backend_local! {
    static TEST_WBUF_WALKS: Cell<u64> = const { Cell::new(0) };
}
/// Reads the documents of a write buffer.
pub(crate) struct WbufReader<'r> {
    pages: WbufPages<'r>,
    docs: WbufReaderDriver,
}
struct WbufPages<'r> {
    index: &'r TextIndex,
    entry: SiftSegEntry,
    lanes: LaneCursor,
    page: Box<PageBytes>,
    used: usize,
}
pub(super) fn page_data(page: &PageBytes) -> &[u8] {
    &page[SIFT_PAGE_DATA_OFFSET..]
}
pub(super) fn page_data_mut(page: &mut PageBytes) -> &mut [u8] {
    &mut page[SIFT_PAGE_DATA_OFFSET..]
}
pub(super) fn header_ndocs(d: &[u8]) -> u16 {
    u16_at(d, core::mem::offset_of!(WbufPageHeader, ndocs))
}
pub(super) fn header_sum_dl(d: &[u8]) -> u32 {
    u32_at(d, core::mem::offset_of!(WbufPageHeader, sum_dl))
}
pub(super) fn header_bloom(d: &[u8]) -> [u64; 4] {
    core::array::from_fn(|i| u64_at(d, core::mem::offset_of!(WbufPageHeader, bloom) + i * 8))
}
pub(super) fn header_or_bloom(d: &mut [u8], bloom: &[u64; 4]) {
    let b = core::mem::offset_of!(WbufPageHeader, bloom);
    bloom.iter().enumerate().for_each(|(i, &w)| put_u64_at(d, b + i * 8, u64_at(d, b + i * 8) | w));
}
pub(super) fn header_add_docs(d: &mut [u8], nd: u16, dl: u32) {
    let (no, doff) = (core::mem::offset_of!(WbufPageHeader, ndocs), core::mem::offset_of!(WbufPageHeader, sum_dl));
    put_u16_at(d, no, u16_at(d, no).wrapping_add(nd));
    put_u32_at(d, doff, u32_at(d, doff).wrapping_add(dl));
}
pub(super) fn header_set_flag(d: &mut [u8], f: u16) {
    let o = core::mem::offset_of!(WbufPageHeader, flags);
    put_u16_at(d, o, u16_at(d, o) | f);
}
pub(super) fn header_set_wide(d: &mut [u8], wide: &[u64; SIFT_WBUF_WIDE_WORDS]) {
    let b = core::mem::offset_of!(WbufWideHeader, wide);
    wide.iter().enumerate().for_each(|(i, &w)| put_u64_at(d, b + i * 8, w));
}
pub(super) fn header_add_fields(d: &mut [u8], fdl: &[u16]) {
    let (nf, s) = (core::mem::offset_of!(WbufFieldHeader, nfdocs), core::mem::offset_of!(WbufFieldHeader, sum_fdl));
    put_u32_at(d, nf, u32_at(d, nf) + 1);
    fdl.iter().enumerate().for_each(|(i, &v)| put_u32_at(d, s + i * 4, u32_at(d, s + i * 4) + u32::from(v)));
}
pub(super) fn header_accum_fields(d: &mut [u8], recs: &[u8]) {
    let (nf, s) = (core::mem::offset_of!(WbufFieldHeader, nfdocs), core::mem::offset_of!(WbufFieldHeader, sum_fdl));
    let mut sum_fdl: [u32; SIFT_MAX_FIELDS] = core::array::from_fn(|i| u32_at(d, s + i * 4));
    put_u32_at(d, nf, u32_at(d, nf) + wbuf_accum_recs_fields(recs, &mut sum_fdl));
    sum_fdl.iter().enumerate().for_each(|(i, &v)| put_u32_at(d, s + i * 4, v));
}
impl WbufPageHost for WbufPages<'_> {
    fn next_page(&mut self, filter: PageFilter<'_>, totals: &mut WbufTotals) -> Result<Option<WbufPage>, SiftError> {
        let format = u16::from(self.entry.format);
        let hs = hdr_size(format);
        loop {
            let mut skip =
                |page: &PageBytes| Ok(WbufBloom::of_page(page_data(page)).is_some_and(|bloom| !filter(bloom)));
            // SAFETY: the index stays open while the reader exists.
            let read = unsafe {
                sift_lane_next(
                    self.index.as_ptr(),
                    self.entry.seg_gen,
                    &mut self.lanes,
                    &mut self.page,
                    hs,
                    Some(&mut skip),
                )
            }?;
            let Some(skipped) = read else {
                return Ok(None);
            };
            let header = page_data(&self.page);
            totals.add_page(header, skipped, format >= SIFT_WBUF_FORMAT_FIELDS);
            if !skipped {
                self.used = page_used(&self.page[..]).saturating_sub(hs);
                return Ok(Some(WbufPage {
                    used: self.used,
                    flags: u16_at(header, 6),
                    has_next: self.lanes.has_next(),
                }));
            }
            check_interrupts()?;
        }
    }
    fn page_recs(&self) -> &[u8] {
        let hs = hdr_size(u16::from(self.entry.format));
        &page_data(&self.page)[hs..hs + self.used]
    }
}
impl<'r> WbufReader<'r> {
    pub(crate) fn open(index: &'r TextIndex, entry: &SiftSegEntry, need_pos: bool) -> Result<Self, SiftError> {
        // SAFETY: the index is open.
        let lanes = unsafe { sift_lane_open(index.as_ptr(), &(*entry).into()) }?;
        let page = Box::new([0; BLCKSZ]);
        let pages = WbufPages { index, entry: *entry, lanes, page, used: 0 };
        Ok(Self { pages, docs: WbufReaderDriver::new(entry.seg_gen, need_pos) })
    }
    pub(crate) fn next(&mut self) -> Result<Option<WbufDoc<'_>>, SiftError> {
        self.next_in(&mut |_| true)
    }
    /// The next document of the pages that pass `filter`.
    pub(crate) fn next_in(&mut self, filter: PageFilter<'_>) -> Result<Option<WbufDoc<'_>>, SiftError> {
        let Self { pages, docs } = self;
        docs.next_doc(pages, filter)
    }
    pub(crate) const fn totals(&self) -> &WbufTotals {
        self.docs.totals()
    }
    /// Tells maintenance how many documents a search read here, so that it can move the buffer to a segment.
    pub(crate) fn note_walked(&self) -> Result<(), SiftError> {
        let (pages, t) = (&self.pages, self.totals());
        if pages.entry.kind == SIFT_SEG_WBUF_OPEN {
            super::maint::note_walked(pages.index, pages.entry.seg_gen, t.nwalked, t.ndocs)?;
        }
        Ok(())
    }
}
pub(crate) fn wbuf_has_docs(index: &TextIndex, entry: &SiftSegEntry) -> Result<bool, SiftError> {
    Ok(WbufReader::open(index, entry, false)?.next()?.is_some())
}
fn live_docs(page: &PageBytes, hs: usize, docs: &mut Vec<(usize, CItemPointerData)>) -> Result<(), SiftError> {
    let recs = page_data(page).get(hs..page_used(&page[..])).unwrap_or_default();
    let found = wbuf_collect_page_docs(recs, hs).map_err(SiftError::corrupt_index)?;
    docs.extend(
        found.into_iter().map(|(at, [bi_hi, bi_lo, ip_posid])| (at, CItemPointerData { bi_hi, bi_lo, ip_posid })),
    );
    Ok(())
}
fn flag_deleted(page: &mut PageBytes, doc: usize) {
    let data = &mut page[SIFT_PAGE_DATA_OFFSET..];
    for (at, flag) in [(doc + 6, SIFT_WBUF_DELETED), (6, SIFT_WBUFPAGE_DELETED)] {
        let flags = u16_at(data, at) | flag;
        put_u16_at(data, at, flags);
    }
}
/// # Safety
/// `dead` can be called with its state, and `stats` is null or valid.
pub(crate) unsafe fn wbuf_bulkdelete(
    index: &TextIndex,
    entry: &SiftSegEntry,
    dead: DeadRows,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<i64, SiftError> {
    let hs = hdr_size(u16::from(entry.format));
    let mut records = |page: &PageBytes, docs: &mut Vec<_>| live_docs(page, hs, docs);
    // SAFETY: the caller's.
    unsafe { sift_lane_bulkdelete(index.as_ptr(), &(*entry).into(), hs, &mut records, flag_deleted, dead, stats) }
}
/// Checks every page and returns the number of live documents.
pub(crate) fn wbuf_verify(index: &TextIndex, entry: &SiftSegEntry) -> Result<u64, SiftError> {
    let (hs, fields) = (hdr_size(u16::from(entry.format)), u16::from(entry.format) >= SIFT_WBUF_FORMAT_FIELDS);
    let mut live = 0u64;
    let mut check = |page: &PageBytes, blk| {
        let docs = wbuf_verify_page(page_data(page), page_used(&page[..]), hs, fields, entry.seg_gen, blk);
        live += docs.map_err(SiftError::corrupt_index)?;
        Ok(())
    };
    // SAFETY: the index is open.
    unsafe { sift_lane_verify(index.as_ptr(), &(*entry).into(), hs, &mut check) }?;
    Ok(live)
}
/// The number of documents and the sum of their lengths, from the page headers.
pub(crate) fn wbuf_walk_totals(index: &TextIndex, entry: &SiftSegEntry) -> Result<(u64, u64), SiftError> {
    #[cfg(feature = "testing")]
    TEST_WBUF_WALKS.with(|c| c.set(c.get() + 1));
    let mut r = WbufReader::open(index, entry, false)?;
    while r.next_in(&mut |_| false)?.is_some() {}
    Ok((r.totals().ndocs, r.totals().sum_dl))
}
pub(super) fn walk_calls(call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    Ok(Some(TEST_WBUF_WALKS.with(|walks| if host::bool_arg(call) { walks.take() } else { walks.get() })))
}
