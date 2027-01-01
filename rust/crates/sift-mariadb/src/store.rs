//! Where the pages of a new segment go, and where those of a stored one come from.
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use sift_abi::bytes::put_u16_at;
pub use sift_abi::engine::CSiftSegEntry as SegmentEntry;
use sift_bm25::read::{DocCache, SegmentMeta};
use sift_bm25::write::{TemporaryFile, Workspace};
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, Fork, PageAt, PageBytes, PageSink, PageSource, PinnedPage};

use crate::files::failed;
use crate::server::MappedFile;

pub const PAGE: usize = size_of::<PageBytes>();
/// The blocks of a slot, 4 GB. The first block of a segment is its slot times this.
const SLOT_BLOCKS: u32 = ((4 << 30) / PAGE as u64) as u32;
/// The first page of a file is empty.
const EMPTY_PAGES: u32 = 1;
const PAGE_SIZE_AT: usize = 18;

pub static TEMPORARY_DIR: OnceLock<String> = OnceLock::new();

/// The pages of a new segment, in a file or in memory.
#[derive(Debug)]
pub struct SegmentPages {
    slot: u32,
    next: u32,
    place: Place,
}

#[derive(Debug)]
enum Place {
    File { file: File, path: String },
    Memory(Vec<u8>),
}

impl SegmentPages {
    pub fn in_file(path: String, slot: u32) -> Result<Self, SiftError> {
        let file = File::create(&path).map_err(failed("create", &path))?;
        Ok(Self { slot, next: EMPTY_PAGES, place: Place::File { file, path } })
    }

    pub const fn in_memory(slot: u32) -> Self {
        Self { slot, next: EMPTY_PAGES, place: Place::Memory(Vec::new()) }
    }

    /// Brings a file to the disk. Returns the pages in memory, which are none for a file.
    pub fn finish(self) -> Result<Vec<u8>, SiftError> {
        let len = self.next as usize * PAGE;
        match self.place {
            Place::File { file, path } => {
                file.set_len(len as u64).and_then(|()| file.sync_all()).map_err(failed("sync", &path))?;
                Ok(Vec::new())
            }
            Place::Memory(mut pages) => {
                pages.resize(len, 0);
                Ok(pages)
            }
        }
    }
}

impl PageSink for SegmentPages {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, _min: u32) -> Result<Extent, SiftError> {
        let start = self.next;
        self.next = start.checked_add(want).filter(|&end| end <= SLOT_BLOCKS).ok_or_else(|| {
            SiftError::limit("sift: a segment is larger than 4 GB", "Load the rows in smaller drains.")
        })?;
        Ok(Extent { start: self.slot * SLOT_BLOCKS + start, nblocks: want })
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.next -= unused.nblocks;
        Ok(())
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(Box::new([0; PAGE]))
    }

    fn write(&mut self, block: BlockNo, mut page: Self::Page) -> Result<(), SiftError> {
        // these files hold the size of a page without the version of its layout
        put_u16_at(&mut page[..], PAGE_SIZE_AT, PAGE as u16);
        let at = (block.as_u32() % SLOT_BLOCKS) as usize * PAGE;
        match &mut self.place {
            Place::File { file, path } => file.write_all_at(&page[..], at as u64).map_err(failed("write", path)),
            Place::Memory(pages) => {
                pages.resize(pages.len().max(at + PAGE), 0);
                pages[at..at + PAGE].copy_from_slice(&page[..]);
                Ok(())
            }
        }
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

/// The pages of a segment in memory.
#[derive(Copy, Clone, Debug)]
pub struct Pages<'m>(pub &'m [u8]);

#[derive(Debug)]
enum Backing {
    File(MappedFile),
    Memory(Vec<u8>),
}

impl Backing {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::File(file) => file.as_slice(),
            Self::Memory(bytes) => bytes,
        }
    }
}

/// Budget for cached decoded document lengths per mapped segment (4 MiB).
const DOC_CACHE_BUDGET: usize = 4 << 20;

/// A segment in memory: a mapped immutable file, or the live segment.
#[derive(Debug)]
pub struct Mapped {
    entry: SegmentEntry,
    slot: u32,
    backing: Backing,
    meta: OnceLock<SegmentMeta>,
    doc_cache: Arc<DocCache>,
}

impl Mapped {
    pub fn open(path: &str, entry: SegmentEntry, slot: u32) -> Result<Self, SiftError> {
        let max_bytes = SLOT_BLOCKS as usize * PAGE;
        let file = MappedFile::open(path, PAGE, max_bytes)?;
        Ok(Self {
            entry,
            slot,
            backing: Backing::File(file),
            meta: OnceLock::new(),
            doc_cache: Arc::new(DocCache::new(DOC_CACHE_BUDGET)),
        })
    }

