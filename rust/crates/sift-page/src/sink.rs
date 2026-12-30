use core::ops::DerefMut;

use sift_host::{BlockNo, SiftError};

use crate::Extent;
use crate::source::{PageAt, PageBytes, PageSource};

pub const MAX_EDIT_PAGES: usize = sift_host::MAX_GENERIC_XLOG_PAGES;

/// Writes whole new pages into blocks nobody reads yet.
pub trait PageSink {
    type Page: DerefMut<Target = PageBytes>;

    /// Takes between `min` and `want` contiguous free blocks.
    fn reserve(&mut self, want: u32, min: u32) -> Result<Extent, SiftError>;

    /// Returns reserved blocks that were not written.
    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError>;

    /// A buffer to fill. Its content is unspecified.
    fn new_page(&mut self) -> Result<Self::Page, SiftError>;

    /// Takes a finished page. It may be logged and written later, at the latest by `flush`.
    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError>;

    fn flush(&mut self) -> Result<(), SiftError>;

    /// How many blocks the whole write will need, if known.
    fn expected_blocks(&self) -> Option<u64> {
        None
    }

    /// The relation is being built, so new blocks always follow each other.
    fn is_bulk(&self) -> bool {
        false
    }
}

impl<K: PageSink + ?Sized> PageSink for &mut K {
    type Page = K::Page;

    fn reserve(&mut self, want: u32, min: u32) -> Result<Extent, SiftError> {
        (**self).reserve(want, min)
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        (**self).give_back(unused)
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        (**self).new_page()
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        (**self).write(block, page)
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        (**self).flush()
    }

    fn expected_blocks(&self) -> Option<u64> {
        (**self).expected_blocks()
    }

    fn is_bulk(&self) -> bool {
        (**self).is_bulk()
    }
}

/// Changes existing pages in place.
pub trait PageEditor: PageSource {
    type Edit: PageEdit;

    fn edit(&self) -> Result<Self::Edit, SiftError>;
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EditSlot(pub(crate) u8);

impl EditSlot {
    pub const fn new(index: u8) -> Self {
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// One atomic change of up to [`MAX_EDIT_PAGES`] pages. Pages are locked in the order they are
/// added and stay locked until `commit`. Dropping the edit changes nothing.
pub trait PageEdit {
    /// Locks the page exclusively and starts from its current content.
    fn change(&mut self, at: PageAt) -> Result<EditSlot, SiftError>;

    /// Locks the page exclusively and starts from zeros. The whole page is logged.
    fn replace(&mut self, at: PageAt) -> Result<EditSlot, SiftError>;

    fn page(&self, slot: EditSlot) -> &PageBytes;

    fn page_mut(&mut self, slot: EditSlot) -> &mut PageBytes;

    /// Logs and applies every page at once. Returns the log position.
    fn commit(self) -> Result<u64, SiftError>;
}
