//! What this backend remembers of the allocators it used.

use crate::c::CAbiHost;
use crate::manifest::fsm::rt::{FsmCtx, read_list_page, read_root};
use crate::manifest::fsm::tree::rehome_list_page;
use crate::manifest::{edit::Lock, rel_handle};
use core::cell::RefCell;
use sift_abi::HostRel;
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::slab::SlabDirectory;
use sift_f2_fsm::slab_ops::{
    MetaPoolDryTable, OnlineReclaimNegativeCache, SlabAddress, SlabMemoCache, SparseCursorCache, SparseRehomeHost,
    find_slab_owner_in_addrs, rehome_sparse_lists, sparse_list_head_from_root,
};
use sift_f2_fsm::slab_reclaim::plan_sparse_repack_floor;
use sift_f2_fsm::sweep::{AllocTouchTracker, RelLocator};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::pg::RelFields as _;

sift_pg_base::pg_backend_local! {
    static SPARSE_CURSORS: RefCell<SparseCursorCache> = const { RefCell::new(SparseCursorCache::new()) };
    static DRY_POOLS: RefCell<MetaPoolDryTable> = const { RefCell::new(MetaPoolDryTable::new()) };
    static ALLOC_TOUCHED: RefCell<AllocTouchTracker> = const { RefCell::new(AllocTouchTracker::new()) };
    static SLAB_MEMOS: RefCell<SlabMemoCache> = const { RefCell::new(SlabMemoCache::new()) };
    static ONLINE_RECLAIM_NEG: RefCell<OnlineReclaimNegativeCache> = const { RefCell::new(OnlineReclaimNegativeCache::new()) };
}

pub(crate) fn locator(rel: &HostRel) -> RelLocator {
    let at = rel.locator();
    RelLocator::new(at.spc_oid, at.db_oid, at.rel_number)
}

struct PgSparseHost<'c, 'r> {
    ctx: RefCell<&'c mut FsmCtx<'r>>,
    rel: &'r HostRel,
    high_water: u32,
    /// The floor that a plan already found.
    floor: Option<Option<BlockNo>>,
}

const fn block_or_invalid(blk: Option<BlockNo>) -> u32 {
    match blk {
        Some(blk) => blk.as_u32(),
        None => BlockNo::INVALID.as_u32(),
    }
}

impl SparseRehomeHost for PgSparseHost<'_, '_> {
    fn root_lsn(&self) -> Result<u64, SiftError> {
        Ok(read_root(self.rel, Lock::Share)?.page().lsn())
    }
    fn sparse_repack_floor(&self) -> Result<(u32, bool), SiftError> {
        if let Some(floor) = self.floor {
            return Ok((block_or_invalid(floor), false));
        }
        let root = FsmRootPage::decode(read_root(self.rel, Lock::Share)?.page())?;
        if root.chain == 0 && root.slabs.len() <= 2 {
            return Ok((block_or_invalid(None), false));
        }
        let max_pages = (self.high_water as usize).max(16);
        let dir = SlabDirectory::load(&CAbiHost, rel_handle(self.rel), &root, max_pages)?;
        Ok((block_or_invalid(plan_sparse_repack_floor(&dir, &root)), true))
    }
    fn list_head(&self, cls: i32) -> Result<u32, SiftError> {
        sparse_list_head_from_root(read_root(self.rel, Lock::Share)?.page(), cls)
    }
    fn list_next(&self, cls: i32, blk: u32) -> Result<u32, SiftError> {
        Ok(read_list_page(self.rel, blk, cls as u16, Lock::Share)?.page().list().next_blk)
    }
    fn rehome_list_page(&self, cls: i32, prev: u32, blk: u32) -> Result<u32, SiftError> {
        rehome_list_page(&mut self.ctx.borrow_mut(), cls as u16, prev, blk)
    }
}

