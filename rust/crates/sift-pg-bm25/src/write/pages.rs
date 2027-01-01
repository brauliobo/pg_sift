use crate::bm25::{
    sift_target_expects, sift_target_give_back, sift_target_is_bulk, sift_target_take, sift_target_write,
};
use crate::index_access::check_interrupts;
use core::mem;
use sift_abi::HostWriteTarget;
use sift_abi::pg::BLCKSZ;
use sift_host::{BlockNo, SiftError};
use sift_page::{Extent, PageBytes, PageSink};

/// Pages that go into one log record.
const TOGETHER: usize = 8;

/// The new pages of a segment, on their way into the index.
#[derive(Debug)]
pub(crate) struct TargetPages<'w> {
    target: &'w HostWriteTarget,
    full: Vec<(BlockNo, Box<PageBytes>)>,
    spare: Vec<Box<PageBytes>>,
}

impl<'w> TargetPages<'w> {
    pub(crate) const fn new(target: &'w HostWriteTarget) -> Self {
        Self { target, full: Vec::new(), spare: Vec::new() }
    }
}

impl PageSink for TargetPages<'_> {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, min: u32) -> Result<Extent, SiftError> {
        sift_target_take(self.target, want, min)
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        sift_target_give_back(self.target, unused)
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(self.spare.pop().unwrap_or_else(|| Box::new([0; BLCKSZ])))
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.full.push((block, page));
        if self.full.len() == TOGETHER {
            self.flush()?;
        }
        check_interrupts()
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        let full = mem::take(&mut self.full);
        sift_target_write(self.target, &full)?;
        self.spare.extend(full.into_iter().map(|(_, page)| page));
        Ok(())
    }

    fn expected_blocks(&self) -> Option<u64> {
        sift_target_expects(self.target)
    }

    fn is_bulk(&self) -> bool {
        sift_target_is_bulk(self.target)
    }
}
