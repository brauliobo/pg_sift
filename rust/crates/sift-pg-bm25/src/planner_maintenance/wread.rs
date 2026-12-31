use super::host;
use crate::SiftSegEntry;
use crate::bm25::{RowIsDead, sift_lane_bulkdelete, sift_lane_next, sift_lane_open, sift_lane_verify};
use crate::consts::{
    SIFT_SEG_WBUF_OPEN, SIFT_WBUF_FORMAT_FIELDS, SIFT_WBUF_FORMAT_POS, SIFT_WBUF_FORMAT_WIDE, SIFT_WBUFPAGE_DELETED,
};
use crate::dispatch::pg_check_interrupts;
use crate::seg_abi::CItemPointerData;
use core::cell::Cell;
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_abi::bytes::{PageBytes, put_u16_at, u16_at};
use sift_abi::pg::BLCKSZ;
use sift_bm25::SIFT_MAX_FIELDS;
use sift_bm25::wbuf_asm::{PageFilter, WbufBloom, WbufDoc, WbufPage, WbufPageHost, WbufReaderDriver, WbufTotals};
use sift_bm25::wbuf_read::{
    SIFT_WBUF_DELETED, SIFT_WBUF_HDR_BASE, SIFT_WBUF_HDR_FIELD, SIFT_WBUF_HDR_WIDE, SIFT_WBUF_WIDE_WORDS,
    wbuf_collect_page_docs, wbuf_verify_page,
};
use sift_f1_store::lane::LaneCursor;
use sift_f2_wire::page::{PgPageHeader, SIFT_PAGE_DATA_OFFSET};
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
const _: () = assert!(HDR_BASE == 48 && HDR_BASE == SIFT_WBUF_HDR_BASE);
const _: () = assert!(core::mem::offset_of!(WbufPageHeader, bloom) == 16);
const _: () = assert!(HDR_WIDE == 1072 && HDR_WIDE == SIFT_WBUF_HDR_WIDE);
const _: () = assert!(core::mem::offset_of!(WbufWideHeader, wide) == 48);
const _: () = assert!(HDR_FIELD == 1136 && HDR_FIELD == SIFT_WBUF_HDR_FIELD);
const _: () = assert!(core::mem::offset_of!(WbufFieldHeader, sum_fdl) == 1072);
const _: () = assert!(core::mem::offset_of!(WbufFieldHeader, nfdocs) == 1128);
const _: () = assert!(
    hdr_size(0) == 48
        && hdr_size(SIFT_WBUF_FORMAT_WIDE) == 1072
        && hdr_size(SIFT_WBUF_FORMAT_FIELDS) == 1136
        && hdr_size(SIFT_WBUF_FORMAT_POS) == 1136
);
/// On-disk wbuf page header variants (1.4 base 48B, 1.6 wide 1072B, 1.8+ field-DL 1136B).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum WbufHeaderKind {
    Base,
    Wide,
    Field,
}

impl WbufHeaderKind {
    #[inline]
    pub(crate) const fn from_format(format: u16) -> Self {
        if format >= SIFT_WBUF_FORMAT_FIELDS {
            Self::Field
        } else if format >= SIFT_WBUF_FORMAT_WIDE {
            Self::Wide
        } else {
            Self::Base
        }
    }

    #[inline]
    pub(crate) const fn size(self) -> usize {
        match self {
            Self::Base => HDR_BASE,
            Self::Wide => HDR_WIDE,
            Self::Field => HDR_FIELD,
        }
    }
}

