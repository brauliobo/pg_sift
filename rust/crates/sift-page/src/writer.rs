use core::fmt;
use core::ops::Range;
use std::vec;

use sift_host::{BlockNo, SIFT_PAGE_DATA_OFFSET, SiftError};

use crate::layout::{PageId, init_page, set_used};
use crate::reader::ByteSource;
use crate::sink::PageSink;
use crate::{Extent, SIFT_PAGE_PAYLOAD};

const COPY_BYTES: usize = 64 * 1024;
const MAX_ALIGN: usize = 64;
const RUN_MIN: u32 = 16;
const RUN_MAX: u32 = 1024;
const RUN_BIG: u32 = 8192;
const EXTENT_TARGET: u64 = 256;
const DATA: usize = SIFT_PAGE_DATA_OFFSET as usize;

/// Bytes appended one after the other.
pub trait ByteSink {
    /// Bytes written so far.
    fn tell(&self) -> u64;

    fn write(&mut self, data: &[u8]) -> Result<(), SiftError>;

    /// Appends zeros until the next byte is aligned on its page.
    fn align(&mut self, align: usize) -> Result<(), SiftError> {
        if !align.is_power_of_two() || align > MAX_ALIGN {
            return Err(SiftError::invariant(format!("sift: invalid stream alignment {align}")));
        }
        loop {
            let used = (self.tell() % SIFT_PAGE_PAYLOAD as u64) as usize;
            let pad = (DATA + used).next_multiple_of(align) - (DATA + used);
            let room = SIFT_PAGE_PAYLOAD - used;
            self.write(&[0; MAX_ALIGN][..pad.min(room)])?;
            if pad < room {
                return Ok(());
            }
        }
    }

    /// Appends everything `from` holds.
    fn append(&mut self, from: &mut dyn ByteSource) -> Result<(), SiftError> {
        let len = from.len();
        let mut chunk = vec![0; len.min(COPY_BYTES as u64) as usize];
        for off in (0..len).step_by(COPY_BYTES) {
            let part = &mut chunk[..(len - off).min(COPY_BYTES as u64) as usize];
            from.read(off, part)?;
            self.write(part)?;
        }
        Ok(())
    }
}

impl ByteSink for Vec<u8> {
    fn tell(&self) -> u64 {
        self.len() as u64
    }

    fn write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.extend_from_slice(data);
        Ok(())
    }
}

/// Writes a run of bytes as pages and returns the extents they took.
pub struct StreamWriter<K: PageSink> {
    sink: K,
    id: PageId,
    page: Option<(BlockNo, K::Page)>,
    used: usize,
    written: u64,
    free: Range<u32>,
    reserved_runs: Option<vec::IntoIter<Extent>>,
    grow: u32,
    reserved: u64,
    extents: Vec<Extent>,
}

impl<K: PageSink> fmt::Debug for StreamWriter<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamWriter")
            .field("id", &self.id)
            .field("written", &self.written)
            .field("extents", &self.extents.len())
            .finish_non_exhaustive()
    }
}

impl<K: PageSink> StreamWriter<K> {
    pub const fn new(sink: K, id: PageId) -> Self {
        Self {
            sink,
            id,
            page: None,
            used: 0,
            written: 0,
            free: 0..0,
            reserved_runs: None,
            grow: RUN_MIN,
            reserved: 0,
            extents: Vec::new(),
        }
    }

    /// Fills runs that are reserved already. Each run stays an extent of its own.
    pub fn over(sink: K, id: PageId, runs: Vec<Extent>) -> Self {
        Self { reserved_runs: Some(runs.into_iter()), ..Self::new(sink, id) }
    }

    /// Writes the last page and returns the blocks that were reserved but not used.
    pub fn finish(self) -> Result<Vec<Extent>, SiftError> {
        self.finish_into_sink().map(|(extents, _)| extents)
    }

