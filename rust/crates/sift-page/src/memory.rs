use core::cell::{Cell, Ref, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use sift_host::{BlockNo, SiftError};

use crate::Extent;
use crate::sink::{EditSlot, MAX_EDIT_PAGES, PageEdit, PageEditor, PageSink};
use crate::source::{Fork, PageAt, PageBytes, PageSource, PinnedPage};

const ZEROS: PageBytes = [0; sift_abi::SIFT_RS_BLCKSZ];
const FIRST_BLOCK: u32 = sift_host::pg_consts::FIRST_DATA_BLKNO;

#[derive(Debug)]
struct Frame {
    bytes: RefCell<Box<PageBytes>>,
    editing: Cell<bool>,
    cached: Cell<bool>,
}

#[derive(Debug, Default)]
struct Relation {
    pages: RefCell<BTreeMap<PageAt, Rc<Frame>>>,
    free: RefCell<Vec<Extent>>,
    next: Cell<u32>,
    longest_run: Cell<Option<u32>>,
    misses: Cell<u64>,
    commits: Cell<u64>,
}

/// A relation in memory that keeps the rules of the real one: a page cannot be read while it is
/// edited, nor edited while it is read. Clones share the pages.
#[derive(Clone, Debug, Default)]
pub struct MemPages(Rc<Relation>);

impl MemPages {
    pub fn new() -> Self {
        Self::default()
    }

    /// `reserve` hands out at most `blocks` contiguous blocks and leaves a gap after each run.
    pub fn with_runs_of(blocks: u32) -> Self {
        let pages = Self::default();
        pages.0.longest_run.set(Some(blocks));
        pages
    }

    /// Forgets which pages are cached, so that the next access counts as a miss.
    pub fn evict(&self) {
        self.0
            .pages
            .borrow()
            .values()
            .for_each(|frame| frame.cached.set(false));
    }

    pub fn pinned(&self) -> usize {
        self.0
            .pages
            .borrow()
            .values()
            .map(|frame| Rc::strong_count(frame) - 1)
            .sum()
    }

    pub fn free_blocks(&self) -> u32 {
        self.0.free.borrow().iter().map(|e| e.nblocks).sum()
    }

    fn put(&self, at: PageAt, bytes: Box<PageBytes>) {
        let frame = Frame {
            bytes: RefCell::new(bytes),
            editing: Cell::new(false),
            cached: Cell::new(true),
        };
        self.0.pages.borrow_mut().insert(at, Rc::new(frame));
        self.0
            .next
            .set(self.0.next.get().max(at.block.as_u32() + 1));
    }

    fn frame(&self, at: PageAt) -> Result<Rc<Frame>, SiftError> {
        self.0.pages.borrow().get(&at).cloned().ok_or_else(|| {
            SiftError::corrupt_index(format!("block {} does not exist", at.block.as_u32()))
        })
    }

    fn touch(&self, frame: &Frame) {
        if !frame.cached.replace(true) {
            self.0.misses.set(self.0.misses.get() + 1);
        }
    }
}

#[derive(Debug)]
pub struct MemPage(Rc<Frame>);

impl PinnedPage for MemPage {
    type Bytes<'p> = Ref<'p, PageBytes>;

    fn read(&self) -> Result<Self::Bytes<'_>, SiftError> {
        if self.0.editing.get() {
            return Err(SiftError::invariant(
                "a page was read while it is being edited",
            ));
        }
        Ok(Ref::map(self.0.bytes.borrow(), |page| &**page))
    }
}

impl PageSource for MemPages {
    type Page = MemPage;

    fn blocks(&self, fork: Fork) -> Result<u32, SiftError> {
        let pages = self.0.pages.borrow();
        let last = pages.keys().rfind(|at| at.fork == fork);
        Ok(last.map_or(0, |at| at.block.as_u32() + 1))
    }

    fn pin(&self, at: PageAt) -> Result<MemPage, SiftError> {
        let frame = self.frame(at)?;
        self.touch(&frame);
        Ok(MemPage(frame))
    }

