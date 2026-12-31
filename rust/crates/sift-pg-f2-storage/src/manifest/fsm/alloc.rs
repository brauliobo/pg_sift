use crate::c::CAbiHost;
use crate::f2::manifest::edit::Lock;
use crate::f2::manifest::fm::sift_r3_fsm_testing_assert_enabled;
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
use crate::f2::manifest::fsm::rt::{FsmCtx, pop_class, read_root, set_high_water};
use crate::f2::manifest::fsm::rt_lists::push_free_run_step;
use crate::f2::manifest::fsm::rt_reclaim::{coalesce_lists, reclaim_batch, reclaim_locked};
use crate::f2::manifest::fsm::rt_slab::{claim_slab, slab_drain_pool, slab_meta_take};
use crate::f2::manifest::fsm::rt_struct::reclaim_struct_batch;
use crate::f2::manifest::pg_io::pg_check_interrupts;
use crate::f2::manifest::slab_reclaim_api::recycle_slabs_batch;
use crate::manifest::{CSiftExtent, rel_handle};
use core::cell::RefCell;
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::alloc::{
    BestClassInfo, FsmAllocHost, MetaGrowHost, alloc_below_flow, alloc_locked_flow, alloc_meta_page_flow,
    alloc_reused_locked_flow, alloc_stream_flow, check_release_owner_via, check_stream_capacity, grow_meta_flow,
    push_free_run_loop, read_find_below_via, read_lowest_class_via, read_meta_flags_via, read_queue_release_room_via,
    read_reuse_class_via, read_struct_release_room_via,
};
use sift_f2_fsm::wire::high_water_check;
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, ExtentRange, RelHandle, SiftError};

/// Runs `read` with the allocator root locked, so that no list page is taken from its list meanwhile.
fn with_root<T>(
    rel: &HostRel,
    read: impl FnOnce(RelHandle, &[u8; BLCKSZ]) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    read(rel_handle(rel), read_root(rel, Lock::Share)?.page())
}

struct PgFsmHost<'c, 'r>(RefCell<&'c mut FsmCtx<'r>>);

impl<'c, 'r> PgFsmHost<'c, 'r> {
    const fn new(c: &'c mut FsmCtx<'r>) -> Self {
        Self(RefCell::new(c))
    }
    fn rel(&self) -> &'r HostRel {
        self.0.borrow().rel
    }
    fn shrink_blocked(&self) -> Result<bool, SiftError> {
        Ok(self.0.borrow().meta()?.index_meta().shrink_blocked != 0)
    }
}

