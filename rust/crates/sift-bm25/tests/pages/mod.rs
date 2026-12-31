//! Segments in memory, for the tests that write and read whole segments.
use core::cell::Cell;
use std::collections::BTreeSet;

use sift_bm25::read::Liveness;
use sift_bm25::segment::masks::{OffsetMask, PageMask, pages_of};
use sift_bm25::write::Workspace;
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, Fork, PageAt, PageBytes, PageSink, PageSource, PinnedPage};

const PAGE: usize = 8192;

/// The first page belongs to no segment.
#[derive(Debug)]
pub struct Pages(pub Vec<Box<PageBytes>>);

impl Default for Pages {
    fn default() -> Self {
        Self(vec![Box::new([0; PAGE])])
    }
}

impl PageSink for Pages {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, _min: u32) -> Result<Extent, SiftError> {
        let start = self.0.len() as u32;
        self.0.resize_with((start + want) as usize, || Box::new([0; PAGE]));
        Ok(Extent { start, nblocks: want })
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.0.truncate(unused.start as usize);
        Ok(())
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(Box::new([0xEE; PAGE]))
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.0[block.as_u32() as usize] = page;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

#[derive(Debug)]
pub struct Page<'p>(&'p PageBytes);

impl PinnedPage for Page<'_> {
    type Bytes<'b>
        = &'b PageBytes
    where
        Self: 'b;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        Ok(self.0)
    }
}

impl<'p> PageSource for &'p Pages {
    type Page = Page<'p>;

    fn blocks(&self, _fork: Fork) -> Result<u32, SiftError> {
        Ok(self.0.len() as u32)
    }

    fn first_block(&self) -> u32 {
        1
    }

    fn pin(&self, at: PageAt) -> Result<Page<'p>, SiftError> {
        Ok(Page(&self.0[at.block.as_u32() as usize]))
    }

    fn prefetch(&self, _fork: Fork, _blocks: &[BlockNo]) -> Result<(), SiftError> {
        Ok(())
    }

    fn misses(&self) -> u64 {
        0
    }
}

pub struct Dead(pub BTreeSet<u64>);

impl Dead {
    fn of(&self, sb: u32) -> impl Iterator<Item = &u64> {
        self.0.range(u64::from(sb) << 24..u64::from(sb + 1) << 24)
    }
}

impl Liveness for Dead {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.of(sb).next().is_none())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        for (page, row) in pages_of(*pages).zip(rows) {
            for key in self.of(sb).filter(|&&key| (key >> 16) as usize % 256 == page) {
                let at = (key & 0xffff) as usize - 1;
                row[at / 64] &= !(1 << (at % 64));
            }
        }
        Ok(())
    }

    fn dead_docs(&mut self) -> Result<u64, SiftError> {
        Ok(self.0.len() as u64)
    }
}

pub struct Work {
    pub budget: usize,
    pub checks: Cell<u64>,
    pub stop_after: u64,
}

impl Work {
    pub fn new(budget: usize) -> Self {
        Self { budget, checks: Cell::new(0), stop_after: u64::MAX }
    }
}

impl Workspace for Work {
    type Spool = Vec<u8>;

    fn budget(&self) -> usize {
        self.budget
    }

    fn spool(&self, _memory: usize) -> Result<Vec<u8>, SiftError> {
        Ok(Vec::new())
    }

    fn check(&self) -> Result<(), SiftError> {
        self.checks.set(self.checks.get() + 1);
        if self.checks.get() > self.stop_after { Err(SiftError::invalid("stopped")) } else { Ok(()) }
    }
}