    fn prefetch(&self, fork: Fork, blocks: &[BlockNo]) -> Result<(), SiftError> {
        blocks
            .iter()
            .try_for_each(|&block| self.pin(PageAt { fork, block }).map(drop))
    }

    fn misses(&self) -> u64 {
        self.0.misses.get()
    }
}

impl PageSink for MemPages {
    type Page = Box<PageBytes>;

    fn reserve(&mut self, want: u32, min: u32) -> Result<Extent, SiftError> {
        let mut free = self.0.free.borrow_mut();
        if let Some(i) = free.iter().position(|e| e.nblocks >= min) {
            let run = Extent {
                start: free[i].start,
                nblocks: free[i].nblocks.min(want),
            };
            free[i].start += run.nblocks;
            free[i].nblocks -= run.nblocks;
            free.retain(|e| e.nblocks > 0);
            return Ok(run);
        }
        let start = self.0.next.get().max(FIRST_BLOCK);
        let limit = self.0.longest_run.get();
        let nblocks = limit.map_or(want, |longest| want.min(longest));
        self.0
            .next
            .set(start + nblocks + u32::from(limit.is_some()));
        Ok(Extent { start, nblocks })
    }

    fn give_back(&mut self, unused: Extent) -> Result<(), SiftError> {
        self.0.free.borrow_mut().push(unused);
        Ok(())
    }

    fn new_page(&mut self) -> Result<Self::Page, SiftError> {
        Ok(Box::new(ZEROS))
    }

    fn write(&mut self, block: BlockNo, page: Self::Page) -> Result<(), SiftError> {
        self.put(
            PageAt {
                fork: Fork::Main,
                block,
            },
            page,
        );
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

impl PageEditor for MemPages {
    type Edit = MemEdit;

    fn edit(&self) -> Result<MemEdit, SiftError> {
        Ok(MemEdit {
            relation: self.clone(),
            pages: Vec::new(),
        })
    }
}

#[derive(Debug)]
pub struct MemEdit {
    relation: MemPages,
    pages: Vec<(Rc<Frame>, Box<PageBytes>)>,
}

impl MemEdit {
    fn add(
        &mut self,
        at: PageAt,
        start: impl FnOnce(&PageBytes) -> Box<PageBytes>,
    ) -> Result<EditSlot, SiftError> {
        if self.pages.len() == MAX_EDIT_PAGES {
            return Err(SiftError::invariant(format!(
                "an edit changes at most {MAX_EDIT_PAGES} pages"
            )));
        }
        let frame = self.relation.frame(at)?;
        if frame.editing.get() || frame.bytes.try_borrow_mut().is_err() {
            return Err(SiftError::invariant(format!(
                "block {} is already locked",
                at.block.as_u32()
            )));
        }
        self.relation.touch(&frame);
        frame.editing.set(true);
        let copy = start(&frame.bytes.borrow());
        self.pages.push((frame, copy));
        Ok(EditSlot::new((self.pages.len() - 1) as u8))
    }
}

impl PageEdit for MemEdit {
    fn change(&mut self, at: PageAt) -> Result<EditSlot, SiftError> {
        self.add(at, |now| Box::new(*now))
    }

    fn replace(&mut self, at: PageAt) -> Result<EditSlot, SiftError> {
        self.add(at, |_| Box::new(ZEROS))
    }

    fn page(&self, slot: EditSlot) -> &PageBytes {
        &self.pages[slot.index()].1
    }

    fn page_mut(&mut self, slot: EditSlot) -> &mut PageBytes {
        &mut self.pages[slot.index()].1
    }

    fn commit(self) -> Result<u64, SiftError> {
        for (frame, copy) in &self.pages {
            **frame.bytes.borrow_mut() = **copy;
        }
        let commits = &self.relation.0.commits;
        commits.set(commits.get() + 1);
        Ok(commits.get())
    }
}

impl Drop for MemEdit {
    fn drop(&mut self) {
        self.pages
            .iter()
            .for_each(|(frame, _)| frame.editing.set(false));
    }
}
