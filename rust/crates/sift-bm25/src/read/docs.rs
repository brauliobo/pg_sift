use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use sift_abi::bytes::{u32_at, u64_at};
use sift_host::SiftError;
use sift_page::ByteSource;

use super::meta::SegmentMeta;
use crate::abi_consts::SIFT_MAX_OFFSET;
use crate::bitmap::chunk::{chunk_check, chunk_count, chunk_offsets, chunk_pagemask};
use crate::bitmap::pages_count;
use crate::seg_abi_consts::SIFT_DL_CODE_SHIFT;
use crate::segment::masks::{OffsetMask, PageMask, has_page, pages_before, pages_of};
use crate::segment::{dl_row_bytes, expand_dl, packed_dl};
use crate::varint::align4;
use crate::{SIFT_BLK_PAGES, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};

const ROW_ALIGN: usize = 16;
const NONE: usize = usize::MAX;

#[derive(Copy, Clone, Debug, Default)]
struct PageRows {
    before: u32,
    stored_at: u32,
    at: u32,
    len: u16,
    expanded: bool,
}

#[derive(Debug, Default)]
struct FieldRows {
    loaded: Option<usize>,
    lengths: Vec<u16>,
}

/// The superblock a reader is at, decoded.
#[derive(Debug)]
pub(super) struct DocBuffers {
    loaded: usize,
    indexed: bool,
    record: Vec<u8>,
    code: i32,
    rows_at: usize,
    pages: PageMask,
    offsets: Vec<OffsetMask>,
    index: Box<[PageRows; SIFT_SB_PAGES]>,
    lengths: Vec<u16>,
    fields: Vec<FieldRows>,
    field_record: Vec<u8>,
}

impl Default for DocBuffers {
    fn default() -> Self {
        Self {
            loaded: NONE,
            indexed: false,
            record: Vec::new(),
            code: 0,
            rows_at: 0,
            pages: PageMask::default(),
            offsets: Vec::new(),
            index: Box::new([PageRows::default(); SIFT_SB_PAGES]),
            lengths: Vec::new(),
            fields: Vec::new(),
            field_record: Vec::new(),
        }
    }
}

fn corrupt(detail: impl Into<String>) -> SiftError {
    SiftError::corrupt_index(detail)
}

impl DocBuffers {
    fn load<B: ByteSource>(&mut self, meta: &SegmentMeta, bytes: &mut B, i: usize) -> Result<(), SiftError> {
        if self.loaded == i {
            return Ok(());
        }
        (self.loaded, self.indexed) = (NONE, false);
        let entry = meta.dir[i];
        self.record.resize((meta.record_end(i) - entry.off) as usize, 0);
        bytes.read(entry.off, &mut self.record)?;
        let (head, chunk_len) = (u32_at(&self.record, 0), u32_at(&self.record, 4) as usize);
        let ndocs = head & ((1 << SIFT_DL_CODE_SHIFT) - 1);
        self.code = (head >> SIFT_DL_CODE_SHIFT) as i32;
        let chunk = self.record[8..].get(..chunk_len).filter(|chunk| ndocs == entry.ndocs && chunk.len() >= 4);
        let chunk = chunk.ok_or_else(|| {
            corrupt(format!("DOCMAP record of SB {} has {ndocs} docs and a chunk of {chunk_len} bytes.", entry.sb))
        })?;
        if self.code > 2 {
            return Err(corrupt("DOCMAP record has invalid dl width code."));
        }
        if chunk_count(chunk) != ndocs {
            return Err(corrupt("DOCMAP chunk count does not match doc count."));
        }
        chunk_check(chunk).map_err(|_| corrupt("DOCMAP page chunk is corrupt."))?;
        self.pages = chunk_pagemask(chunk);
        self.offsets.resize(pages_count(&self.pages) as usize, OffsetMask::default());
        if chunk_offsets(chunk, &self.pages, self.offsets.as_flattened_mut()) != self.offsets.len() {
            return Err(corrupt("DOCMAP chunk offsets count mismatch."));
        }
        self.rows_at = align4(8 + chunk_len as u64) as usize;
        self.loaded = i;
        Ok(())
    }

