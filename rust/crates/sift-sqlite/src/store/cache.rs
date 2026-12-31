use core::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use sift_host::{BlockNo, SiftError};
use sift_page::{Fork, PageAt, PageBytes, PageId, PageSource, PinnedPage};

use super::damaged;

const PAGE: usize = size_of::<PageBytes>();

/// The rows that hold the pages of a table, by number.
pub trait ChunkRows {
    /// Copies a row to the start of `dst` and says how long it is, `None` when there is no such row.
    fn read(&mut self, row: i64, dst: &mut [u8]) -> Result<Option<usize>, SiftError>;

    fn table(&self) -> &str;

    /// Lets go of what keeps the rows open. They can still be read.
    fn release(&mut self) {}
}

/// The pages that are read and written together: a row, or as many as make a page when rows are smaller.
type Unit = Arc<[PageBytes]>;

#[derive(Debug)]
struct Slot {
    unit: Option<u32>,
    pages: Unit,
    used: bool,
}

/// Units by number. One goes when it was not used since the last look at it and nobody holds a page of it.
#[derive(Debug, Default)]
struct Cache {
    slots: Vec<Slot>,
    by_unit: HashMap<u32, usize>,
    hand: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheStats {
    pub bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// The pages of a table, through a cache of a bounded size.
#[derive(Debug)]
pub struct PageStore<R> {
    rows: RefCell<R>,
    row_bytes: usize,
    capacity: usize,
    blocks: Cell<u32>,
    cache: RefCell<Cache>,
}

impl<R: ChunkRows> PageStore<R> {
    /// `row_bytes` is a power of two. The cache holds `budget` bytes, one unit at least.
    pub fn new(rows: R, row_bytes: usize, budget: usize) -> Self {
        let capacity = (budget / row_bytes.max(PAGE)).max(1);
        Self { rows: RefCell::new(rows), row_bytes, capacity, blocks: Cell::new(0), cache: RefCell::default() }
    }

    /// Says how many blocks the table has now.
    pub fn set_blocks(&self, blocks: u32) {
        self.blocks.set(blocks);
    }

    /// Lets go of the rows and keeps the pages.
    pub fn release(&self) {
        self.rows.borrow_mut().release();
    }

    /// Forgets all pages, because the rows were changed elsewhere. Pages that are held keep their content.
    pub fn clear(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.slots.clear();
        cache.by_unit.clear();
        cache.hand = 0;
    }

    pub fn stats(&self) -> CacheStats {
        let cache = self.cache.borrow();
        let bytes = cache.by_unit.len() * self.row_bytes.max(PAGE);
        CacheStats { bytes, hits: cache.hits, misses: cache.misses, evictions: cache.evictions }
    }

    const fn pages_per_unit(&self) -> usize {
        if self.row_bytes > PAGE { self.row_bytes / PAGE } else { 1 }
    }

    fn unit(&self, unit: u32) -> Result<Unit, SiftError> {
        let cache = &mut *self.cache.borrow_mut();
        if let Some(&slot) = cache.by_unit.get(&unit) {
            cache.hits += 1;
            cache.slots[slot].used = true;
            return Ok(Arc::clone(&cache.slots[slot].pages));
        }
        cache.misses += 1;
        let slot = cache.free_slot(self.capacity, self.pages_per_unit());
        let pages = Arc::get_mut(&mut cache.slots[slot].pages);
        let pages = pages.ok_or_else(|| SiftError::invariant("a page in use was chosen to be replaced"))?;
        self.load(unit, pages.as_flattened_mut())?;
        cache.slots[slot].unit = Some(unit);
        cache.slots[slot].used = true;
        cache.by_unit.insert(unit, slot);
        Ok(Arc::clone(&cache.slots[slot].pages))
    }

    /// The last unit of a segment may lack rows at its end; they read as zeros.
    fn load(&self, unit: u32, dst: &mut [u8]) -> Result<(), SiftError> {
        let mut rows = self.rows.borrow_mut();
        let first = i64::from(unit) * (dst.len() / self.row_bytes) as i64;
        let mut filled = 0;
        for (row, chunk) in (first..).zip(dst.chunks_exact_mut(self.row_bytes)) {
            match rows.read(row, chunk)? {
                Some(len) => filled = (row - first) as usize * self.row_bytes + len,
                None if row == first => {
                    let missing = format!("sift: chunk {unit} of \"{}\" is missing", rows.table());
                    return Err(SiftError::corrupt_index(missing));
                }
                None => break,
            }
        }
        dst[filled..].fill(0);
        Ok(())
    }
}

impl Cache {
    /// A slot nobody reads from. A new one while there is room, or when every page is held.
    fn free_slot(&mut self, capacity: usize, pages: usize) -> usize {
        if self.slots.len() >= capacity
            && let Some(slot) = self.evict()
        {
            return slot;
        }
        self.slots.push(Slot { unit: None, pages: vec![[0; PAGE]; pages].into(), used: false });
        self.slots.len() - 1
    }

    fn evict(&mut self) -> Option<usize> {
        for _ in 0..2 * self.slots.len() {
            let at = self.hand;
            self.hand = (self.hand + 1) % self.slots.len();
            let slot = &mut self.slots[at];
            if Arc::strong_count(&slot.pages) > 1 || core::mem::take(&mut slot.used) {
                continue;
            }
            if let Some(unit) = slot.unit.take() {
                self.by_unit.remove(&unit);
                self.evictions += 1;
            }
            return Some(at);
        }
        None
    }
}

/// A page of the cache. It stays as it is while this lives.
#[derive(Clone, Debug)]
pub struct CachedPage {
    unit: Unit,
    page: usize,
}

impl PinnedPage for CachedPage {
    type Bytes<'p> = &'p PageBytes;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        Ok(&self.unit[self.page])
    }
}

impl<R: ChunkRows> PageSource for PageStore<R> {
    type Page = CachedPage;

    fn blocks(&self, _: Fork) -> Result<u32, SiftError> {
        Ok(self.blocks.get())
    }

    fn pin(&self, at: PageAt) -> Result<CachedPage, SiftError> {
        let (block, pages) = (at.block.as_u32() as usize, self.pages_per_unit());
        Ok(CachedPage { unit: self.unit((block / pages) as u32)?, page: block % pages })
    }

    fn prefetch(&self, _: Fork, _: &[BlockNo]) -> Result<(), SiftError> {
        Ok(())
    }

    fn misses(&self) -> u64 {
        self.cache.borrow().misses
    }

    fn refuse(&self, at: Option<PageAt>, expected: PageId, found: SiftError) -> SiftError {
        damaged(self.rows.borrow().table(), at, expected, &found)
    }
}
