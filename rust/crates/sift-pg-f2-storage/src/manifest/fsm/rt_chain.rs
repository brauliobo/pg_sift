//! The slabs of metadata pages: a table on the allocator root, and more of them on a chain of pages.

use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::rt::set_chain_flag;
use crate::f2::manifest::fsm::test_limit;
use crate::f2::manifest::page::{Page, Table};
use crate::f2::manifest::pg_io::{SIFT_FSM_BLKNO, rel_nblocks};
use sift_abi::HostRel;
use sift_f2_fsm::alloc::plan_spill_root_slab_on_pages;
use sift_f2_fsm::ops::init_chain_page_buf;
use sift_f2_fsm::pages::FsmChainPage;
use sift_f2_fsm::slab::{slab_first_free, slab_flip_checked};
use sift_f2_fsm::slab_ops::SlabAddress;
use sift_f2_fsm::wire::{SIFT_FSM_CHAIN_SLABS, SIFT_FSM_ROOT_SLABS, SiftFsmSlab};
use sift_host::{BlockNo, SiftError};

pub(crate) fn read_chain_page(rel: &HostRel, blk: u32, lock: Lock) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, blk, lock)?;
    FsmChainPage::decode(BlockNo::new(blk), buf.page())?;
    Ok(buf)
}

/// Takes a chain page into the change, unless it is part of it already.
pub(crate) fn change_chain_page(rel: &HostRel, x: &mut PgXlog<'_>, blk: u32) -> Result<PageSlot, SiftError> {
    match x.find(blk) {
        Some(slot) => Ok(slot),
        None => x.register(read_chain_page(rel, blk, Lock::Exclusive)?),
    }
}

/// A page with slabs: part of the change, or a copy that becomes part of it with its first change.
#[derive(Debug)]
enum Held {
    Change(PageSlot),
    Copy(Box<Page>),
}

#[derive(Debug)]
struct SlabDirPage {
    blk: u32,
    held: Held,
}

#[derive(Copy, Clone, Debug)]
struct SlabAt {
    start: u32,
    nblocks: u32,
    page: usize,
    index: usize,
}

/// Every slab, in the order of the blocks. The first page is the root.
#[derive(Debug)]
pub(crate) struct SlabDir {
    pages: Vec<SlabDirPage>,
    slabs: Vec<SlabAt>,
}

const fn table_of(page: usize) -> Table {
    if page == 0 { Table::Root } else { Table::Chain }
}

impl SlabDir {
    pub(crate) fn read(rel: &HostRel, x: &PgXlog<'_>, root: PageSlot) -> Result<Self, SiftError> {
        let mut dir =
            Self { pages: vec![SlabDirPage { blk: SIFT_FSM_BLKNO, held: Held::Change(root) }], slabs: Vec::new() };
        let mut blk = x.page(root).table(Table::Root).chain;
        let nblocks = rel_nblocks(rel)?;
        while blk != 0 {
            if dir.pages.len() > nblocks as usize {
                return Err(SiftError::corrupt_index("The chain of metadata slabs loops."));
            }
            let held = match x.find(blk) {
                Some(slot) => Held::Change(slot),
                None => Held::Copy(Box::new(read_chain_page(rel, blk, Lock::Share)?.page().clone())),
            };
            dir.pages.push(SlabDirPage { blk, held });
            blk = dir.page(x, dir.pages.len() - 1).table(Table::Chain).chain;
        }
        dir.index(x)?;
        Ok(dir)
    }

    /// Where the slabs of the chain lie, and on which page each is listed.
    pub(crate) fn chain_addresses(&self) -> Vec<SlabAddress> {
        let on_chain = self.slabs.iter().filter(|slab| slab.page > 0);
        let address =
            |s: &SlabAt| SlabAddress { start: s.start, end: s.start + s.nblocks, owner: self.pages[s.page].blk };
        on_chain.map(address).collect()
    }

