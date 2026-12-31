use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::release_room;
use crate::f2::manifest::fsm::check::stats_fast;
use crate::f2::manifest::fsm::lease;
use crate::f2::manifest::fsm::rt::{FsmCtx, pop_class_in, read_root, set_high_water};
use crate::f2::manifest::fsm::rt_chain::SlabDir;
use crate::f2::manifest::fsm::rt_lists::{slab_mark, slab_pick, slab_take};
use crate::f2::manifest::fsm::rt_reclaim::{queue_new_head, release_mvcc_in};
use crate::f2::manifest::fsm::rt_sweep::track_alloc;
use crate::f2::manifest::page::{Page, Table};
use crate::f2::manifest::pg_io::{pg_check_interrupts, sift_f2_pg_point};
use sift_abi::HostRel;
use sift_f2_fsm::slab::{meta_below_reserve_raw, slab_free_class, slab_take_window as take_window};
use sift_f2_fsm::slab_ops::{eval_meta_batch_take, expand_pool_window};
use sift_f2_fsm::wire::{
    SIFT_FSM_META_SLAB, SIFT_FSM_POOL_SPAN, SIFT_FSM_SLAB_FIRST, SIFT_FSM_VERSION, high_water_check,
};
use sift_host::{BlockNo, SiftError};
const SIFT_FSM_SMALL_SLAB_LIMIT: usize = 3;
const SIFT_FSM_META_RESERVE: u32 = 16;

/// The size of the next slab: as much as all slabs of the root have.
fn next_slab_blocks(root: &Page) -> Result<u32, SiftError> {
    let slabs = root.slabs(Table::Root)?;
    let mut total = slabs.iter().fold(0u32, |total, slab| total.saturating_add(slab.nblocks));
    if slabs.len() >= SIFT_FSM_SMALL_SLAB_LIMIT {
        total = total.max(SIFT_FSM_META_RESERVE + 1);
    }
    Ok(total.min(SIFT_FSM_META_SLAB).max(SIFT_FSM_SLAB_FIRST).next_power_of_two())
}

const fn ceil_log2(x: u32) -> usize {
    x.next_power_of_two().trailing_zeros() as usize
}

/// Makes a slab of a free extent, or of new blocks at the end. Returns a page that its list no longer needs.
fn claim_slab_record(c: &mut FsmCtx<'_>, split: bool) -> Result<Option<u32>, SiftError> {
    let rel = c.rel;
    let mut x = c.change()?;
    let buf = read_root(rel, Lock::Exclusive)?;
    let mut nblocks = next_slab_blocks(buf.page())?;
    let cls = slab_free_class(&buf.page().meta().class_free_extents, ceil_log2(nblocks), split);
    if buf.page().table(Table::Root).chain == 0 || cls.is_none() {
        x.register_kept()?;
    }
    let root = x.register(buf)?;
    let mut emptied = None;
    let mut rest = None;
    let start = if let Some(cls) = cls {
        let popped = pop_class_in(rel, &mut x, root, cls)?;
        let missing = || SiftError::invariant("the free slab extent exists under the allocator lock");
        let (extent, page) = popped.ok_or_else(missing)?;
        nblocks = nblocks.min(extent.nblocks);
        emptied = page;
        if extent.nblocks > nblocks {
            rest = Some(CSiftExtent { start: extent.start + nblocks, nblocks: extent.nblocks - nblocks });
        }
        extent.start
    } else {
        let start = x.kept()?.index_meta().high_water;
        high_water_check(BlockNo::new(start), nblocks)?;
        set_high_water(&mut x, start + nblocks)?;
        start
    };
    sift_f2_pg_point(c"sift-fsm-claim-slab")?;
    let mut dir = SlabDir::read(rel, &x, root)?;
    dir.add(rel, &mut x, start, nblocks)?;
    if let Some(rest) = rest {
        if x.is_full() {
            x.abort();
            return claim_slab_record(c, false);
        }
        release_mvcc_in(rel, &mut x, root, &[rest], 0)?;
    }
    if let Some(page) = emptied
        && dir.fits(&x, page)
    {
        dir.put(rel, &mut x, page)?;
        emptied = None;
    }
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(emptied)
}

