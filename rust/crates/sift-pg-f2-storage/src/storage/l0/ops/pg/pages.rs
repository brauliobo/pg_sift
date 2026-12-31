//! The pages that writers of a slab take, and their changes in WAL records.

use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_f2_wire::page::page_init;
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;

use crate::abi::consts::SIFT_PT_L0_SLAB;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::lease;
use crate::f2::manifest::fsm::rt_release::{
    alloc_meta_page_top, release_unpublished, release_unpublished_quiet, single_blocks,
};
use crate::f2::manifest::fsm::rt_sweep::track_alloc;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::rt::io_meta::{blocks_exist, cover_blocks, page_expect_snap_inner};
use crate::f2::storage::abi::consts::SIFT_L0_FRESH_MAX;
use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::ops::shard_dir::walk::SlabPage;

/// Locks a page of a slab of the partition to change it.
pub(crate) fn lock_slab_page(rel: &HostRel, part_id: u32, blk: u32) -> Result<PgBuf, SiftError> {
    let page = PgBuf::read(rel, blk, Lock::Exclusive)?;
    page_expect_snap_inner(rel, page.page().as_ptr(), blk, SIFT_PT_L0_SLAB, 0, part_id, 0)?;
    Ok(page)
}

fn with_generations(blocks: impl IntoIterator<Item = u32>, first: u64) -> impl Iterator<Item = CMetaNew> {
    blocks.into_iter().zip(first..).map(|(blk, gen_id)| CMetaNew { blk, _pad: 0, gen_id })
}

/// New pages which go back to the free space when this is dropped, unless something that others can read names them.
#[derive(Debug)]
pub(crate) struct TakenPages<'r> {
    rel: &'r HostRel,
    blocks: Vec<u32>,
}

impl<'r> TakenPages<'r> {
    pub(crate) const fn new(rel: &'r HostRel) -> Self {
        Self { rel, blocks: Vec::new() }
    }

    pub(crate) fn take(&mut self) -> Result<CMetaNew, SiftError> {
        let blk = alloc_meta_page_top(self.rel)?;
        self.blocks.push(blk);
        Ok(CMetaNew { blk, _pad: 0, gen_id: new_gen_inner(self.rel, 1)? })
    }

    /// Others can read the pages taken so far.
    pub(crate) fn keep(&mut self) {
        self.blocks.clear();
    }
}

impl Drop for TakenPages<'_> {
    fn drop(&mut self) {
        release_unpublished_quiet(self.rel, &mut single_blocks(&self.blocks));
    }
}

/// The pages of the slab of a partition: those on disk, and new ones which go back to the free space when this is
/// dropped before a record has them.
#[derive(Debug)]
pub(crate) struct SlabPages<'r> {
    pub(crate) rel: &'r HostRel,
    pub(crate) part_id: u32,
    fresh: Vec<CMetaNew>,
    spare: Vec<CMetaNew>,
    /// Pages without a generation.
    bare: Vec<u32>,
}

impl<'r> SlabPages<'r> {
    pub(crate) const fn new(rel: &'r HostRel, part_id: u32) -> Self {
        Self { rel, part_id, fresh: Vec::new(), spare: Vec::new(), bare: Vec::new() }
    }

    pub(crate) fn read(&self, blk: u32) -> Result<SlabPage, SiftError> {
        SlabPage::read(self.rel, self.part_id, blk)
    }

    pub(crate) fn change(&mut self) -> Result<SlabChange<'_, 'r>, SiftError> {
        let log = PgXlog::start(self.rel)?;
        Ok(SlabChange { pages: self, log, created: Vec::new() })
    }

    /// Takes a new page for [`SlabChange::create`].
    pub(crate) fn take(&mut self) -> Result<u32, SiftError> {
        let page = self.take_page()?;
        self.fresh.push(page);
        Ok(page.blk)
    }

    fn take_page(&mut self) -> Result<CMetaNew, SiftError> {
        let blk = alloc_meta_page_top(self.rel)?;
        self.bare.push(blk);
        let gen_id = new_gen_inner(self.rel, 1)?;
        self.bare.pop();
        Ok(CMetaNew { blk, _pad: 0, gen_id })
    }

