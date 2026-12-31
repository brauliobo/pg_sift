use core::fmt::Debug;
use core::ops::Deref;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_host::{BlockNo, SiftError};

use crate::SIFT_PAGE_PAYLOAD;
use crate::layout::{PageId, payload};

pub type PageBytes = [u8; SIFT_RS_BLCKSZ];

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Fork {
    #[default]
    Main,
    Fsm,
    VisibilityMap,
    Init,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct PageAt {
    pub fork: Fork,
    pub block: BlockNo,
}

impl PageAt {
    pub const fn main(block: u32) -> Self {
        Self { fork: Fork::Main, block: BlockNo::new(block) }
    }
}

/// Pages of one relation. Several pages can be pinned and share-locked at the same time.
pub trait PageSource {
    type Page: PinnedPage;

    fn blocks(&self, fork: Fork) -> Result<u32, SiftError>;

    /// The first block that can belong to a stream. Those before it describe the relation.
    fn first_block(&self) -> u32 {
        sift_host::pg_consts::FIRST_DATA_BLKNO
    }

    fn pin(&self, at: PageAt) -> Result<Self::Page, SiftError>;

    /// Brings the blocks into the cache without keeping them pinned.
    fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError>;

    /// Pages that had to come from disk so far. Read-ahead decisions compare two calls.
    fn misses(&self) -> u64;

    /// Most blocks one read-ahead step may take.
    fn read_ahead_limit(&self) -> u32 {
        16
    }

    /// Shows each page share-locked, in order. `each` must not read other pages.
    fn visit(
        &self,
        fork: Fork,
        blocks: &mut dyn Iterator<Item = BlockNo>,
        each: &mut dyn FnMut(BlockNo, &PageBytes) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        for block in blocks {
            each(block, &*self.pin(PageAt { fork, block })?.read()?)?;
        }
        Ok(())
    }

    /// The error to raise for stored data that does not fit `expected`: the page `at`, or the
    /// extents or length of a stream when `None`. No page is locked, so a source can name the
    /// relation, or look up whether the block was recycled and ask for a retry.
    fn refuse(&self, _at: Option<PageAt>, _expected: PageId, found: SiftError) -> SiftError {
        found
    }

    /// Checks one page, copies its used bytes and returns how many there are.
    fn copy_page(&self, at: PageAt, id: PageId, dst: &mut [u8; SIFT_PAGE_PAYLOAD]) -> Result<usize, SiftError> {
        let pinned = self.pin(at)?;
        let copied = {
            let page = pinned.read()?;
            payload(at.block, &page, id).map(|used| {
                dst[..used.len()].copy_from_slice(used);
                used.len()
            })
        };
        copied.map_err(|found| self.refuse(Some(at), id, found))
    }
}

/// A page that stays in memory until dropped.
pub trait PinnedPage {
    type Bytes<'p>: Deref<Target = PageBytes>
    where
        Self: 'p;

    /// Share-locks the page until the bytes are dropped. The pin stays.
    fn read(&self) -> Result<Self::Bytes<'_>, SiftError>;
}

impl<S: PageSource + ?Sized> PageSource for &S {
    type Page = S::Page;

    fn blocks(&self, fork: Fork) -> Result<u32, SiftError> {
        (**self).blocks(fork)
    }

    fn first_block(&self) -> u32 {
        (**self).first_block()
    }

    fn pin(&self, at: PageAt) -> Result<Self::Page, SiftError> {
        (**self).pin(at)
    }

    fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError> {
        (**self).prefetch(fork, blocks)
    }

    fn misses(&self) -> u64 {
        (**self).misses()
    }

    fn read_ahead_limit(&self) -> u32 {
        (**self).read_ahead_limit()
    }

    fn visit(
        &self,
        fork: Fork,
        blocks: &mut dyn Iterator<Item = BlockNo>,
        each: &mut dyn FnMut(BlockNo, &PageBytes) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        (**self).visit(fork, blocks, each)
    }

    fn refuse(&self, at: Option<PageAt>, expected: PageId, found: SiftError) -> SiftError {
        (**self).refuse(at, expected, found)
    }
}
