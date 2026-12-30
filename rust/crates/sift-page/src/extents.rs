use core::cell::Cell;
use core::ops::Range;

use sift_host::pg_consts::FIRST_DATA_BLKNO;
use sift_host::{BlockNo, SiftError};

use crate::Extent;

pub const MAX_BLOCK: u32 = u32::MAX - 1;

/// Finds the block of each page of a stream.
#[derive(Clone, Debug)]
pub struct ExtentMap {
    extents: Vec<Extent>,
    first_page: Vec<u32>,
    pages: u32,
    recent: Cell<usize>,
}

impl ExtentMap {
    pub fn new(extents: Vec<Extent>, generation: u64) -> Result<Self, SiftError> {
        let mut first_page = Vec::with_capacity(extents.len());
        let mut pages = 0u64;
        for e in &extents {
            if e.nblocks == 0
                || e.start < FIRST_DATA_BLKNO
                || u64::from(e.start) + u64::from(e.nblocks) > u64::from(MAX_BLOCK)
            {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {generation} has an invalid extent {}+{}.",
                    e.start, e.nblocks
                )));
            }
            first_page.push(pages as u32);
            pages += u64::from(e.nblocks);
            if pages > u64::from(u32::MAX) {
                return Err(SiftError::corrupt_index(format!(
                    "Segment {generation} spans {pages} pages."
                )));
            }
        }
        Ok(Self {
            extents,
            first_page,
            pages: pages as u32,
            recent: Cell::new(0),
        })
    }

    pub const fn pages(&self) -> u32 {
        self.pages
    }

    pub fn extents(&self) -> &[Extent] {
        &self.extents
    }

    /// `page` must be below `pages`.
    pub fn block(&self, page: u32) -> BlockNo {
        let mut i = self.recent.get();
        if !self.pages_of(i).contains(&page) {
            i = self.first_page.partition_point(|&first| first <= page) - 1;
            self.recent.set(i);
        }
        BlockNo::new(self.extents[i].start + (page - self.first_page[i]))
    }

    fn pages_of(&self, extent: usize) -> Range<u32> {
        let first = self.first_page[extent];
        first..first + self.extents[extent].nblocks
    }
}