#[inline]
pub(crate) const fn hdr_size(format: u16) -> usize {
    WbufHeaderKind::from_format(format).size()
}
sift_pg_base::pg_backend_local! {
    static TEST_WBUF_WALKS: Cell<u64> = const { Cell::new(0) };
}
/// Reads the documents of a write buffer.
pub(crate) struct WbufReader {
    pages: Pages,
    docs: WbufReaderDriver,
}
struct Pages {
    index: *mut HostRel,
    entry: SiftSegEntry,
    lanes: LaneCursor,
    page: Box<PageBytes>,
    used: usize,
}
fn page_data(page: &PageBytes) -> &[u8] {
    &page[SIFT_PAGE_DATA_OFFSET..]
}
/// The bytes in use after the page header of PostgreSQL.
fn page_used(page: &PageBytes) -> usize {
    usize::from(u16_at(page, core::mem::offset_of!(PgPageHeader, pd_lower))).saturating_sub(SIFT_PAGE_DATA_OFFSET)
}
impl WbufPageHost for Pages {
    fn next_page(&mut self, filter: PageFilter<'_>, totals: &mut WbufTotals) -> Result<Option<WbufPage>, SiftError> {
        let format = u16::from(self.entry.format);
        let hs = hdr_size(format);
        loop {
            let mut skip =
                |page: &PageBytes| Ok(WbufBloom::of_page(page_data(page)).is_some_and(|bloom| !filter(bloom)));
            // SAFETY: `WbufReader::open` requires a relation that stays open while the reader exists.
            let read = unsafe {
                sift_lane_next(self.index, self.entry.seg_gen, &mut self.lanes, &mut self.page, hs, Some(&mut skip))
            }?;
            let Some(skipped) = read else {
                return Ok(None);
            };
            let header = page_data(&self.page);
            totals.add_page(header, skipped, format >= SIFT_WBUF_FORMAT_FIELDS);
            if !skipped {
                self.used = page_used(&self.page).saturating_sub(hs);
                return Ok(Some(WbufPage {
                    used: self.used,
                    flags: u16_at(header, 6),
                    has_next: self.lanes.has_next(),
                }));
            }
            // SAFETY: a backend thread that holds no buffer lock.
            unsafe { host_status!(pg_check_interrupts) }?;
        }
    }
    fn page_recs(&self) -> &[u8] {
        let hs = hdr_size(u16::from(self.entry.format));
        &page_data(&self.page)[hs..hs + self.used]
    }
}
impl WbufReader {
    /// # Safety
    /// `index` is an open relation, and stays open while the reader exists.
    pub(crate) unsafe fn open(index: *mut HostRel, entry: &SiftSegEntry, need_pos: bool) -> Result<Self, SiftError> {
        // SAFETY: the caller's.
        let lanes = unsafe { sift_lane_open(index, &(*entry).into()) }?;
        let page = Box::new([0; BLCKSZ]);
        let pages = Pages { index, entry: *entry, lanes, page, used: 0 };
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
            super::maint::maint_wbuf_walked(pages.index, pages.entry.seg_gen, t.nwalked, t.ndocs)?;
        }
        Ok(())
    }
}
pub(crate) fn wbuf_has_docs(index: *mut HostRel, entry: &SiftSegEntry) -> Result<bool, SiftError> {
    // SAFETY: the caller holds the relation open.
    Ok(unsafe { WbufReader::open(index, entry, false) }?.next()?.is_some())
}
fn live_docs(page: &PageBytes, hs: usize, docs: &mut Vec<(usize, CItemPointerData)>) -> Result<(), SiftError> {
    let recs = page_data(page).get(hs..page_used(page)).unwrap_or_default();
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
/// `index` is an open relation, `dead` can be called with `state`, and `stats` is null or valid.
pub(crate) unsafe fn wbuf_bulkdelete(
    index: *mut HostRel,
    entry: &SiftSegEntry,
    dead: RowIsDead,
    state: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<i64, SiftError> {
    let hs = hdr_size(u16::from(entry.format));
    let mut records = |page: &PageBytes, docs: &mut Vec<_>| live_docs(page, hs, docs);
    // SAFETY: the caller's.
    unsafe { sift_lane_bulkdelete(index, &(*entry).into(), hs, &mut records, flag_deleted, dead, state, stats) }
}
/// Checks every page and returns the number of live documents.
pub(crate) fn wbuf_verify(index: *mut HostRel, entry: &SiftSegEntry) -> Result<u64, SiftError> {
    let (hs, fields) = (hdr_size(u16::from(entry.format)), u16::from(entry.format) >= SIFT_WBUF_FORMAT_FIELDS);
    let mut live = 0u64;
    let mut check = |page: &PageBytes, blk| {
        let docs = wbuf_verify_page(page_data(page), page_used(page), hs, fields, entry.seg_gen, blk);
        live += docs.map_err(SiftError::corrupt_index)?;
        Ok(())
    };
    // SAFETY: the caller holds the relation open.
    unsafe { sift_lane_verify(index, &(*entry).into(), hs, &mut check) }?;
    Ok(live)
}
/// The number of documents and the sum of their lengths, from the page headers.
pub(crate) fn wbuf_walk_totals(index: *mut HostRel, entry: &SiftSegEntry) -> Result<(u64, u64), SiftError> {
    #[cfg(feature = "testing")]
    TEST_WBUF_WALKS.with(|c| c.set(c.get() + 1));
    // SAFETY: the caller holds the relation open.
    let mut r = unsafe { WbufReader::open(index, entry, false) }?;
    while r.next_in(&mut |_| false)?.is_some() {}
    Ok((r.totals().ndocs, r.totals().sum_dl))
}
pub(crate) fn sql_test_wbuf_walk_calls(fcinfo: *mut sift_abi::HostCallInfo, out: *mut u64) -> Result<(), SiftError> {
    let c = host::bool_arg(fcinfo);
    let val = TEST_WBUF_WALKS.with(|w| {
        let v = w.get();
        if c {
            w.set(0);
        }
        v
    });
    unsafe { *out = val };
    Ok(())
}
