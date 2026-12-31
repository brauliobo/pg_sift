//! Where the pages of a new segment go, and the temporary files of a build.
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_abi::bytes::put_u16_at;
use sift_bm25::write::{Spool, SpoolMark, Workspace};
use sift_host::{BlockNo, SiftError};
use sift_page::{ByteSink, ByteSource, Extent, PageBytes, PageSink};

use crate::files::{self, failed};

const PAGE: usize = size_of::<PageBytes>();
/// A block number is the slot of the segment, then the block in its file.
const SLOT_SHIFT: u32 = 19;
/// The first page of a file is empty.
const FIRST_BLOCK: u32 = 1;
const PAGE_SIZE_AT: usize = 18;
const WRITE_BUFFER: usize = 64 << 10;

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
        Ok(Self { slot, next: FIRST_BLOCK, place: Place::File { file, path } })
    }

    pub const fn in_memory(slot: u32) -> Self {
        Self { slot, next: FIRST_BLOCK, place: Place::Memory(Vec::new()) }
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
        self.next = start.checked_add(want).filter(|&end| end <= 1 << SLOT_SHIFT).ok_or_else(|| {
            SiftError::limit("sift: a segment is larger than 4 GB", "Load the rows in smaller drains.")
        })?;
        Ok(Extent { start: self.slot << SLOT_SHIFT | start, nblocks: want })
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
        let at = (block.as_u32() & ((1 << SLOT_SHIFT) - 1)) as usize * PAGE;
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
        Ok(TemporaryFile { memory: Vec::new(), limit: memory.max(WRITE_BUFFER), file: None, written: 0 })
    }

    fn check(&self) -> Result<(), SiftError> {
        Ok(())
    }
}

/// Bytes in memory, and from `limit` bytes on in a file without a name.
#[derive(Debug)]
pub struct TemporaryFile {
    memory: Vec<u8>,
    limit: usize,
    file: Option<File>,
    /// The bytes in the file. Those in memory follow them.
    written: u64,
}

fn unnamed_file() -> Result<File, SiftError> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let dir = TEMPORARY_DIR.get().map_or("/tmp", String::as_str);
    let path = format!("{dir}/.sift-{}-{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed));
    let file =
        OpenOptions::new().read(true).write(true).create_new(true).open(&path).map_err(failed("create", &path))?;
    files::remove(&path);
    Ok(file)
}

impl ByteSink for TemporaryFile {
    fn tell(&self) -> u64 {
        self.written + self.memory.len() as u64
    }

    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.memory.extend_from_slice(data);
        if self.memory.len() < self.limit {
            return Ok(());
        }
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(unnamed_file()?),
        };
        file.write_all_at(&self.memory, self.written).map_err(failed("write", "a temporary file"))?;
        self.written += self.memory.len() as u64;
        self.memory.clear();
        Ok(())
    }
}

impl Spool for TemporaryFile {
    type Reader<'s> = TemporaryReader<'s>;

    fn mark(&mut self) -> Result<SpoolMark, SiftError> {
        Ok(SpoolMark(self.tell()))
    }

    fn reader(&self, from: SpoolMark) -> Result<TemporaryReader<'_>, SiftError> {
        Ok(TemporaryReader { of: self, from: from.0 })
    }

    fn reader_memory(&self) -> usize {
        0
    }
}

#[derive(Debug)]
pub struct TemporaryReader<'s> {
    of: &'s TemporaryFile,
    from: u64,
}

impl ByteSource for TemporaryReader<'_> {
    fn len(&self) -> u64 {
        self.of.tell() - self.from
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let at = self.from + off;
        let (in_file, in_memory) = dst.split_at_mut(self.of.written.saturating_sub(at).min(dst.len() as u64) as usize);
        if let Some(file) = self.of.file.as_ref().filter(|_| !in_file.is_empty()) {
            file.read_exact_at(in_file, at).map_err(failed("read", "a temporary file"))?;
        }
        if !in_memory.is_empty() {
            let start = (at + in_file.len() as u64 - self.of.written) as usize;
            let bytes = self.of.memory.get(start..start + in_memory.len());
            in_memory.copy_from_slice(
                bytes.ok_or_else(|| SiftError::invariant("sift: a temporary file is read after its end"))?,
            );
        }
        Ok(())
    }
}
