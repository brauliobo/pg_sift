use core::fmt;
use core::ops::Deref;

use sift_abi::bytes::{u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry;
use sift_f1_store::live::{LiveRun, RankLive, RegionLive, region_dirty_start};
use sift_f1_store::store_host_wire_types::SIFT_PT_LIVE;
use sift_host::{BlockNo, SiftError};
use sift_page::{ByteSource, PageAt, PageId, PageSource, PinnedPage, SIFT_PAGE_PAYLOAD, StreamReader, payload};

use super::docs::{DocBuffers, SbDocs};
use super::meta::SegmentMeta;
use crate::abi_consts::SIFT_SEG_DIRTY;
use crate::bitmap::pages_count;
use crate::seg_abi_consts::SIFT_SEGFMT_LIVEROWS;
use crate::segment::masks::{OffsetMask, PageMask, has_page, pages_before, pages_of};
use crate::{SIFT_OFFMASK_WORDS, SIFT_SB_PAGES};

const REGION_HEAD: usize = 40;
const REGION_MAX: usize = REGION_HEAD + SIFT_SB_PAGES * SIFT_OFFMASK_WORDS * 8;
const HEADER_BYTES: u64 = 48;

/// Which stored documents still count.
pub trait Liveness {
    /// No document of the superblock is dead, so its rows need no `retain`.
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError>;

    /// Clears the dead documents in `rows`, the masks of the pages set in `pages`, in page order.
    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError>;

    fn dead_docs(&mut self) -> Result<u64, SiftError>;

    /// Lets go of pinned pages.
    fn release(&mut self) {}
}

struct LivePages<S> {
    source: S,
    first: u32,
    npages: u32,
    id: PageId,
}

impl<S: PageSource> LivePages<S> {
    fn with_page<T>(&self, page: u32, read: impl FnOnce(&[u8]) -> Result<T, SiftError>) -> Result<T, SiftError> {
        let block = self.first.checked_add(page).filter(|_| page < self.npages);
        let block = block.ok_or_else(|| self.corrupt(format!("LIVE page {page} of {}.", self.npages)))?;
        let at = PageAt::main(block);
        let pinned = self.source.pin(at)?;
        let result = payload(BlockNo::new(block), &*pinned.read()?, self.id).and_then(read);
        result.map_err(|found| self.source.refuse(Some(at), self.id, found))
    }
}

impl<S: PageSource> LiveRun for LivePages<S> {
    fn npages(&self) -> u32 {
        self.npages
    }

    fn read(&mut self, mut off: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let (page, at) = (off / SIFT_PAGE_PAYLOAD as u64, (off % SIFT_PAGE_PAYLOAD as u64) as usize);
            let (now, later) = dst.split_at_mut(dst.len().min(SIFT_PAGE_PAYLOAD - at));
            self.with_page(u32::try_from(page).unwrap_or(u32::MAX), |used| {
                let bytes = used.get(at..at + now.len());
                let short = || SiftError::corrupt_index(format!("LIVE page {page} holds {} bytes.", used.len()));
                now.copy_from_slice(bytes.ok_or_else(short)?);
                Ok(())
            })?;
            off += now.len() as u64;
            dst = later;
        }
        Ok(())
    }

    fn written(&mut self) -> Result<u64, SiftError> {
        let last = self.npages.saturating_sub(1);
        self.with_page(last, |used| Ok(u64::from(last) * SIFT_PAGE_PAYLOAD as u64 + used.len() as u64))
    }

    fn corrupt(&self, detail: String) -> SiftError {
        self.source.refuse(None, self.id, SiftError::corrupt_index(detail))
    }
}

enum Layout<S: PageSource> {
    Clean,
    Ranks { live: RankLive<LivePages<S>>, stream: Box<StreamReader<S>>, docs: DocBuffers },
    Regions(RegionLive<LivePages<S>>),
}