    /// Finds the length row of each page.
    fn index(&mut self, ndocs: u32) -> Result<(), SiftError> {
        if self.indexed {
            return Ok(());
        }
        let (mut stored_at, mut at, mut before) = (self.rows_at, 0, 0);
        for (page, rows) in pages_of(self.pages).zip(&self.offsets) {
            let len = rows.iter().rposition(|&w| w != 0).map_or(0, |w| w * 64 + 64 - rows[w].leading_zeros() as usize);
            if len == 0 || len > SIFT_MAX_OFFSET {
                return Err(corrupt("DOCMAP record has an empty or oversized page."));
            }
            self.index[page] =
                PageRows { before, stored_at: stored_at as u32, at: at as u32, len: len as u16, expanded: false };
            stored_at += dl_row_bytes(self.code, len);
            at += len.next_multiple_of(ROW_ALIGN);
            before += rows.iter().map(|w| w.count_ones()).sum::<u32>();
        }
        if before != ndocs {
            return Err(corrupt("DOCMAP record doc count does not match directory entry."));
        }
        if align4(stored_at as u64) != self.record.len() as u64 || stored_at > self.record.len() {
            return Err(corrupt("DOCMAP record row bytes do not match record length."));
        }
        self.lengths.resize(at, 0);
        self.indexed = true;
        Ok(())
    }

    fn expand(&mut self, page: usize) {
        let row = &mut self.index[page];
        if !row.expanded {
            let (stored, len) = (&self.record[row.stored_at as usize..], usize::from(row.len));
            let lengths = &mut self.lengths[row.at as usize..][..len];
            lengths.iter_mut().zip(expand_dl(stored, len, self.code)).for_each(|(slot, length)| *slot = length);
            row.expanded = true;
        }
    }

    fn load_field<B: ByteSource>(&mut self, meta: &SegmentMeta, bytes: &mut B, field: usize) -> Result<(), SiftError> {
        let totals = meta.fields.as_ref().filter(|totals| field < totals.sum_dl.len());
        let totals = totals.ok_or_else(|| SiftError::invariant(format!("the segment has no field {field}")))?;
        self.fields.resize_with(totals.sum_dl.len(), FieldRows::default);
        if self.fields[field].loaded == Some(self.loaded) {
            return Ok(());
        }
        self.fields[field].loaded = None;
        let mut raw = [0; 16];
        bytes.read(totals.dir_off + ((self.loaded * totals.sum_dl.len() + field) * 16) as u64, &mut raw)?;
        let (off, len, code) = (u64_at(&raw, 0), u32_at(&raw, 8), i32::from(raw[12]));
        if code > 2 {
            return Err(corrupt("Field length record has invalid width code."));
        }
        if len != 0 && (off < meta.recs_end || off.saturating_add(u64::from(len)) > meta.dir_off) {
            return Err(corrupt("Field length record is outside records section."));
        }
        let stored: usize = pages_of(self.pages).map(|page| dl_row_bytes(code, self.index[page].len.into())).sum();
        if len != 0 && len as usize != stored {
            return Err(corrupt("Field length record byte size mismatch."));
        }
        let lengths = &mut self.fields[field].lengths;
        lengths.clear();
        lengths.resize(self.lengths.len(), 0);
        if len != 0 {
            self.field_record.resize(stored, 0);
            bytes.read(off, &mut self.field_record)?;
            let mut rest = &self.field_record[..];
            for page in pages_of(self.pages) {
                let (at, len) = (self.index[page].at as usize, usize::from(self.index[page].len));
                let lengths = &mut lengths[at..at + len];
                lengths.iter_mut().zip(expand_dl(rest, len, code)).for_each(|(slot, length)| *slot = length);
                rest = &rest[dl_row_bytes(code, len)..];
            }
        }
        self.fields[field].loaded = Some(self.loaded);
        Ok(())
    }
}

/// The documents of one superblock.
#[derive(Debug)]
pub struct SbDocs<'s, B> {
    pub sb: u32,
    pub ndocs: u32,
    /// Documents of the segment in superblocks before this one.
    pub rank_base: u64,
    meta: &'s SegmentMeta,
    bytes: &'s mut B,
    docs: &'s mut DocBuffers,
}

impl<'s, B: ByteSource> SbDocs<'s, B> {
    pub(super) fn load(
        meta: &'s SegmentMeta,
        bytes: &'s mut B,
        docs: &'s mut DocBuffers,
        sb: u32,
    ) -> Result<Option<Self>, SiftError> {
        let next = docs.loaded.wrapping_add(1);
        let follows = docs.loaded != NONE && sb == meta.dir[docs.loaded].sb + 1;
        let i = if follows { next } else { meta.first_at_or_after(sb) };
        let Some(entry) = meta.dir.get(i) else {
            return Ok(None);
        };
        docs.load(meta, bytes, i)?;
        Ok(Some(Self { sb: entry.sb, ndocs: entry.ndocs, rank_base: meta.rank(i), meta, bytes, docs }))
    }