impl FsmAllocHost for PgFsmHost<'_, '_> {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        pg_check_interrupts()
    }
    fn is_shared(&self) -> bool {
        self.0.borrow().shared
    }
    fn in_reclaim(&self) -> bool {
        self.0.borrow().in_reclaim
    }
    fn keep_empty(&self) -> bool {
        self.0.borrow().keep_empty
    }
    fn recycled_empty(&self) -> bool {
        self.0.borrow().recycled_empty
    }
    fn set_recycled_empty(&self, recycled: bool) {
        self.0.borrow_mut().recycled_empty = recycled;
    }
    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.0.borrow_mut().make_exclusive()
    }
    fn lowest_class(&self, cls: i32) -> Result<BestClassInfo, SiftError> {
        let best_fit = self.shrink_blocked()?;
        with_root(self.rel(), |rel, root| read_lowest_class_via(&CAbiHost, rel, root, cls.max(0) as usize, best_fit))
    }
    fn reuse_class(&self, nblocks: u64, minimum: u32, cls: i32) -> Result<Option<(i32, i32)>, SiftError> {
        let best_fit = self.shrink_blocked()?;
        with_root(self.rel(), |rel, root| {
            read_reuse_class_via(&CAbiHost, rel, root, nblocks, minimum, cls.max(0) as usize, best_fit)
        })
    }
    fn find_below(
        &self,
        npages: u64,
        max_blk: u32,
        one_run: bool,
        last: bool,
    ) -> Result<Option<(u32, i32)>, SiftError> {
        with_root(self.rel(), |rel, root| read_find_below_via(&CAbiHost, rel, root, npages, max_blk, one_run, last))
    }
    fn reclaim_batch(&self) -> Result<(), SiftError> {
        reclaim_batch(&mut self.0.borrow_mut(), true)
    }
    fn reclaim_locked(&self) -> Result<(), SiftError> {
        reclaim_locked(&mut self.0.borrow_mut(), false).map(|_| ())
    }
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        recycle_slabs_batch(&mut self.0.borrow_mut(), limit, false)
    }
    fn coalesce_lists(&self, target: i32) -> Result<bool, SiftError> {
        coalesce_lists(&mut self.0.borrow_mut(), target.max(0) as usize)
    }
    fn pop_class(&self, cls: i32) -> Result<Option<u32>, SiftError> {
        Ok(pop_class(&mut self.0.borrow_mut(), cls.max(0) as usize)?.map(|extent| extent.start))
    }
    fn push_free_run_step(&self, start: u32, n: u32) -> Result<u32, SiftError> {
        push_free_run_step(&mut self.0.borrow_mut(), start, n)
    }
    fn extend_high_water(&self, n: u32) -> Result<u32, SiftError> {
        let mut c = self.0.borrow_mut();
        c.make_exclusive()?;
        let start = c.high_water()?;
        high_water_check(BlockNo::new(start), n)?;
        let mut x = c.change()?;
        set_high_water(&mut x, start + n)?;
        x.finish()?;
        Ok(start)
    }
    fn below_reserve(&self) -> Result<bool, SiftError> {
        Ok(read_meta_flags_via(&CAbiHost, rel_handle(self.rel()))?.1)
    }
    fn grow_meta(&self) -> Result<(), SiftError> {
        grow_meta(&mut self.0.borrow_mut())
    }
}

impl MetaGrowHost for PgFsmHost<'_, '_> {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        pg_check_interrupts()
    }
    fn is_in_reclaim(&self) -> bool {
        self.0.borrow().in_reclaim
    }
    fn set_in_reclaim(&self, on: bool) {
        self.0.borrow_mut().in_reclaim = on;
    }
    fn keep_empty(&self) -> bool {
        self.0.borrow().keep_empty
    }
    fn meta_move_active(&self) -> bool {
        meta_move_active(self.rel())
    }
    fn ctx_exclusive(&self) -> Result<(), SiftError> {
        self.0.borrow_mut().make_exclusive()
    }
    fn meta_take(&self) -> Result<u32, SiftError> {
        Ok(slab_meta_take(&self.0.borrow())?.unwrap_or(INVALID_BLOCK_NUMBER))
    }
    fn reclaim_struct_batch(&self, max_pages: u32) -> Result<u64, SiftError> {
        reclaim_struct_batch(&mut self.0.borrow_mut(), max_pages)
    }
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError> {
        recycle_slabs_batch(&mut self.0.borrow_mut(), limit, false)
    }
    fn below_reserve(&self) -> Result<bool, SiftError> {
        Ok(read_meta_flags_via(&CAbiHost, rel_handle(self.rel()))?.1)
    }
    fn below_grow_reserve(&self) -> Result<bool, SiftError> {
        Ok(read_meta_flags_via(&CAbiHost, rel_handle(self.rel()))?.2)
    }
    fn has_queued(&self) -> Result<bool, SiftError> {
        Ok(read_meta_flags_via(&CAbiHost, rel_handle(self.rel()))?.3)
    }
    fn reclaim_batch(&self) -> Result<(), SiftError> {
        reclaim_batch(&mut self.0.borrow_mut(), true)
    }
    fn drain_lease_pool_to_slabs(&self) -> Result<(), SiftError> {
        slab_drain_pool(self.rel())
    }
    fn claim_slab(&self) -> Result<(), SiftError> {
        claim_slab(&mut self.0.borrow_mut())
    }
}

