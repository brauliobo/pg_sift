use crate::dispatch::io::{pg_spool_close, spool_read, spool_rewind, spool_seek, spool_shared, spool_write};
use sift_abi::handles::{SiftSpool, SiftSpoolArena};
use sift_abi::pg::BLCKSZ;
use sift_bm25::write::{Spool, SpoolMark};
use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{SpillFile, SpillPos};

const WRITTEN_AT_ONCE: usize = 8 * BLCKSZ;

#[derive(Debug)]
enum Overflow<'a> {
    Local(SpillFile),
    Shared(PgRef<'a, SiftSpool>),
}

impl<'a> Overflow<'a> {
    fn open(arena: Option<&'a SiftSpoolArena>) -> Result<Self, SiftError> {
        let Some(arena) = arena else { return SpillFile::for_query().map(Self::Local) };
        // SAFETY: the segment merge owns this spool and finishes before the build detaches its arena.
        unsafe {
            let spool = spool_shared(arena.as_ptr().cast())?;
            PgRef::from_raw(spool.cast()).map(Self::Shared).ok_or_else(|| SiftError::invariant("sift: no build spool"))
        }
    }

    fn write(&self, bytes: &[u8]) -> Result<(), SiftError> {
        match self {
            Self::Local(file) => file.write(bytes),
            Self::Shared(spool) => unsafe { spool_write(spool.as_ptr().cast(), bytes.as_ptr().cast(), bytes.len()) },
        }
    }
}
impl Drop for Overflow<'_> {
    fn drop(&mut self) {
        if let Self::Shared(spool) = self {
            unsafe { pg_spool_close(spool.as_ptr().cast()) };
        }
    }
}

/// The leader can use the build arena for whole blocks beyond a spool's local budget.

#[derive(Debug)]
pub(crate) struct SegmentSpill<'a> {
    /// The bytes after those in the file.
    memory: Vec<u8>,
    limit: usize,
    arena: Option<&'a SiftSpoolArena>,
    file: Option<Overflow<'a>>,
    stored: u64,
}

impl<'a> SegmentSpill<'a> {
    pub(super) fn new(memory: usize, arena: Option<&'a SiftSpoolArena>) -> Self {
        Self { memory: Vec::new(), limit: memory.max(WRITTEN_AT_ONCE), arena, file: None, stored: 0 }
    }

    /// Moves the whole blocks to the file.
    fn spill(&mut self) -> Result<(), SiftError> {
        let file = match &mut self.file {
            Some(file) => file,
            none => none.insert(Overflow::open(self.arena)?),
        };
        let bytes = self.memory.len() / BLCKSZ * BLCKSZ;
        file.write(&self.memory[..bytes])?;
        self.stored += bytes as u64;
        self.memory.drain(..bytes);
        Ok(())
    }
}

impl ByteSink for SegmentSpill<'_> {
    fn tell(&self) -> u64 {
        self.stored + self.memory.len() as u64
    }

    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.memory.extend_from_slice(data);
        if self.memory.len() > self.limit { self.spill() } else { Ok(()) }
    }
}

impl Spool for SegmentSpill<'_> {
    type Reader<'s>
        = SpillReader<'s>
    where
        Self: 's;

    fn mark(&mut self) -> Result<SpoolMark, SiftError> {
        Ok(SpoolMark(self.tell()))
    }

    fn reader(&self, from: SpoolMark) -> Result<SpillReader<'_>, SiftError> {
        if let Some(Overflow::Shared(spool)) = &self.file {
            unsafe {
                spool_rewind(spool.as_ptr().cast())?;
            }
        }
        Ok(SpillReader { of: self, from: from.0, block: Vec::new(), held: None })
    }

    fn reader_memory(&self) -> usize {
        if self.file.is_some() { BLCKSZ } else { 0 }
    }
}

#[derive(Debug)]
pub(crate) struct SpillReader<'s> {
    of: &'s SegmentSpill<'s>,
    from: u64,
    block: Vec<u8>,
    held: Option<u64>,
}

impl SpillReader<'_> {
    fn read_file(&mut self, file: &SpillFile, mut at: u64, mut dst: &mut [u8]) -> Result<(), SiftError> {
        while !dst.is_empty() {
            let (block, start) = (at / BLCKSZ as u64, (at % BLCKSZ as u64) as usize);
            let whole = dst.len() - dst.len() % BLCKSZ;
            let len = if start == 0 && whole > 0 { whole } else { dst.len().min(BLCKSZ - start) };
            let (part, rest) = dst.split_at_mut(len);
            if start == 0 && whole > 0 {
                file.seek(SpillPos::after(at))?;
                file.read(part)?;
            } else {
                if self.held != Some(block) {
                    self.held = None;
                    self.block.resize(BLCKSZ, 0);
                    file.seek(SpillPos::after(at - start as u64))?;
                    file.read(&mut self.block)?;
                    self.held = Some(block);
                }
                part.copy_from_slice(&self.block[start..start + len]);
            }
            at += len as u64;
            dst = rest;
        }
        Ok(())
    }
}

impl ByteSource for SpillReader<'_> {
    fn len(&self) -> u64 {
        self.of.tell() - self.from
    }

    fn read(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let (at, in_file) = (self.from + off, self.of.stored);
        if at + dst.len() as u64 > self.of.tell() {
            return Err(SiftError::invariant("sift: temporary bytes are read after their end"));
        }
        let (stored, held) = dst.split_at_mut(in_file.saturating_sub(at).min(dst.len() as u64) as usize);
        if let Some(file) = self.of.file.as_ref().filter(|_| !stored.is_empty()) {
            match file {
                Overflow::Local(file) => self.read_file(file, at, stored)?,
                Overflow::Shared(spool) => unsafe {
                    spool_seek(spool.as_ptr().cast(), at)?;
                    spool_read(spool.as_ptr().cast(), stored.as_mut_ptr().cast(), stored.len())?;
                },
            }
        }
        if !held.is_empty() {
            let start = (at.max(in_file) - in_file) as usize;
            held.copy_from_slice(&self.of.memory[start..start + held.len()]);
        }
        Ok(())
    }
}
