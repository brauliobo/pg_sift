//! Where the pages of a new segment go, and where those of a stored one come from.
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::OnceLock;

use sift_abi::bytes::put_u16_at;
use sift_bm25::write::{TemporaryFile, Workspace};
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, Fork, PageAt, PageBytes, PageSink, PageSource, PinnedPage};

use crate::files::failed;

const PAGE: usize = size_of::<PageBytes>();
/// The blocks of a slot, 4 GB. The first block of a segment is its slot times this.
const SLOT_BLOCKS: u32 = ((4 << 30) / PAGE as u64) as u32;
/// The first page of a file is empty.
const FIRST_SEG_BLOCK: u32 = 1;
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
        Ok(Self { slot, next: FIRST_SEG_BLOCK, place: Place::File { file, path } })
    }

    pub const fn in_memory(slot: u32) -> Self {
        Self { slot, next: FIRST_SEG_BLOCK, place: Place::Memory(Vec::new()) }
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
        FIRST_BLOCK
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