    fn page<'a>(&'a self, x: &'a PgXlog<'_>, page: usize) -> &'a Page {
        match &self.pages[page].held {
            Held::Change(slot) => x.page(*slot),
            Held::Copy(copy) => copy,
        }
    }

    fn index(&mut self, x: &PgXlog<'_>) -> Result<(), SiftError> {
        let mut slabs = Vec::new();
        for page in 0..self.pages.len() {
            let table = self.page(x, page).slabs(table_of(page))?.iter().enumerate();
            slabs.extend(table.map(|(index, s)| SlabAt { start: s.start, nblocks: s.nblocks, page, index }));
        }
        sift_host::sort::sort_by_key(&mut slabs[..], |slab: &SlabAt| slab.start);
        self.slabs = slabs;
        Ok(())
    }

    fn slab<'a>(&'a self, x: &'a PgXlog<'_>, at: &SlabAt) -> Result<&'a SiftFsmSlab, SiftError> {
        self.page(x, at.page).slabs(table_of(at.page))?.get(at.index).ok_or_else(slab_moved)
    }

    fn find(&self, blk: u32) -> Option<SlabAt> {
        let at = self.slabs.partition_point(|slab| slab.start <= blk).checked_sub(1)?;
        let slab = self.slabs[at];
        (blk - slab.start < slab.nblocks).then_some(slab)
    }

    /// Whether the change has room for the page of the slab that holds the block.
    pub(crate) fn fits(&self, x: &PgXlog<'_>, blk: u32) -> bool {
        match self.find(blk).map(|slab| &self.pages[slab.page].held) {
            Some(Held::Copy(_)) => !x.is_full(),
            _ => true,
        }
    }

    fn writable(&mut self, rel: &HostRel, x: &mut PgXlog<'_>, page: usize) -> Result<PageSlot, SiftError> {
        let entry = &mut self.pages[page];
        if let Held::Change(slot) = entry.held {
            return Ok(slot);
        }
        let slot = x.register(read_chain_page(rel, entry.blk, Lock::Exclusive)?)?;
        entry.held = Held::Change(slot);
        Ok(slot)
    }

    fn flip(&mut self, rel: &HostRel, x: &mut PgXlog<'_>, at: SlabAt, blk: u32, free: bool) -> Result<(), SiftError> {
        let slot = self.writable(rel, x, at.page)?;
        let page = x.page_mut(slot);
        let slab = page.slab_places_mut(table_of(at.page)).get_mut(at.index).ok_or_else(slab_moved)?;
        slab_flip_checked(slab, BlockNo::new(blk), free)?;
        if at.page > 0 {
            page.seal_chain();
        }
        let free_pages = &mut self.root_mut(x)?.meta_mut().meta_free_count;
        *free_pages = if free { free_pages.wrapping_add(1) } else { free_pages.wrapping_sub(1) };
        Ok(())
    }

    fn root_mut<'a>(&self, x: &'a mut PgXlog<'_>) -> Result<&'a mut Page, SiftError> {
        match self.pages[0].held {
            Held::Change(slot) => Ok(x.page_mut(slot)),
            Held::Copy(_) => Err(SiftError::invariant("The allocator root is not part of its change.")),
        }
    }

    /// Returns a metadata page to its slab.
    pub(crate) fn put(&mut self, rel: &HostRel, x: &mut PgXlog<'_>, blk: u32) -> Result<(), SiftError> {
        let at = self.find(blk).ok_or_else(|| {
            SiftError::corrupt_index(format!(
                "Block {blk} is freed or taken as a metadata page and is in no metadata slab."
            ))
        })?;
        self.flip(rel, x, at, blk, true)
    }

    /// The free metadata page with the lowest block.
    pub(crate) fn take_lowest(&mut self, rel: &HostRel, x: &mut PgXlog<'_>) -> Result<Option<u32>, SiftError> {
        for at in 0..self.slabs.len() {
            let at = self.slabs[at];
            if let Some(blk) = slab_first_free(self.slab(x, &at)?) {
                self.flip(rel, x, at, blk.as_u32(), false)?;
                return Ok(Some(blk.as_u32()));
            }
        }
        Ok(None)
    }

    /// Adds a slab. With every table full its first page starts a new one.
    pub(crate) fn add(&mut self, rel: &HostRel, x: &mut PgXlog<'_>, start: u32, nblocks: u32) -> Result<(), SiftError> {
        let root_cap = test_limit(c"fsm_root_slabs", SIFT_FSM_ROOT_SLABS as i64) as u32;
        let root = self.root_mut(x)?;
        if root.table(Table::Root).nslabs < root_cap {
            root.insert_slab(Table::Root, start, nblocks)?;
            root.meta_mut().meta_free_count += nblocks;
            return self.index(x);
        }
        root.advance_chain_stamp();
        let chain_cap = test_limit(c"fsm_chain_slabs", SIFT_FSM_CHAIN_SLABS as i64) as u32;
        let room = (1..self.pages.len()).find(|&page| self.page(x, page).table(Table::Chain).nslabs < chain_cap);
        if let Some(page) = room {
            let slot = self.writable(rel, x, page)?;
            x.page_mut(slot).insert_slab(Table::Chain, start, nblocks)?;
            self.root_mut(x)?.meta_mut().meta_free_count += nblocks;
            x.page_mut(slot).seal_chain();
            return self.index(x);
        }
        let last = self.pages.len() - 1;
        let new = x.register_new(PgBuf::new_blk(rel, start)?)?;
        init_chain_page_buf(x.page_mut(new), BlockNo::new(start), nblocks)?;
        let slot = self.writable(rel, x, last)?;
        x.page_mut(slot).table_mut(table_of(last)).chain = start;
        if last == 0 {
            set_chain_flag(x, true)?;
        } else {
            x.page_mut(slot).seal_chain();
        }
        self.root_mut(x)?.meta_mut().meta_free_count += nblocks - 1;
        self.pages.push(SlabDirPage { blk: start, held: Held::Change(new) });
        self.index(x)
    }
}

#[cold]
fn slab_moved() -> SiftError {
    SiftError::invariant("A metadata slab moved under its directory.")
}

/// Moves slabs from the root to the chain until `capacity` remain. Returns whether they fit there.
pub(crate) fn spill_root_slab(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    capacity: u32,
) -> Result<bool, SiftError> {
    if x.page(root).table(Table::Root).nslabs <= capacity {
        return Ok(true);
    }
    let mut dir = SlabDir::read(rel, x, root)?;
    let room =
        (1..dir.pages.len()).find(|&page| dir.page(x, page).table(Table::Chain).nslabs < SIFT_FSM_CHAIN_SLABS as u32);
    let mut image = Page::zeroed();
    let planned = match room {
        Some(page) => {
            let slot = dir.writable(rel, x, page)?;
            let blk = dir.pages[page].blk;
            let [root, chain] = x.pages_mut([root, slot])?;
            plan_spill_root_slab_on_pages(root, Some(chain), blk, &mut image, capacity as usize)?
        }
        None => plan_spill_root_slab_on_pages(x.page_mut(root), None, 0, &mut image, capacity as usize)?,
    };
    match planned {
        Some((0, _)) => return Ok(false),
        None | Some((1, _)) => {}
        Some((_, blk)) => {
            let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
            *x.page_mut(page) = image;
            set_chain_flag(x, true)?;
        }
    }
    Ok(true)
}