/// Moves list pages out of sparse slabs. Returns the moved pages, whether it read the slabs, and whether it is parked.
pub(crate) fn rehome_sparse(
    c: &mut FsmCtx<'_>,
    max_pages: u32,
    scan_max: u32,
    floor: Option<Option<BlockNo>>,
) -> Result<(u32, bool, bool), SiftError> {
    let (rel, high_water) = (c.rel, c.high_water()?);
    let (loc, host) = (locator(rel), PgSparseHost { ctx: RefCell::new(c), rel, high_water, floor });
    let mut cursors = SPARSE_CURSORS.with(RefCell::take);
    let done = rehome_sparse_lists(&mut cursors, loc, &host, max_pages, scan_max)
        .map(|(moved, scanned)| (moved, scanned, cursors.get_mut(loc).parked));
    SPARSE_CURSORS.with(|cell| cell.replace(cursors));
    done
}

pub(crate) fn with_online_reclaim_neg<R>(f: impl FnOnce(&OnlineReclaimNegativeCache) -> R) -> R {
    ONLINE_RECLAIM_NEG.with(|cell| f(&cell.borrow()))
}

pub(crate) fn online_reclaim_found_nothing(loc: RelLocator, root_lsn: u64, high_water: u32) {
    ONLINE_RECLAIM_NEG.with(|cell| cell.borrow_mut().record_clean(loc, root_lsn, high_water));
}

pub(crate) fn meta_pool_forget(loc: RelLocator) {
    DRY_POOLS.with(|cell| cell.borrow_mut().forget(loc));
}

pub(crate) fn meta_pool_should_refill(loc: RelLocator, retry_every: u32) -> bool {
    DRY_POOLS.with(|cell| cell.borrow_mut().should_try_refill(loc, retry_every))
}

pub(crate) fn meta_pool_set_dry(loc: RelLocator, dry: bool) {
    DRY_POOLS.with(|cell| cell.borrow_mut().set_dry(loc, dry));
}

pub(crate) fn alloc_touch_track(loc: RelLocator, subid: u32) {
    ALLOC_TOUCHED.with(|cell| cell.borrow_mut().track(loc, subid));
}

pub(crate) fn alloc_touch_clear() {
    ALLOC_TOUCHED.with(|cell| cell.borrow_mut().clear());
}

/// Empties the tracker, and returns the relations it held.
pub(crate) fn alloc_touch_drain() -> Vec<RelLocator> {
    ALLOC_TOUCHED.with(|cell| cell.borrow_mut().drain_all())
}

/// The relations that an aborted subtransaction allocated from.
pub(crate) fn alloc_touch_abort(subid: u32) -> Vec<RelLocator> {
    ALLOC_TOUCHED.with(|cell| cell.borrow_mut().abort_subxact(subid))
}

pub(crate) fn alloc_touch_commit(subid: u32, parent_subid: u32) {
    ALLOC_TOUCHED.with(|cell| cell.borrow_mut().commit_subxact(subid, parent_subid));
}

pub(crate) fn chain_memo_forget(loc: RelLocator) {
    SLAB_MEMOS.with(|cell| cell.borrow_mut().forget(loc));
    ONLINE_RECLAIM_NEG.with(|cell| cell.borrow_mut().forget(loc));
}

/// The chain page that lists the slab with the block. The outer `None` means that the chain is not known.
pub(crate) fn chain_memo_find(loc: RelLocator, head: u32, stamp: u64, blk: u32) -> Option<Option<u32>> {
    SLAB_MEMOS.with(|cell| {
        let memos = cell.borrow();
        let (slabs, _) = memos.lookup(loc, head, stamp)?;
        Some(find_slab_owner_in_addrs(slabs, blk))
    })
}

pub(crate) fn chain_memo_put(loc: RelLocator, head: u32, stamp: u64, slabs: Vec<SlabAddress>) {
    SLAB_MEMOS.with(|cell| cell.borrow_mut().put(loc, head, stamp, slabs));
}

/// The chain page that last had a free page, or zero.
pub(crate) fn chain_memo_with_free(loc: RelLocator, head: u32, stamp: u64) -> u32 {
    SLAB_MEMOS.with(|cell| cell.borrow().lookup(loc, head, stamp).map_or(0, |(_, with_free)| with_free))
}

pub(crate) fn chain_memo_set_free(loc: RelLocator, head: u32, stamp: u64, blk: u32) {
    SLAB_MEMOS.with(|cell| cell.borrow_mut().set_with_free(loc, head, stamp, blk));
}