impl<S: PageSource + Clone> Layout<S> {
    /// Sets a bit in `dirty` for each superblock with dead documents.
    fn open(source: S, meta: &SegmentMeta, dirty: &mut Vec<u8>) -> Result<Self, SiftError> {
        let header = &meta.header;
        let superblocks = header.sb_hi - header.sb_lo + 1;
        let run = LivePages {
            source: source.clone(),
            first: header.live_first,
            npages: header.live_npages,
            id: PageId::new(SIFT_PT_LIVE as u16, header.generation),
        };
        dirty.resize(superblocks.div_ceil(8) as usize, 0);
        if meta.format < SIFT_SEGFMT_LIVEROWS {
            let mut live = RankLive::open(run, superblocks, header.ndocs)?;
            live.dirty(dirty)?;
            let stream = Box::new(super::segment::stream_of(source, header)?);
            return Ok(Self::Ranks { live, stream, docs: DocBuffers::default() });
        }
        let mut live = RegionLive::open(run, superblocks, header.ndocs)?;
        if (meta.format >= crate::seg_abi_consts::SIFT_SEGFMT_FIELDLIVE && meta.fields.is_some())
            != (region_dirty_start(&live.header) != HEADER_BYTES)
        {
            return Err(live.run.corrupt(crate::damage::FIELD_SUMS.to_string_lossy().into_owned()));
        }
        live.dirty(dirty)?;
        Ok(Self::Regions(live))
    }
}

/// The liveness a segment stores itself, as it is when the search begins. What it shares with other readers is in `M`.
pub struct StoredLiveness<S: PageSource, M> {
    meta: M,
    layout: Layout<S>,
    dirty: Vec<u8>,
    loaded: Option<u32>,
    region: Vec<u8>,
    bits: Vec<u64>,
}

impl<S: PageSource, M: Deref<Target = SegmentMeta>> fmt::Debug for StoredLiveness<S, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredLiveness").field("generation", &self.meta.header.generation).finish_non_exhaustive()
    }
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>> StoredLiveness<S, M> {
    pub fn new(source: S, meta: M, entry: &CSiftSegEntry) -> Result<Self, SiftError> {
        let mut dirty = Vec::new();
        let clean = entry.flags & SIFT_SEG_DIRTY == 0;
        let layout = if clean { Layout::Clean } else { Layout::open(source, &meta, &mut dirty)? };
        Ok(Self { meta, layout, dirty, loaded: None, region: Vec::new(), bits: Vec::new() })
    }

    /// The position of a superblock in the liveness run, when the segment covers it.
    fn slot(&self, sb: u32) -> Option<u32> {
        let header = &self.meta.header;
        (header.sb_lo..=header.sb_hi).contains(&sb).then(|| sb - header.sb_lo)
    }
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>> Liveness for StoredLiveness<S, M> {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        let byte = |slot: u32| self.dirty.get(slot as usize / 8).is_some_and(|byte| byte >> (slot % 8) & 1 != 0);
        Ok(!self.slot(sb).is_some_and(byte))
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        let slot = self.slot(sb);
        match &mut self.layout {
            Layout::Clean => Ok(()),
            Layout::Regions(live) => {
                if self.loaded != Some(sb) {
                    self.loaded = None;
                    load_region(live, slot, &mut self.region)?;
                    self.loaded = Some(sb);
                }
                keep_region(&self.region, *pages, rows);
                Ok(())
            }
            Layout::Ranks { live, stream, docs } => {
                let Some(docs) = SbDocs::load(&self.meta, &mut **stream, docs, sb)?.filter(|docs| docs.sb == sb) else {
                    rows.fill(OffsetMask::default());
                    return Ok(());
                };
                self.bits.clear();
                self.bits.extend(live.bits(docs.rank_base, docs.ndocs)?);
                keep_ranks(&self.bits, docs.pages(), docs.rows(), *pages, rows);
                Ok(())
            }
        }
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(match &mut self.layout {
            Layout::Clean => 0,
            Layout::Ranks { live, .. } => live.ndead()?.into(),
            Layout::Regions(live) => live.header.ndead.into(),
        })
    }

    fn release(&mut self) {
        if let Layout::Ranks { stream, .. } = &mut self.layout {
            stream.release();
        }
    }
}

