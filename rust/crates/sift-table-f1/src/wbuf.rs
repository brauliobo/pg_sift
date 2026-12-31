//! Pages of a table write buffer: the header that lists the data pages, and the data pages.

use crate::gcache_engine::SIFT_TBL_REC_DEAD;
use crate::relcache::find_page_rec_offset;
use sift_abi::align::align8;
use sift_abi::bytes::{PageBytes, put_u16_at, put_u32_at, put_u64_at, u16_at, u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f1_store::dml_leaf_abi_types::CSiftTblRec;
use sift_f1_store::dml_leaf_consts::SIFT_TBL_WBUF_MAGIC;
use sift_f1_store::enc::{SIFT_TBL_MAX_WBUF_PAGES, SIFT_TBL_PAGE_OVFDATA, SIFT_TBL_REC_OVF};
use sift_f1_store::wire::MAX_HEAP_TUPLES_PER_PAGE;
use sift_host::SiftError;
use sift_host::pg_consts::{SIFT_PAGE_DATA_OFFSET, TBL_WBUF_HDR_PAGE_OFF};

/// Maximum offsets per virtual block (`SIFT_TBL_MAX_OFF`).
pub const SIFT_TBL_MAX_OFF: u16 = MAX_HEAP_TUPLES_PER_PAGE;
/// `SiftTblPageHdr` serialized byte size: `16 + 291 * 2 = 598`, aligned to 8 = `600`.
pub(crate) const TBL_PAGE_HDR_RAW_SIZE: usize = 16 + (SIFT_TBL_MAX_OFF as usize) * 2;
pub const TBL_PAGE_INIT: usize = align8(TBL_PAGE_HDR_RAW_SIZE);
/// `SiftTblRec` header wire size (24 bytes).
pub(crate) const TBL_REC_HDR_SIZE: usize = 24;

// Compile-time guardrails matching C `src/table/f1/table.h` (`MAXALIGN(sizeof(SiftTblPageHdr))`).
const _: () = assert!(TBL_PAGE_HDR_RAW_SIZE == 598);
const _: () = assert!(TBL_PAGE_INIT == 600);
const _: () = assert!(TBL_REC_HDR_SIZE == 24);

pub fn write_buffer_capacity(limit_kb: i32, vblocks_sb: u32) -> u32 {
    let pages = ((limit_kb.max(0) as u64) * 1024 / sift_abi::SIFT_RS_BLCKSZ as u64)
        .min(sift_f1_store::enc::SIFT_TBL_MAX_WBUF_PAGES as u64) as u32;
    let sb = vblocks_sb.max(1);
    (pages / sb).max(1) * sb
}

pub fn path_zones_key<'s>(segs: impl ExactSizeIterator<Item = &'s CSiftSegEntry>) -> u64 {
    let count = segs.len() as u64;
    segs.fold(count, |key, seg| {
        let generation = if seg.kind == sift_abi::format::SIFT_SEG_IMMUTABLE { seg.generation } else { 0 };
        key.wrapping_mul(1_000_003).wrapping_add(generation)
    })
}

const HDR_VBASE: usize = TBL_WBUF_HDR_PAGE_OFF + 8;
const HDR_VCAP: usize = TBL_WBUF_HDR_PAGE_OFF + 16;
const HDR_NPAGES: usize = TBL_WBUF_HDR_PAGE_OFF + 20;
const HDR_PAGES: usize = TBL_WBUF_HDR_PAGE_OFF + 24;
/// `pd_lower` of a write buffer header: the page list always counts whole.
const HDR_END: usize = HDR_PAGES + SIFT_TBL_MAX_WBUF_PAGES * 4;
const PD_LOWER: usize = 12;

const PAGE_NROWS: usize = SIFT_PAGE_DATA_OFFSET + 4;
const PAGE_FLAGS: usize = SIFT_PAGE_DATA_OFFSET + 6;
const PAGE_VBLOCK: usize = SIFT_PAGE_DATA_OFFSET + 8;
const PAGE_OVF_NEXT: usize = SIFT_PAGE_DATA_OFFSET + 12;
const REC_XMIN: usize = 4;
const REC_FLAGS: usize = 12;
const REC_AUX: usize = 16;

/// A write buffer header whose page list fits the page.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct WbufHeader {
    pub vbase: u64,
    pub vcap: u32,
    pub npages: u32,
}

impl WbufHeader {
    pub fn read(page: &PageBytes) -> Result<Self, SiftError> {
        let hdr =
            Self { vbase: u64_at(page, HDR_VBASE), vcap: u32_at(page, HDR_VCAP), npages: u32_at(page, HDR_NPAGES) };
        let listed = hdr.npages.max(hdr.vcap);
        if listed as usize > SIFT_TBL_MAX_WBUF_PAGES {
            return Err(SiftError::corrupt_other_data(format!(
                "The write buffer header lists {listed} pages, at most {SIFT_TBL_MAX_WBUF_PAGES} fit."
            )));
        }
        Ok(hdr)
    }

    /// Writes the header of a write buffer whose first data page is `first`.
    pub fn init(page: &mut PageBytes, vbase: u64, vcap: u32, first: u32) {
        put_u32_at(page, TBL_WBUF_HDR_PAGE_OFF, SIFT_TBL_WBUF_MAGIC);
        put_u64_at(page, HDR_VBASE, vbase);
        put_u32_at(page, HDR_VCAP, vcap);
        put_u32_at(page, HDR_NPAGES, 1);
        put_u32_at(page, HDR_PAGES, first);
        put_u16_at(page, PD_LOWER, HDR_END as u16);
    }

    pub const fn is_full(&self) -> bool {
        self.npages >= self.vcap
    }