    /// As many calls of [`take`](Self::take), with nothing but what is at hand: this waits for no lock of the free
    /// space. `None` when there is not enough.
    pub(crate) fn take_spares(&mut self, count: usize) -> Result<Option<Vec<u32>>, SiftError> {
        if self.spare.len() >= count {
            let taken: Vec<_> = self.spare.drain(self.spare.len() - count..).rev().collect();
            return Ok(Some(self.hand_out(taken)));
        }
        if self.bare.len() + count > SIFT_L0_FRESH_MAX {
            return Ok(None);
        }
        let mut blocks = vec![0; count];
        track_alloc(self.rel)?;
        if !lease::take_run(self.rel, &mut blocks)? {
            return Ok(None);
        }
        self.bare.extend(&blocks);
        if !blocks_exist(self.rel, &blocks)? {
            return Ok(None);
        }
        let Some(first) = lease::take_generations(self.rel, count)? else {
            return Ok(None);
        };
        self.bare.truncate(self.bare.len() - count);
        Ok(Some(self.hand_out(with_generations(blocks, first).collect())))
    }

    fn hand_out(&mut self, pages: Vec<CMetaNew>) -> Vec<u32> {
        let blocks = pages.iter().map(|page| page.blk).collect();
        self.fresh.extend(pages);
        blocks
    }

    /// Takes as many pages as [`take_spares`](Self::take_spares) can ever ask for.
    pub(crate) fn fill_spares(&mut self) -> Result<(), SiftError> {
        check_interrupts()?;
        if !self.bare.is_empty() {
            let first = new_gen_inner(self.rel, self.bare.len() as u32)?;
            self.spare.extend(with_generations(self.bare.drain(..), first));
        }
        while self.spare.len() < SIFT_L0_FRESH_MAX {
            let page = self.take_page()?;
            self.spare.push(page);
        }
        while self.spare.len() > SIFT_L0_FRESH_MAX {
            self.bare.extend(self.spare.pop().map(|page| page.blk));
        }
        release_all(self.rel, &mut self.bare)?;
        cover_blocks(self.rel, &self.spare.iter().map(|page| page.blk).collect::<Vec<_>>())
    }

    /// Gives the pages back that no record has.
    pub(crate) fn release_unused(&mut self) -> Result<(), SiftError> {
        self.gather_unused();
        release_all(self.rel, &mut self.bare)
    }

    fn gather_unused(&mut self) {
        self.bare.extend(self.fresh.drain(..).chain(self.spare.drain(..)).map(|page| page.blk));
    }
}

/// Gives `blocks` back. After an error it holds those that are still taken.
fn release_all(rel: &HostRel, blocks: &mut Vec<u32>) -> Result<(), SiftError> {
    let mut runs: Vec<CSiftExtent> = single_blocks(blocks);
    let released = release_unpublished(rel, &mut runs);
    *blocks = runs.iter().map(|run| run.start).collect();
    released
}

impl Drop for SlabPages<'_> {
    fn drop(&mut self) {
        self.gather_unused();
        release_unpublished_quiet(self.rel, &mut single_blocks(&self.bare));
    }
}

/// Changes of the pages of a slab in one WAL record. Dropping it gives them up.
#[derive(Debug)]
pub(crate) struct SlabChange<'p, 'r> {
    pages: &'p mut SlabPages<'r>,
    log: PgXlog<'static>,
    created: Vec<u32>,
}

impl SlabChange<'_, '_> {
    /// Takes a page of the slab into the record, unless it is in it already.
    pub(crate) fn open(&mut self, blk: u32) -> Result<PageSlot, SiftError> {
        match self.log.find(blk) {
            Some(slot) => Ok(slot),
            None => self.log.register(lock_slab_page(self.pages.rel, self.pages.part_id, blk)?),
        }
    }

    /// Starts a page that the slab took.
    pub(crate) fn create(&mut self, blk: u32) -> Result<PageSlot, SiftError> {
        let taken = self.pages.fresh.iter().find(|page| page.blk == blk).copied();
        let page =
            taken.ok_or_else(|| SiftError::invariant("a page of a slab was formatted that its writer did not take"))?;
        let slot = self.log.register_new(PgBuf::new_blk(self.pages.rel, blk)?)?;
        page_init(self.log.page_mut(slot), SIFT_PT_L0_SLAB, page.gen_id, self.pages.part_id);
        self.created.push(blk);
        Ok(slot)
    }

    pub(crate) fn page(&self, slot: PageSlot) -> &Page {
        self.log.page(slot)
    }

    pub(crate) fn page_mut(&mut self, slot: PageSlot) -> &mut Page {
        self.log.page_mut(slot)
    }

    pub(crate) fn finish(self) -> Result<(), SiftError> {
        self.log.finish()?;
        self.pages.fresh.retain(|page| !self.created.contains(&page.blk));
        Ok(())
    }
}