/// Reads the live rows of a superblock: width, page count, page mask, then a mask of that width for each page.
fn load_region<R: LiveRun>(live: &mut RegionLive<R>, slot: Option<u32>, region: &mut Vec<u8>) -> Result<(), SiftError> {
    region.clear();
    let Some(slot) = slot else {
        return Ok(());
    };
    let range = live.region(slot)?;
    let len = range.end - range.start;
    if len == 0 {
        return Ok(());
    }
    if !(REGION_HEAD as u64..=REGION_MAX as u64).contains(&len) {
        return Err(live.run.corrupt(crate::damage::LIVE_ROWS_LENGTH.to_string_lossy().into_owned()));
    }
    region.resize(len as usize, 0);
    live.run.read(range.start, region)?;
    let (width, count) = (u32_at(region, 0) as usize, u32_at(region, 4) as usize);
    let sound = (8..=SIFT_OFFMASK_WORDS * 8).contains(&width)
        && width % 8 == 0
        && (1..=SIFT_SB_PAGES).contains(&count)
        && region.len() == REGION_HEAD + count * width
        && count == pages_count(&region_pages(region)) as usize;
    if !sound {
        return Err(live.run.corrupt(crate::damage::LIVE_ROWS_HEADER.to_string_lossy().into_owned()));
    }
    Ok(())
}

fn region_pages(region: &[u8]) -> PageMask {
    core::array::from_fn(|w| u64_at(region, 8 + 8 * w))
}

fn keep_region(region: &[u8], pages: PageMask, rows: &mut [OffsetMask]) {
    if region.is_empty() {
        return rows.fill(OffsetMask::default());
    }
    let (width, live) = (u32_at(region, 0) as usize, region_pages(region));
    for (page, row) in pages_of(pages).zip(rows) {
        let stored = has_page(&live, page).then(|| &region[REGION_HEAD + pages_before(&live, page) * width..][..width]);
        let stored = stored.unwrap_or_default();
        for (w, word) in row.iter_mut().enumerate() {
            *word &= if w * 8 < stored.len() { u64_at(stored, w * 8) } else { 0 };
        }
    }
}

/// `bits` has a bit for each stored document of the superblock, in page and row order.
fn keep_ranks(bits: &[u64], stored: &PageMask, stored_rows: &[OffsetMask], pages: PageMask, rows: &mut [OffsetMask]) {
    let mut wanted = rows.iter_mut();
    let mut rank = 0;
    for page in 0..SIFT_SB_PAGES {
        let mut row = if has_page(&pages, page) { wanted.next() } else { None };
        let stored =
            if has_page(stored, page) { stored_rows[pages_before(stored, page)] } else { OffsetMask::default() };
        for (w, &word) in stored.iter().enumerate() {
            if let Some(row) = &mut row {
                row[w] &= live_of(bits, rank, word);
            }
            rank += word.count_ones() as usize;
        }
    }
}

/// The documents of `word` whose bits, counted from `rank`, are set.
fn live_of(bits: &[u64], mut rank: usize, mut word: u64) -> u64 {
    let mut live = 0;
    while word != 0 {
        live |= (word & word.wrapping_neg()) * (bits[rank / 64] >> (rank % 64) & 1);
        rank += 1;
        word &= word - 1;
    }
    live
}

