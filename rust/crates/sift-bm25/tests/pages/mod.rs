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

pub const KEY_SHIFT: u32 = 16 + sift_bm25::SIFT_SB_SHIFT;

pub struct Dead(pub BTreeSet<u64>);

impl Dead {
    fn of(&self, sb: u32) -> impl Iterator<Item = &u64> {
        self.0.range(u64::from(sb) << KEY_SHIFT..u64::from(sb + 1) << KEY_SHIFT)
    }
}

impl Liveness for Dead {
    fn is_clean(&mut self, sb: u32) -> Result<bool, SiftError> {
        Ok(self.of(sb).next().is_none())
    }

    fn retain(&mut self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError> {
        for (page, row) in pages_of(*pages).zip(rows) {
            for key in self.of(sb).filter(|&&key| (key >> 16) as usize % (1 << sift_bm25::SIFT_SB_SHIFT) == page) {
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

use sift_bm25::segment::attributes::AttributeState;
pub struct Work {
    pub budget: usize,
    pub checks: Cell<u64>,
    pub stop_after: u64,
    pub unreadable: bool,
}

impl Work {
    pub fn new(budget: usize) -> Self {
        Self { budget, checks: Cell::new(0), stop_after: u64::MAX, unreadable: false }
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

    fn read_attributes(
        &self,
        block: u32,
        offsets: &[u16],
        values: &mut [i64],
        states: &mut [AttributeState],
    ) -> Result<(), SiftError> {
        for (at, (value, state)) in values.iter_mut().zip(states).enumerate() {
            let key = u64::from(block) << 16 | u64::from(offsets[at % offsets.len()]);
            if key % UNREADABLE != 0 || !self.unreadable {
                (*value, *state) = stored_value(key, at / offsets.len());
            }
        }
        Ok(())
    }
}

/// One row in so many cannot be read.
pub const UNREADABLE: u64 = 97;

/// Column 0 has small numbers and nulls, column 1 is no integer, column 2 has numbers of any size from the second half on.
pub fn stored_value(key: u64, column: usize) -> (i64, AttributeState) {
    let far = key >> 16 > 800;
    match column {
        0 if key % 7 == 0 => (0, AttributeState::Null),
        0 => (key as i64 % 1000 - 500, AttributeState::Value),
        1 => (0, AttributeState::Unknown),
        _ if far => (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) as i64, AttributeState::Value),
        _ => (0, AttributeState::Null),
    }
}