fn extent(range: ExtentRange) -> CSiftExtent {
    CSiftExtent { start: range.start.as_u32(), nblocks: range.nblocks }
}

/// Lists a run of free blocks.
pub(crate) fn push_free_run(c: &mut FsmCtx<'_>, start: u32, n: u32) -> Result<(), SiftError> {
    push_free_run_loop(&PgFsmHost::new(c), start, n)
}

pub(crate) fn alloc_locked(c: &mut FsmCtx<'_>, nblocks: u32) -> Result<CSiftExtent, SiftError> {
    alloc_locked_flow(&PgFsmHost::new(c), nblocks).map(extent)
}

/// Takes one free extent of up to `want` blocks, without growing the relation.
pub(crate) fn alloc_reused_locked(c: &mut FsmCtx<'_>, want: u32) -> Result<Option<CSiftExtent>, SiftError> {
    Ok(alloc_reused_locked_flow(&PgFsmHost::new(c), want)?.map(extent))
}

pub(crate) fn alloc_below_locked(
    c: &mut FsmCtx<'_>,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: &mut [CSiftExtent],
) -> Result<usize, SiftError> {
    let taken = alloc_below_flow(&PgFsmHost::new(c), npages, max_blk, one_run, out.len())?;
    let n = taken.len();
    for (place, range) in out.iter_mut().zip(taken) {
        *place = extent(range);
    }
    Ok(n)
}

pub(crate) fn alloc_stream_locked(
    c: &mut FsmCtx<'_>,
    nblocks: u64,
    chunk: u32,
    out: &mut [CSiftExtent],
    next: &mut c_int,
) -> Result<(), SiftError> {
    let max = out.len() as i32;
    let room = max.saturating_sub(*next);
    check_stream_capacity(nblocks, chunk, room, max)?;
    alloc_stream_flow(&PgFsmHost::new(c), nblocks, chunk, room.max(0) as usize, |range| {
        if let Some(place) = out.get_mut(*next as usize) {
            *place = extent(range);
            *next += 1;
        }
    })
}

/// Makes more free metadata pages.
pub(crate) fn grow_meta(c: &mut FsmCtx<'_>) -> Result<(), SiftError> {
    grow_meta_flow(&PgFsmHost::new(c))
}

/// Takes a metadata page. The second value says whether the reserve grew for it.
pub(crate) fn alloc_meta_page(c: &mut FsmCtx<'_>) -> Result<(u32, bool), SiftError> {
    alloc_meta_page_flow(&PgFsmHost::new(c))
}

pub(crate) fn meta_has_spare(rel: &HostRel) -> Result<bool, SiftError> {
    Ok(read_meta_flags_via(&CAbiHost, rel_handle(rel))?.0)
}

/// Whether the first page of the release queue has room for `n` more extents.
pub(crate) fn release_room(rel: &HostRel, n: u32) -> Result<bool, SiftError> {
    with_root(rel, |rel, root| read_queue_release_room_via(&CAbiHost, rel, root, n as usize))
}

pub(crate) fn struct_release_room(rel: &HostRel, n: u32, check_pressure: bool) -> Result<bool, SiftError> {
    with_root(rel, |rel, root| read_struct_release_room_via(&CAbiHost, rel, root, n as usize, check_pressure))
}

/// Refuses runs that overlap. Test builds also refuse runs that are free already.
pub(crate) fn check_release_owner(rel: &HostRel, runs: &[CSiftExtent]) -> Result<(), SiftError> {
    let runs: Vec<_> = runs.iter().map(|run| (run.start, run.nblocks)).collect();
    check_release_owner_via(&CAbiHost, rel_handle(rel), false, &[], &runs, sift_r3_fsm_testing_assert_enabled())
}