impl<S: PageSource + Clone> StoredLiveness<S, &SegmentMeta> {
    pub(super) fn for_verification<'a>(
        source: S,
        meta: &'a SegmentMeta,
    ) -> Result<StoredLiveness<S, &'a SegmentMeta>, SiftError> {
        let mut dirty = Vec::new();
        let layout = Layout::open(source, meta, &mut dirty)?;
        Ok(StoredLiveness { meta, layout, dirty, loaded: None, region: Vec::new(), bits: Vec::new() })
    }

    pub(super) fn verified_rows(
        &mut self,
        sb: u32,
        pages: PageMask,
        rows: &[OffsetMask],
    ) -> Result<Vec<OffsetMask>, SiftError> {
        let mut kept = rows.to_vec();
        self.retain(sb, &pages, &mut kept)?;
        if matches!(self.layout, Layout::Regions(_)) {
            if self.region.is_empty() || region_pages(&self.region) != pages {
                return Err(SiftError::corrupt_index(format!("The live rows of SB {sb} are not those of its pages.")));
            }
            let width = u32_at(&self.region, 0) as usize;
            for (row, stored) in kept.iter().zip(self.region[REGION_HEAD..].chunks_exact(width)) {
                for (word, &bits) in row.iter().enumerate() {
                    if word * 8 < width && bits != u64_at(stored, word * 8) {
                        return Err(SiftError::corrupt_index(
                            "Live row contains offsets absent from the document map.",
                        ));
                    }
                }
            }
            if rows.iter().any(|row| row[width / 8..].iter().any(|&w| w != 0)) {
                return Err(SiftError::corrupt_index("Live row is shorter than its document mask."));
            }
        }
        if kept != rows && self.is_clean(sb)? {
            return Err(SiftError::corrupt_index(format!("SB {sb} has dead documents and no dirty bit.")));
        }
        Ok(kept)
    }

    pub(super) fn verify_slot(&mut self, slot: u32, dead: u32) -> Result<(), SiftError> {
        if let Layout::Regions(live) = &mut self.layout
            && live.header.tbl_ndead == live.header.ndead
            && live.slot_dead(slot)? != dead
        {
            return Err(SiftError::corrupt_index(format!("Dead posting count differs for slot {slot}.")));
        }
        Ok(())
    }

    pub(super) fn verify_totals(
        &mut self,
        dirty_flag: bool,
        dead: u64,
        dead_dl: u64,
        slots: u32,
    ) -> Result<(), SiftError> {
        let h = &self.meta.header;
        if dead != self.dead_docs()? || (!dirty_flag && (dead != 0 || self.dirty.iter().any(|&b| b != 0))) {
            return Err(SiftError::corrupt_index("Dead document count or dirty flag differs from the live rows."));
        }
        match &mut self.layout {
            Layout::Ranks { live, .. } => {
                let len = h.ndocs.div_ceil(8);
                if h.ndocs % 8 != 0 {
                    let mut tail = [0];
                    live.run.read((8 + live.nsb.div_ceil(8) as u64).next_multiple_of(8) + len - 1, &mut tail)?;
                    if tail[0] >> (h.ndocs % 8) != 0 {
                        return Err(SiftError::corrupt_index("Bits set past the last live document."));
                    }
                }
            }
            Layout::Regions(live) => {
                let header = live.header;
                if header.dead_dl != dead_dl || (header.tbl_ndead == header.ndead && header.nslots != slots) {
                    return Err(SiftError::corrupt_index(
                        "Live header disagrees with document lengths or dictionary slots.",
                    ));
                }
                let mut end = header.rows_off;
                for entry in &self.meta.dir {
                    let region = live.region(entry.sb - h.sb_lo)?;
                    if region.start != end {
                        return Err(SiftError::corrupt_index("Live rows do not follow the document map."));
                    }
                    end = region.end;
                }
                if end != header.tbl_off {
                    return Err(SiftError::corrupt_index("Live row size differs from the header."));
                }
                const BOUND: usize = crate::segment::live::Live2BoundEntry::WIRE_SIZE;
                if let Some(bh) = live.bounds_header::<BOUND>()?
                    && bh.nentries > 0
                {
                    let entries = live
                        .bounds::<BOUND>()?
                        .ok_or_else(|| SiftError::corrupt_index("Bound override checksum mismatch."))?;
                    let mut prev = None;
                    for raw in entries {
                        let key = (u64_at(&raw, 0), u32_at(&raw, 8));
                        if !(h.sb_lo..=h.sb_hi).contains(&key.1) || prev.is_some_and(|p| p >= key) {
                            return Err(SiftError::corrupt_index(
                                "Bound override entries outside the segment or out of order.",
                            ));
                        }
                        prev = Some(key);
                    }
                }
            }
            Layout::Clean => return Err(SiftError::invariant("Verification requires stored liveness.")),
        }
        Ok(())
    }
}