    pub(super) fn row_code(&self) -> i32 {
        self.docs.code
    }

    pub const fn pages(&self) -> &PageMask {
        &self.docs.pages
    }

    /// The masks of all pages that have documents, in page order.
    pub fn rows(&self) -> &[OffsetMask] {
        &self.docs.offsets
    }

    /// Documents of this superblock on pages before `page`. `None` when the page has no documents.
    pub fn docs_before(&mut self, page: u8) -> Result<Option<u32>, SiftError> {
        self.docs.index(self.ndocs)?;
        let page = usize::from(page);
        Ok(has_page(&self.docs.pages, page).then(|| self.docs.index[page].before))
    }

    /// The document lengths of the wanted pages of a block, a bit of `want` for each page.
    pub fn lengths(&mut self, block: usize, want: u16) -> Result<BlockRows<'_>, SiftError> {
        self.docs.index(self.ndocs)?;
        let want = self.stored(block, want);
        (0..SIFT_BLK_PAGES)
            .filter(|pg| want >> pg & 1 != 0)
            .for_each(|pg| self.docs.expand(block * SIFT_BLK_PAGES + pg));
        Ok(self.block_rows(&self.docs.lengths, block, want))
    }

    /// The same for the lengths of one field.
    pub fn field_lengths(&mut self, field: usize, block: usize, want: u16) -> Result<BlockRows<'_>, SiftError> {
        self.docs.index(self.ndocs)?;
        self.docs.load_field(self.meta, self.bytes, field)?;
        Ok(self.block_rows(&self.docs.fields[field].lengths, block, self.stored(block, want)))
    }

    /// The document lengths as they are stored, to be kept after the reader has moved on.
    pub(super) fn packed_lengths(&mut self) -> Result<PackedLengths, SiftError> {
        self.docs.index(self.ndocs)?;
        let DocBuffers { pages, index, rows_at, code, record, .. } = &*self.docs;
        let row = |page: usize| (index[page].stored_at - *rows_at as u32, index[page].len);
        Ok(PackedLengths {
            pages: *pages,
            before: core::array::from_fn(|word| pages_before(pages, word * 64) as u16),
            rows: pages_of(*pages).map(row).collect(),
            stored: record[*rows_at..].into(),
            code: *code,
        })
    }

    const fn stored(&self, block: usize, want: u16) -> u16 {
        let page = block * SIFT_BLK_PAGES;
        want & (self.docs.pages[page / 64] >> (page % 64)) as u16
    }

    fn block_rows<'a>(&'a self, lengths: &'a [u16], block: usize, want: u16) -> BlockRows<'a> {
        let page = block * SIFT_BLK_PAGES;
        BlockRows { lengths, index: &self.docs.index[page..page + SIFT_BLK_PAGES], want }
    }
}

/// The lengths of the documents of a superblock: where the row of each page starts and how long it is.
#[derive(Debug)]
pub(super) struct PackedLengths {
    pages: PageMask,
    /// How many pages have documents before each word of `pages`.
    before: [u16; SIFT_PAGEMASK_WORDS],
    rows: Box<[(u32, u16)]>,
    stored: Box<[u8]>,
    code: i32,
}

impl PackedLengths {
    /// The number of a page among those with documents, and its lengths.
    pub(super) fn row(&self, page: usize) -> Option<(usize, PackedRow<'_>)> {
        let (word, bit) = (self.pages[page / 64], 1 << (page % 64));
        let row = usize::from(self.before[page / 64]) + (word & (bit - 1)).count_ones() as usize;
        let &(start, len) = self.rows.get(row).filter(|_| word & bit != 0)?;
        Some((row, PackedRow { stored: &self.stored[start as usize..], len: len.into(), code: self.code }))
    }

    pub(super) fn memory(&self) -> usize {
        size_of_val(&self.rows[..]) + self.stored.len()
    }
}

/// The lengths of the documents of one page.
pub(super) struct PackedRow<'a> {
    stored: &'a [u8],
    len: usize,
    code: i32,
}

impl PackedRow<'_> {
    /// The length at `offset`, 0 where there is no document.
    #[inline]
    pub(super) fn get(&self, offset: usize) -> u16 {
        if offset < self.len { packed_dl(self.stored, offset, self.code) } else { 0 }
    }
}