/// Makes more metadata pages available.
pub(crate) fn claim_slab(c: &mut FsmCtx<'_>) -> Result<(), SiftError> {
    pg_check_interrupts()?;
    let rel = c.rel;
    let before = stats_fast(rel)?.meta_free;
    let split = {
        let root = read_root(rel, Lock::Exclusive)?;
        let want = ceil_log2(next_slab_blocks(root.page())?);
        let m = root.page().meta();
        m.meta_free_count > 0 && slab_free_class(&m.class_free_extents, want, true).is_some_and(|cls| cls > want)
    };
    if split && !release_room(rel, 1)? {
        queue_new_head(c)?;
    }
    if let Some(emptied) = claim_slab_record(c, split)? {
        slab_mark(rel, &[emptied], true)?;
    }
    if stats_fast(rel)?.meta_free <= before {
        return Err(SiftError::corrupt_index("Claiming an allocator slab did not make metadata pages available."));
    }
    Ok(())
}

/// Makes slabs of extents that the caller took.
pub(crate) fn adopt_slabs(c: &mut FsmCtx<'_>, extents: &[CSiftExtent]) -> Result<(), SiftError> {
    let rel = c.rel;
    for extent in extents {
        let mut x = c.change()?;
        x.register_kept()?;
        let root = x.register(read_root(rel, Lock::Exclusive)?)?;
        SlabDir::read(rel, &x, root)?.add(rel, &mut x, extent.start, extent.nblocks)?;
        x.page_mut(root).seal_root();
        x.finish()?;
    }
    Ok(())
}

pub(crate) fn slab_drain_pool(rel: &HostRel) -> Result<(), SiftError> {
    let mut pages = [0; SIFT_FSM_POOL_SPAN as usize];
    slab_mark(rel, lease::drain(rel, &mut pages)?, true)
}

/// Takes a metadata page, unless a shared allocator would go below its reserve.
pub(crate) fn slab_meta_take(c: &FsmCtx<'_>) -> Result<Option<u32>, SiftError> {
    let rel = c.rel;
    let mut x = PgXlog::start(rel)?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    if c.shared {
        let page = x.page(root);
        let m = page.meta();
        let pending = if m.version == SIFT_FSM_VERSION { page.structs().blocks } else { 0 };
        let nslabs = page.table(Table::Root).nslabs;
        if meta_below_reserve_raw(m.meta_free_count, nslabs, m.quarantine_extents, pending) {
            return Ok(None);
        }
    }
    let Some(blk) = slab_take(rel, &mut x, root)? else {
        return Ok(None);
    };
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(Some(blk))
}

/// Takes up to `n` pages that lie close together: the first, and a bit for each page from there on.
pub(crate) fn slab_take_window(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    n: u32,
) -> Result<Option<(u32, u32)>, SiftError> {
    let Some((page, index)) = slab_pick(rel, x, root)? else {
        return Ok(None);
    };
    let table = if page == root { Table::Root } else { Table::Chain };
    let moved = || SiftError::invariant("The picked metadata slab is not in its table.");
    let slab = x.page_mut(page).slab_places_mut(table).get_mut(index).ok_or_else(moved)?;
    let (first, mask, taken) = take_window(slab, n);
    x.page_mut(root).meta_mut().meta_free_count -= taken;
    if page != root {
        x.page_mut(page).seal_chain();
    }
    Ok((taken > 0).then_some((first, mask)))
}

/// Takes pages for the pool. `None` asks for a check of the relation first: it may have lost pages.
pub(crate) fn alloc_meta_batch(rel: &HostRel, pool_lost: bool) -> Result<Option<Vec<u32>>, SiftError> {
    track_alloc(rel)?;
    let _meta = PgBuf::lock_meta(rel, Lock::Share)?;
    let mut x = PgXlog::start(rel)?;
    let root = x.register(read_root(rel, Lock::Exclusive)?)?;
    let Ok(limit) = u32::try_from(eval_meta_batch_take(x.page(root), pool_lost, true, SIFT_FSM_POOL_SPAN)?) else {
        return Ok(None);
    };
    if limit == 0 {
        return Ok(Some(Vec::new()));
    }
    let (first, mask) = slab_take_window(rel, &mut x, root, limit)?.unwrap_or_default();
    let m = x.page_mut(root).meta_mut();
    m.pool_lo = first;
    m.pool_mask = mask;
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(Some(expand_pool_window(first, mask, SIFT_FSM_POOL_SPAN)))
}

pub(crate) fn free_meta_batch(rel: &HostRel, blks: &[u32]) -> Result<(), SiftError> {
    if blks.is_empty() {
        return Ok(());
    }
    let _meta = PgBuf::lock_meta(rel, Lock::Share)?;
    slab_mark(rel, blks, true)
}