    /// Like `finish`. The sink comes back for the pages that follow the stream.
    pub fn finish_into_sink(mut self) -> Result<(Vec<Extent>, K), SiftError> {
        self.end_page()?;
        self.sink.flush()?;
        if !self.free.is_empty() {
            self.sink.give_back(Extent { start: self.free.start, nblocks: self.free.len() as u32 })?;
        }
        Ok((self.extents, self.sink))
    }

    fn end_page(&mut self) -> Result<(), SiftError> {
        let Some((block, mut page)) = self.page.take() else {
            return Ok(());
        };
        set_used(&mut page, self.used)?;
        self.sink.write(block, page)
    }

    fn start_page(&mut self) -> Result<(), SiftError> {
        if self.free.is_empty() {
            self.next_run()?;
        }
        let mut page = self.sink.new_page()?;
        init_page(&mut page, self.id);
        let block = self.free.start;
        self.free.start += 1;
        match self.extents.last_mut() {
            Some(last) if last.start + last.nblocks == block => last.nblocks += 1,
            _ => self.extents.push(Extent { start: block, nblocks: 1 }),
        }
        self.page = Some((BlockNo::new(block), page));
        self.used = 0;
        Ok(())
    }

    fn next_run(&mut self) -> Result<(), SiftError> {
        let Some(runs) = &mut self.reserved_runs else {
            return self.reserve();
        };
        let run = runs.next().ok_or_else(|| SiftError::invariant("a stream outgrew its reserved blocks"))?;
        self.free = run.start..run.start + run.nblocks;
        self.extents.push(Extent { start: run.start, nblocks: 0 });
        Ok(())
    }

    fn reserve(&mut self) -> Result<(), SiftError> {
        let min = self.run_min();
        let run = self.sink.reserve(self.run_want(min), min)?;
        if run.nblocks == 0 {
            return Err(SiftError::invariant("a page sink reserved no blocks"));
        }
        self.free = run.start..run.start + run.nblocks;
        self.reserved += u64::from(run.nblocks);
        self.grow = (self.grow * 2).min(self.run_cap());
        Ok(())
    }

    fn run_min(&self) -> u32 {
        match self.sink.expected_blocks() {
            None => RUN_MIN.max(self.grow / 4),
            Some(expect) if expect < u64::from(RUN_MIN) => expect.saturating_sub(self.reserved).max(1) as u32,
            Some(expect) => RUN_MIN.max(self.grow.min((expect / EXTENT_TARGET) as u32)),
        }
    }

    fn run_want(&self, min: u32) -> u32 {
        let Some(expect) = self.sink.expected_blocks() else {
            return self.grow;
        };
        let left = (expect + expect / 16 + u64::from(RUN_MIN)).saturating_sub(self.reserved);
        min.max(self.grow.min(left.min(u64::from(u32::MAX)) as u32))
    }

    fn run_cap(&self) -> u32 {
        let share = (self.written / SIFT_PAGE_PAYLOAD as u64 / 16).min(u64::from(RUN_BIG)) as u32;
        if self.sink.expected_blocks().is_none() && !self.sink.is_bulk() {
            RUN_MIN.max(share)
        } else {
            RUN_MAX.max(share)
        }
    }
}

impl<K: PageSink> ByteSink for StreamWriter<K> {
    fn tell(&self) -> u64 {
        self.written
    }

    fn write(&mut self, mut data: &[u8]) -> Result<(), SiftError> {
        while !data.is_empty() {
            if self.page.is_none() || self.used == SIFT_PAGE_PAYLOAD {
                self.end_page()?;
                self.start_page()?;
            }
            let Some((_, page)) = &mut self.page else {
                return Err(SiftError::invariant("a stream writer has no open page"));
            };
            let (now, later) = data.split_at(data.len().min(SIFT_PAGE_PAYLOAD - self.used));
            page[DATA + self.used..][..now.len()].copy_from_slice(now);
            self.used += now.len();
            self.written += now.len() as u64;
            data = later;
        }
        Ok(())
    }
}
