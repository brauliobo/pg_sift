use core::fmt;
use core::ops::{Deref, Range};

use sift_host::{BlockNo, SiftError};

use crate::extents::ExtentMap;
use crate::layout::{PageId, payload};
use crate::read_ahead::ReadAhead;
use crate::source::{Fork, PageAt, PageSource, PinnedPage};
use crate::{Extent, SIFT_PAGE_PAYLOAD};

const MAX_PINS: usize = sift_host::pg_consts_shared::SIFT_SR_PINS;
const PREFETCH_BLOCKS: usize = 512;
const RUN_PAGES: u32 = 3;

/// Bytes addressed by offset. No page stays locked after a call.
pub trait ByteSource {
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fills `dst` from `off`. Fails when the source has fewer bytes.
    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;

    /// Lets go of cached resources. The source can still be read.
    fn release(&mut self) {}

    /// Announces reads of several sources of one kind, all from the same relation.
    fn prefetch_group(_ranges: &[(&Self, Range<u64>)]) -> Result<(), SiftError>
    where
        Self: Sized,
    {
        Ok(())
    }
}

impl<B: ByteSource> ByteSource for &mut B {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        (**self).read(off, dst)
    }

    fn release(&mut self) {
        (**self).release();
    }
}

impl ByteSource for &[u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let bytes = usize::try_from(off).ok().and_then(|off| self.get(off..)?.get(..dst.len()));
        let bytes = bytes.ok_or_else(|| {
            SiftError::corrupt_index(format!("Read of {} bytes at offset {off} is past the end.", dst.len()))
        })?;
        dst.copy_from_slice(bytes);
        Ok(())
    }
}

/// Reads the pages of a list of extents as one run of bytes. Keeps the last pages pinned.
pub struct StreamReader<S: PageSource> {
    source: S,
    id: PageId,
    map: ExtentMap,
    pins: Vec<(BlockNo, S::Page)>,
    ahead: ReadAhead,
}

impl<S: PageSource> fmt::Debug for StreamReader<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamReader")
            .field("id", &self.id)
            .field("pages", &self.map.pages())
            .field("pins", &self.pins.len())
            .finish_non_exhaustive()
    }
}

/// Bytes that are either on a share-locked page or in the caller's scratch buffer.
pub enum Lent<'a, P: PinnedPage + 'a> {
    Page(P::Bytes<'a>, Range<usize>),
    Copied(&'a [u8]),
}

impl<P: PinnedPage> fmt::Debug for Lent<'_, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple(if matches!(self, Self::Page(..)) { "Page" } else { "Copied" }).field(&self.len()).finish()
    }
}

impl<P: PinnedPage> Deref for Lent<'_, P> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Page(page, range) => &page[range.clone()],
            Self::Copied(bytes) => bytes,
        }
    }
}

impl<S: PageSource> StreamReader<S> {
    pub fn open(source: S, extents: Vec<Extent>, id: PageId) -> Result<Self, SiftError> {
        let map = ExtentMap::new(extents, id.generation, source.first_block())
            .map_err(|found| source.refuse(None, id, found))?;
        Ok(Self { source, id, map, pins: Vec::with_capacity(MAX_PINS), ahead: ReadAhead::default() })
    }

    pub const fn extents(&self) -> &ExtentMap {
        &self.map
    }

