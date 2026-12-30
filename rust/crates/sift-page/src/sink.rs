use core::fmt;
use core::ops::DerefMut;

use sift_host::{BlockNo, SiftError};

use crate::Extent;
use crate::source::{Fork, PageAt, PageBytes, PageSource};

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

    /// Locks the page exclusively and starts from zeros. The whole page is logged. Its old content is
    /// not read, and can be gone even when the edit is dropped.
    fn replace(&mut self, at: PageAt) -> Result<EditSlot, SiftError>;

    fn page(&self, slot: EditSlot) -> &PageBytes;

    fn page_mut(&mut self, slot: EditSlot) -> &mut PageBytes;

    /// Logs and applies every page at once. Returns the log position.
    fn commit(self) -> Result<u64, SiftError>;
}

/// The free blocks of a relation. Blocks that were taken but never published go back when it is dropped.
pub trait FreeBlocks {
    /// Takes between `min` and `want` contiguous blocks that exist and that no reader knows of.
    fn take(&mut self, want: u32, min: u32) -> Result<Extent, SiftError>;

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError>;
}

/// Writes new pages through an editor, as many in one log record as fit.
pub struct EditSink<E, B> {
    editor: E,
    blocks: B,
    full: Vec<(BlockNo, Box<PageBytes>)>,
    spare: Vec<Box<PageBytes>>,
    expected: Option<u64>,
}

impl<E, B: fmt::Debug> fmt::Debug for EditSink<E, B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditSink").field("blocks", &self.blocks).field("full", &self.full.len()).finish_non_exhaustive()
    }
}

impl<E: PageEditor, B: FreeBlocks> EditSink<E, B> {
    pub const fn new(editor: E, blocks: B, expected: Option<u64>) -> Self {
        Self { editor, blocks, full: Vec::new(), spare: Vec::new(), expected }
    }

    /// Hands the blocks to the code that publishes them. Pages that were not flushed are lost.
    pub fn into_blocks(self) -> B {
        self.blocks
    }
}

impl<E: PageEditor, B: FreeBlocks> PageSink for EditSink<E, B> {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, min: u32) -> Result<Extent, SiftError> {
        self.blocks.take(want, min)
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.blocks.give_back(unused)
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(self.spare.pop().unwrap_or_else(|| Box::new([0; sift_abi::SIFT_RS_BLCKSZ])))
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.full.push((block, page));
        if self.full.len() == MAX_EDIT_PAGES { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        if self.full.is_empty() {
            return Ok(());
        }
        let mut edit = self.editor.edit()?;
        for (block, page) in &self.full {
            let slot = edit.replace(PageAt { fork: Fork::Main, block: *block })?;
            edit.page_mut(slot).copy_from_slice(&**page);
        }
        edit.commit()?;
        self.spare.extend(self.full.drain(..).map(|(_, page)| page));
        Ok(())
    }

    fn expected_blocks(&self) -> Option<u64> {
        self.expected
    }
}