/// Cached decoded document lengths for one superblock, shared across queries on an open segment.
#[derive(Debug)]
pub(super) struct CachedSb {
    pages: PageMask,
    index: Box<[PageRows; SIFT_SB_PAGES]>,
    lengths: Vec<u16>,
    fields: Vec<OnceLock<Vec<u16>>>,
}

impl CachedSb {
    pub(super) fn block_lengths(&self, block: usize, want: u16) -> BlockRows<'_> {
        let page = block * SIFT_BLK_PAGES;
        let stored = want & (self.pages[page / 64] >> (page % 64)) as u16;
        BlockRows { lengths: &self.lengths, index: &self.index[page..page + SIFT_BLK_PAGES], want: stored }
    }

    pub(super) fn block_field_lengths(&self, field: usize, block: usize, want: u16) -> Option<BlockRows<'_>> {
        let lengths = self.fields.get(field)?.get()?;
        let page = block * SIFT_BLK_PAGES;
        let stored = want & (self.pages[page / 64] >> (page % 64)) as u16;
        Some(BlockRows { lengths, index: &self.index[page..page + SIFT_BLK_PAGES], want: stored })
    }

    pub(super) fn store_field(&self, field: usize, lengths: Vec<u16>) {
        if let Some(slot) = self.fields.get(field) {
            let _ = slot.set(lengths);
        }
    }
}

#[derive(Debug, Default)]
struct DocCacheInner {
    used: usize,
    sbs: HashMap<u32, Arc<CachedSb>>,
}

/// Memory-bounded cache of decoded superblock document lengths, owned by an open index or segment.
#[derive(Debug)]
pub struct DocCache {
    budget: usize,
    inner: RwLock<DocCacheInner>,
}

impl DocCache {
    /// Creates a cache that holds at most `budget` bytes of decoded document lengths.
    pub fn new(budget: usize) -> Self {
        Self { budget, inner: RwLock::new(DocCacheInner::default()) }
    }

    pub(super) fn get(&self, sb: u32) -> Option<Arc<CachedSb>> {
        self.inner.read().ok()?.sbs.get(&sb).cloned()
    }

    pub(super) fn insert(&self, sb: u32, entry: Arc<CachedSb>, bytes: usize) -> Arc<CachedSb> {
        if let Ok(mut guard) = self.inner.write() {
            if let Some(existing) = guard.sbs.get(&sb) {
                return Arc::clone(existing);
            }
            if guard.used.saturating_add(bytes) <= self.budget {
                guard.used += bytes;
                guard.sbs.insert(sb, Arc::clone(&entry));
            }
        }
        entry
    }
}

impl DocBuffers {
    /// Expands all pages of the currently loaded superblock into a shareable `CachedSb`.
    pub(super) fn build_cached(&mut self, meta: &SegmentMeta, ndocs: u32) -> Result<(Arc<CachedSb>, usize), SiftError> {
        self.index(ndocs)?;
        for page in pages_of(self.pages) {
            self.expand(page);
        }
        let nfields = meta.fields.as_ref().map_or(0, |f| f.sum_dl.len());
        let fields = (0..nfields).map(|_| OnceLock::new()).collect();
        let bytes = size_of::<CachedSb>()
            + size_of::<[PageRows; SIFT_SB_PAGES]>()
            + nfields * size_of::<OnceLock<Vec<u16>>>()
            + self.lengths.len() * size_of::<u16>() * (1 + nfields);
        let cached =
            Arc::new(CachedSb { pages: self.pages, index: self.index.clone(), lengths: self.lengths.clone(), fields });
        Ok((cached, bytes))
    }

    pub(super) fn load_field_vec<B: ByteSource>(
        &mut self,
        meta: &SegmentMeta,
        bytes: &mut B,
        field: usize,
        ndocs: u32,
    ) -> Result<Vec<u16>, SiftError> {
        self.index(ndocs)?;
        self.load_field(meta, bytes, field)?;
        Ok(self.fields[field].lengths.clone())
    }
}

/// The length rows of a block: for each wanted page the lengths by row offset, zero where there is no document.
#[derive(Debug)]
pub struct BlockRows<'a> {
    lengths: &'a [u16],
    index: &'a [PageRows],
    want: u16,
}

impl BlockRows<'_> {
    pub fn row(&self, page: usize) -> Option<&[u16]> {
        let row = self.index.get(page).filter(|_| self.want >> page & 1 != 0)?;
        self.lengths.get(row.at as usize..)?.get(..usize::from(row.len))
    }
}