    /// Lends the bytes in place when they lie on one page, else copies them into `scratch`.
    pub fn lend<'a>(
        &'a mut self,
        off: u64,
        len: usize,
        scratch: &'a mut Vec<u8>,
    ) -> Result<Lent<'a, S::Page>, SiftError> {
        self.check_end(off, len)?;
        let (page, at) = locate(off);
        if len == 0 || at + len > SIFT_PAGE_PAYLOAD {
            scratch.clear();
            scratch.resize(len, 0);
            self.read(off, scratch)?;
            return Ok(Lent::Copied(scratch));
        }
        self.pin(page)?;
        let (block, pinned) = &self.pins[0];
        let bytes = pinned.read()?;
        let checked = self.used(*block, &bytes, at + len).map(|_| ());
        match checked {
            Ok(()) => {
                let first = usize::from(sift_host::SIFT_PAGE_DATA_OFFSET) + at;
                Ok(Lent::Page(bytes, first..first + len))
            }
            Err(found) => {
                drop(bytes);
                Err(self.refuse(*block, found))
            }
        }
    }

    /// Brings the pages of a range into the cache.
    pub fn prefetch(&self, range: Range<u64>) -> Result<(), SiftError> {
        prefetch_ranges(&self.source, &[(self, range)]).map(|_| ())
    }

    fn blocks(&self, range: &Range<u64>) -> impl Iterator<Item = BlockNo> + '_ {
        let end = range.end.min(self.len());
        let pages = if range.start < end { locate(range.start).0..locate(end - 1).0 + 1 } else { 0..0 };
        pages.map(|page| self.map.block(page))
    }

    fn check_end(&self, off: u64, len: usize) -> Result<(), SiftError> {
        if sift_abi::bytes::range_within(off, len as u64, self.len()) {
            return Ok(());
        }
        let found = SiftError::corrupt_index(format!(
            "Read of {len} bytes at offset {off} is past the end of segment {}.",
            self.id.generation
        ));
        Err(self.source.refuse(None, self.id, found))
    }

    fn used<'p>(&self, block: BlockNo, page: &'p crate::PageBytes, end: usize) -> Result<&'p [u8], SiftError> {
        let used = payload(block, page, self.id)?;
        used.get(..end).ok_or_else(|| {
            SiftError::corrupt_index(format!(
                "Read past the {} written bytes of block {} (segment {}).",
                used.len(),
                block.as_u32(),
                self.id.generation
            ))
        })
    }

    fn refuse(&self, block: BlockNo, found: SiftError) -> SiftError {
        self.source.refuse(Some(PageAt { fork: Fork::Main, block }), self.id, found)
    }

    /// Moves the pin of `page` to the front.
    fn pin(&mut self, page: u32) -> Result<(), SiftError> {
        let block = self.map.block(page);
        if let Some(i) = self.pins.iter().position(|(pinned, _)| *pinned == block) {
            self.pins[..=i].rotate_right(1);
            return Ok(());
        }
        let pinned = self.fetch(page, block)?;
        self.pins.truncate(MAX_PINS - 1);
        self.pins.insert(0, (block, pinned));
        Ok(())
    }

    fn fetch(&mut self, page: u32, block: BlockNo) -> Result<S::Page, SiftError> {
        let before = self.source.misses();
        let window = self.ahead.window(page, self.map.pages(), self.source.read_ahead_limit());
        if let Some(pages) = &window {
            let blocks: Vec<BlockNo> = pages.clone().map(|page| self.map.block(page)).collect();
            self.source.prefetch(Fork::Main, &blocks)?;
        }
        let pinned = self.source.pin(PageAt { fork: Fork::Main, block })?;
        if self.source.misses() != before {
            self.ahead.missed(page, window);
        }
        Ok(pinned)
    }

    fn copy_from_page(&mut self, page: u32, at: usize, dst: &mut [u8]) -> Result<(), SiftError> {
        self.pin(page)?;
        let (block, pinned) = &self.pins[0];
        let copied = {
            let bytes = pinned.read()?;
            self.used(*block, &bytes, at + dst.len()).map(|used| dst.copy_from_slice(&used[at..]))
        };
        copied.map_err(|found| self.refuse(*block, found))
    }

    fn copy_run(&mut self, pages: Range<u32>, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut rest = dst.chunks_mut(SIFT_PAGE_PAYLOAD);
        let mut refused = None;
        let mut blocks = pages.clone().map(|page| self.map.block(page));
        let copied = self.source.visit(Fork::Main, &mut blocks, &mut |block, page| {
            let out = rest.next().unwrap_or_default();
            self.used(block, page, out.len()).map(|used| out.copy_from_slice(used)).inspect_err(|_| {
                refused = Some(block);
            })
        });
        copied.map_err(|found| match refused {
            Some(block) => self.refuse(block, found),
            None => found,
        })?;
        self.ahead.missed(pages.end - 1, None);
        Ok(())
    }
}

impl<S: PageSource> ByteSource for StreamReader<S> {
    fn len(&self) -> u64 {
        u64::from(self.map.pages()) * SIFT_PAGE_PAYLOAD as u64
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.check_end(off, dst.len())?;
        if dst.is_empty() {
            return Ok(());
        }
        let (page, at) = locate(off);
        let (first, rest) = dst.split_at_mut(dst.len().min(SIFT_PAGE_PAYLOAD - at));
        let before = self.source.misses();
        self.copy_from_page(page, at, first)?;
        let pages = page + 1..page + 1 + rest.len().div_ceil(SIFT_PAGE_PAYLOAD) as u32;
        if pages.len() > RUN_PAGES as usize || (!pages.is_empty() && self.source.misses() != before) {
            return self.copy_run(pages, rest);
        }
        pages.zip(rest.chunks_mut(SIFT_PAGE_PAYLOAD)).try_for_each(|(page, out)| self.copy_from_page(page, 0, out))
    }

    fn release(&mut self) {
        self.pins.clear();
        self.ahead = ReadAhead::default();
    }

    fn prefetch_group(ranges: &[(&Self, Range<u64>)]) -> Result<(), SiftError> {
        let Some((first, _)) = ranges.first() else {
            return Ok(());
        };
        prefetch_ranges(&first.source, ranges).map(drop)
    }
}

fn locate(off: u64) -> (u32, usize) {
    let payload = SIFT_PAGE_PAYLOAD as u64;
    ((off / payload) as u32, (off % payload) as usize)
}

/// Brings byte ranges of several streams of one relation into the cache, in block order.
/// Returns how many pages came from disk.
pub fn prefetch_ranges<S: PageSource>(source: &S, ranges: &[(&StreamReader<S>, Range<u64>)]) -> Result<u64, SiftError> {
    let before = source.misses();
    let mut wanted = ranges.iter().flat_map(|(reader, range)| reader.blocks(range)).peekable();
    while wanted.peek().is_some() {
        let mut blocks: Vec<BlockNo> = wanted.by_ref().take(PREFETCH_BLOCKS).collect();
        blocks.sort_unstable();
        blocks.dedup();
        source.prefetch(Fork::Main, &blocks)?;
    }
    Ok(source.misses() - before)
}