    pub fn of_memory(pages: &[u8], entry: SegmentEntry, slot: u32) -> Result<Self, SiftError> {
        let max_bytes = SLOT_BLOCKS as usize * PAGE;
        if !(PAGE..=max_bytes).contains(&pages.len()) {
            return Err(crate::server::map_failed());
        }
        Ok(Self {
            entry,
            slot,
            backing: Backing::Memory(pages.to_vec()),
            meta: OnceLock::new(),
            doc_cache: Arc::new(DocCache::new(DOC_CACHE_BUDGET)),
        })
    }

    pub fn doc_cache(&self) -> Arc<DocCache> {
        Arc::clone(&self.doc_cache)
    }

    pub fn pages(&self) -> Pages<'_> {
        let raw = self.backing.as_slice();
        let aligned = (raw.len() / PAGE) * PAGE;
        Pages(&raw[..aligned])
    }

    /// The header and the directory of the segment, read and checked at the first call.
    pub fn meta(&self) -> Result<&SegmentMeta, SiftError> {
        if let Some(meta) = self.meta.get() {
            return Ok(meta);
        }
        let read = SegmentMeta::open(self.pages(), self.entry())?;
        Ok(self.meta.get_or_init(|| read))
    }

    pub const fn entry(&self) -> &SegmentEntry {
        &self.entry
    }

    pub const fn slot(&self) -> u32 {
        self.slot
    }

    pub fn bytes(&self) -> i64 {
        ((self.backing.as_slice().len() / PAGE) * PAGE) as i64
    }
}

#[derive(Debug)]
pub struct Page<'m>(&'m PageBytes);

impl PinnedPage for Page<'_> {
    type Bytes<'p>
        = &'p PageBytes
    where
        Self: 'p;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        Ok(self.0)
    }
}

impl<'m> PageSource for Pages<'m> {
    type Page = Page<'m>;

    fn blocks(&self, _fork: Fork) -> Result<u32, SiftError> {
        Ok((self.0.len() / PAGE) as u32)
    }

    fn first_block(&self) -> u32 {
        EMPTY_PAGES
    }

    fn pin(&self, at: PageAt) -> Result<Page<'m>, SiftError> {
        let block = at.block.as_u32() % SLOT_BLOCKS;
        let page = self.0.get(block as usize * PAGE..).and_then(<[u8]>::first_chunk);
        page.map(Page).ok_or_else(|| SiftError::corrupt_index(format!("The segment has no page {block}.")))
    }

    fn prefetch(&self, _fork: Fork, _blocks: &[BlockNo]) -> Result<(), SiftError> {
        Ok(())
    }

    fn misses(&self) -> u64 {
        0
    }
}

/// The pages of a stored segment, read from its file.
#[derive(Debug)]
pub struct SegmentFile {
    file: File,
    path: String,
}

/// A page read into memory of its own.
#[derive(Debug)]
pub struct FilePage(Box<PageBytes>);

impl SegmentFile {
    pub fn open(path: &str) -> Result<Self, SiftError> {
        Ok(Self { file: File::open(path).map_err(failed("open", path))?, path: path.to_owned() })
    }
}

impl PinnedPage for FilePage {
    type Bytes<'p> = &'p PageBytes;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        Ok(&self.0)
    }
}

impl PageSource for SegmentFile {
    type Page = FilePage;

    fn blocks(&self, _fork: Fork) -> Result<u32, SiftError> {
        let len = self.file.metadata().map_err(failed("read", &self.path))?.len();
        Ok((len / PAGE as u64) as u32)
    }

    fn first_block(&self) -> u32 {
        EMPTY_PAGES
    }

    fn pin(&self, at: PageAt) -> Result<FilePage, SiftError> {
        let mut page = Box::new([0; PAGE]);
        let offset = u64::from(at.block.as_u32() % SLOT_BLOCKS) * PAGE as u64;
        self.file.read_exact_at(&mut page[..], offset).map_err(failed("read", &self.path))?;
        Ok(FilePage(page))
    }

    fn prefetch(&self, _fork: Fork, _blocks: &[BlockNo]) -> Result<(), SiftError> {
        Ok(())
    }

    fn misses(&self) -> u64 {
        0
    }
}

/// What a build may use.
#[derive(Copy, Clone, Debug)]
pub struct Work {
    pub budget: usize,
}

impl Workspace for Work {
    type Spool = TemporaryFile;

    fn budget(&self) -> usize {
        self.budget
    }

    fn spool(&self, memory: usize) -> Result<TemporaryFile, SiftError> {
        Ok(TemporaryFile::new(Path::new(TEMPORARY_DIR.get().map_or("/tmp", String::as_str)), memory))
    }

    fn check(&self) -> Result<(), SiftError> {
        Ok(())
    }
}