    pub fn blocks<'a>(&self, page: &'a PageBytes) -> impl Iterator<Item = u32> + 'a {
        page[self.list()].chunks_exact(4).map(|b| u32_at(b, 0))
    }

    /// Appends the data page `blk` to a header that is not full; returns its virtual block.
    pub fn push(&self, page: &mut PageBytes, blk: u32) -> u32 {
        put_u32_at(page, HDR_PAGES + self.npages as usize * 4, blk);
        put_u32_at(page, HDR_NPAGES, self.npages + 1);
        self.vbase as u32 + self.npages
    }

    /// Moves the listed data pages.
    pub fn relocate(
        &self,
        page: &mut PageBytes,
        remap: impl Fn(u32) -> Result<u32, SiftError>,
    ) -> Result<(), SiftError> {
        page[self.list()].chunks_exact_mut(4).try_for_each(|b| remap_at(b, 0, &remap))
    }

    const fn list(&self) -> core::ops::Range<usize> {
        HDR_PAGES..HDR_PAGES + self.npages as usize * 4
    }
}

fn remap_at(bytes: &mut [u8], off: usize, remap: impl Fn(u32) -> Result<u32, SiftError>) -> Result<(), SiftError> {
    let blk = remap(u32_at(bytes, off))?;
    put_u32_at(bytes, off, blk);
    Ok(())
}

/// Completes a zeroed data page of a write buffer.
pub fn init_data_page(page: &mut PageBytes, vblock: u32, flags: u16) {
    put_u32_at(page, PAGE_OVF_NEXT, INVALID_BLOCK_NUMBER);
    put_u32_at(page, PAGE_VBLOCK, vblock);
    put_u16_at(page, PAGE_FLAGS, flags);
}

/// Moves the overflow blocks a data page of `generation` references.
pub fn relocate_data_page(
    page: &mut PageBytes,
    generation: u64,
    remap: impl Fn(u32) -> Result<u32, SiftError>,
) -> Result<(), SiftError> {
    if u16_at(page, PAGE_FLAGS) & SIFT_TBL_PAGE_OVFDATA != 0 {
        return remap_at(page, PAGE_OVF_NEXT, remap);
    }
    for off in 1..=u32::from(u16_at(page, PAGE_NROWS)) {
        if let Some(rec) = find_page_rec_offset(page, generation, off)?
            && u16_at(page, rec + REC_FLAGS) & SIFT_TBL_REC_OVF != 0
        {
            remap_at(page, rec + REC_AUX, &remap)?;
        }
    }
    Ok(())
}

/// A row that a data page of a write buffer holds.
#[derive(Copy, Clone, Debug)]
pub struct PageRec<'p> {
    pub off: u16,
    pub head: CSiftTblRec,
    at: usize,
    inline: &'p [u8],
}

impl<'p> PageRec<'p> {
    /// The tuple, or the first page of the chain that holds it.
    pub fn tuple(&self) -> Result<&'p [u8], u32> {
        if self.head.flags & SIFT_TBL_REC_OVF == 0 { Ok(self.inline) } else { Err(self.head.aux) }
    }

    pub fn is_dead(&self) -> bool {
        self.head.flags & SIFT_TBL_REC_DEAD != 0
    }
}

pub fn is_overflow_page(page: &PageBytes) -> bool {
    u16_at(page, PAGE_FLAGS) & SIFT_TBL_PAGE_OVFDATA != 0
}

pub fn page_vblock(page: &PageBytes) -> u32 {
    u32_at(page, PAGE_VBLOCK)
}

pub fn page_nrows(page: &PageBytes) -> u16 {
    u16_at(page, PAGE_NROWS)
}

/// The row at `off` of a data page of `generation`, unless the slot is empty.
pub fn page_rec(page: &PageBytes, generation: u64, off: u16) -> Result<Option<PageRec<'_>>, SiftError> {
    let Some(at) = find_page_rec_offset(page, generation, u32::from(off))? else {
        return Ok(None);
    };
    let head = CSiftTblRec {
        len: u32_at(page, at),
        xmin: u32_at(page, at + REC_XMIN),
        cmin: u32_at(page, at + 8),
        flags: u16_at(page, at + REC_FLAGS),
        inline_len: u16_at(page, at + 14),
        aux: u32_at(page, at + REC_AUX),
        token: u32_at(page, at + 20),
    };
    let inline = if head.flags & SIFT_TBL_REC_OVF == 0 { head.len as usize } else { usize::from(head.inline_len) };
    let start = at + TBL_REC_HDR_SIZE;
    Ok(Some(PageRec { off, head, at, inline: &page[start..start + inline] }))
}

/// The rows of a data page of `generation`, in the order of their offsets.
pub fn page_recs(page: &PageBytes, generation: u64) -> impl Iterator<Item = Result<PageRec<'_>, SiftError>> {
    (1..=page_nrows(page)).filter_map(move |off| page_rec(page, generation, off).transpose())
}

/// A change of the header of a stored row.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RecEdit {
    Flags(u16),
    Xmin(u32),
}

/// Changes the row at `off`; false when there is none.
pub fn edit_page_rec(
    page: &mut PageBytes,
    generation: u64,
    off: u16,
    edit: impl FnOnce(&CSiftTblRec) -> Result<Option<RecEdit>, SiftError>,
) -> Result<bool, SiftError> {
    let Some(rec) = page_rec(page, generation, off)? else {
        return Ok(false);
    };
    let (at, change) = (rec.at, edit(&rec.head)?);
    match change {
        Some(RecEdit::Flags(flags)) => put_u16_at(page, at + REC_FLAGS, flags),
        Some(RecEdit::Xmin(xmin)) => put_u32_at(page, at + REC_XMIN, xmin),
        None => {}
    }
    Ok(change.is_some())
}
