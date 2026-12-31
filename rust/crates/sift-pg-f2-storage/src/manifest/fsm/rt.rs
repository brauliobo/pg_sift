use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::{alloc_below_locked, alloc_locked, alloc_stream_locked};
use crate::f2::manifest::fsm::rt_lists::slab_put;
use crate::f2::manifest::fsm::rt_reclaim::set_horizon;
use crate::f2::manifest::fsm::rt_sweep::track_alloc;
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::{
    SIFT_FSM_BLKNO, SIFT_PT_FSM_META, SIFT_PT_FSM_PAGE, pg_call_res, sift_f2_pg_note_block0_x, sift_f2_pg_page_expect,
    sift_f2_pg_point,
};
use core::ffi::c_int;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::ops::{check_root_page_buf, pop_list_head_in_buf};
use sift_f2_fsm::pages::FsmListPage;
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_MAX_EXTENT, SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES, SiftFsmExtent,
};
use sift_host::SiftError;
const SIFT_ROCOMPAT_FSM_CHAIN: u64 = 1 << 6;
const SIFT_B0_FSM: c_int = 1;

/// The allocator of an index, open for changes: its metapage is locked until the value is dropped.
#[derive(Debug)]
pub struct FsmCtx<'r> {
    pub rel: &'r HostRel,
    meta: Option<PgBuf>,
    pub exclusive: bool,
    pub standby_horizon: u64,
    pub reclaimed_batch: bool,
    pub recycled_empty: bool,
    pub coalesced: bool,
    pub in_reclaim: bool,
    pub trim_inner_slabs: bool,
    pub keep_empty: bool,
    pub shared: bool,
    pub horizon: u64,
    pub standby_lag: u64,
    pub vacuum_reading: bool,
}

impl<'r> FsmCtx<'r> {
    pub(crate) const fn unlocked(rel: &'r HostRel) -> Self {
        Self {
            rel,
            meta: None,
            exclusive: false,
            standby_horizon: 0,
            reclaimed_batch: false,
            recycled_empty: false,
            coalesced: false,
            in_reclaim: false,
            trim_inner_slabs: false,
            keep_empty: false,
            shared: false,
            horizon: 0,
            standby_lag: 0,
            vacuum_reading: false,
        }
    }

    pub(crate) fn open(rel: &'r HostRel) -> Result<Self, SiftError> {
        Self::unlocked(rel).locked()
    }

    pub(crate) fn open_shared(rel: &'r HostRel) -> Result<Self, SiftError> {
        track_alloc(rel)?;
        Ok(Self { meta: Some(PgBuf::lock_meta(rel, Lock::Share)?), shared: true, ..Self::unlocked(rel) })
    }

    pub(crate) fn locked(mut self) -> Result<Self, SiftError> {
        self.lock()?;
        Ok(self)
    }

    fn lock(&mut self) -> Result<(), SiftError> {
        track_alloc(self.rel)?;
        set_horizon(self)?;
        sift_f2_pg_note_block0_x(SIFT_B0_FSM);
        self.meta = Some(PgBuf::lock_meta(self.rel, Lock::Exclusive)?);
        Ok(())
    }

    pub(crate) fn make_exclusive(&mut self) -> Result<(), SiftError> {
        if !self.shared {
            return Ok(());
        }
        self.meta = None;
        self.shared = false;
        self.lock()
    }

    /// The metapage of the index.
    pub(crate) fn meta(&self) -> Result<&Page, SiftError> {
        self.meta.as_ref().map(PgBuf::page).ok_or_else(not_locked)
    }

    pub(crate) fn high_water(&self) -> Result<u32, SiftError> {
        Ok(self.meta()?.index_meta().high_water)
    }

    /// Hands the locked metapage over.
    pub(crate) fn into_meta(mut self) -> Result<PgBuf, SiftError> {
        self.meta.take().ok_or_else(not_locked)
    }

    /// Starts a change that can include the metapage of the index.
    pub(crate) fn change(&mut self) -> Result<PgXlog<'_>, SiftError> {
        PgXlog::start_keeping(self.rel, self.meta.as_mut().ok_or_else(not_locked)?)
    }

    /// Starts a change of the allocator root.
    pub(crate) fn change_root(&mut self) -> Result<(PgXlog<'_>, PageSlot), SiftError> {
        let rel = self.rel;
        let mut x = self.change()?;
        let root = x.register(read_root(rel, Lock::Exclusive)?)?;
        Ok((x, root))
    }
}

#[cold]
fn not_locked() -> SiftError {
    SiftError::invariant("The allocator is open without its metapage.")
}

fn window_popped(root: &mut Page, cls: usize, head: u32) {
    let m = root.meta();
    let slot = cls.checked_sub(usize::from(m.window_first)).filter(|&slot| slot < SIFT_FSM_WINDOW_CLASSES);
    if m.version != SIFT_FSM_VERSION {
        return;
    }
    if let Some(slot) = slot
        && root.v2().window_prev[slot] == head
    {
        root.v2_mut().window_prev[slot] = INVALID_BLOCK_NUMBER;
    }
}

pub(crate) fn check_root_page(rel: &HostRel, page: &Page) -> Result<(), SiftError> {
    sift_f2_pg_page_expect(rel, page, SIFT_FSM_BLKNO, SIFT_PT_FSM_META)?;
    check_root_page_buf(page)
}

pub(crate) fn read_root(rel: &HostRel, lock: Lock) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, SIFT_FSM_BLKNO, lock)?;
    check_root_page(rel, buf.page())?;
    Ok(buf)
}

pub(crate) fn read_list_page(rel: &HostRel, blk: u32, size_class: u16, lock: Lock) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, blk, lock)?;
    sift_f2_pg_page_expect(rel, buf.page(), blk, SIFT_PT_FSM_PAGE)?;
    if FsmListPage::decode(buf.page(), size_class).is_err() {
        return Err(SiftError::corrupt_index(format!("Block {blk}: the allocator list page is damaged.")));
    }
    if size_class == SIFT_FSM_CLASS_QUEUE {
        sift_f2_pg_point(c"sift-fsm-read-quarantine")?;
    }
    Ok(buf)
}

pub(crate) fn set_high_water(x: &mut PgXlog<'_>, high_water: u32) -> Result<(), SiftError> {
    let meta = x.register_kept()?;
    x.page_mut(meta).edit_index_meta(|m| m.high_water = high_water);
    Ok(())
}

pub(crate) fn set_chain_flag(x: &mut PgXlog<'_>, on: bool) -> Result<(), SiftError> {
    let meta = x.register_kept()?;
    x.page_mut(meta).edit_index_meta(|m| {
        if on {
            m.common.ro_compat_flags |= SIFT_ROCOMPAT_FSM_CHAIN;
        } else {
            m.common.ro_compat_flags &= !SIFT_ROCOMPAT_FSM_CHAIN;
        }
    });
    Ok(())
}

/// Takes the first extent of a class, and the page of the list when that was its last extent.
pub(crate) fn pop_class_in(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    cls: usize,
) -> Result<Option<(SiftFsmExtent, Option<u32>)>, SiftError> {
    let m = x.page(root).meta();
    let (head, held) = (m.class_head[cls], m.class_free_extents[cls]);
    if head == INVALID_BLOCK_NUMBER && held == 0 {
        return Ok(None);
    }
    if head == INVALID_BLOCK_NUMBER || held == 0 {
        return Err(SiftError::corrupt_index(format!("The allocator has no free extent of class {cls}.")));
    }
    let page = x.register(read_list_page(rel, head, cls as u16, Lock::Exclusive)?)?;
    let (extent, next) = pop_list_head_in_buf(x.page_mut(page), cls as u16)?;
    let root = x.page_mut(root);
    if let Some(next) = next {
        root.meta_mut().class_head[cls] = next;
        window_popped(root, cls, head);
    }
    root.meta_mut().class_free_extents[cls] -= 1;
    Ok(Some((extent, next.map(|_| head))))
}

pub(crate) fn pop_class(c: &mut FsmCtx<'_>, cls: usize) -> Result<Option<SiftFsmExtent>, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let Some((extent, emptied)) = pop_class_in(rel, &mut x, root, cls)? else {
        return Ok(None);
    };
    if let Some(emptied) = emptied {
        slab_put(rel, &mut x, root, emptied)?;
    }
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(Some(extent))
}

pub(crate) fn alloc(rel: &HostRel, nblocks: u32) -> Result<CSiftExtent, SiftError> {
    alloc_locked(&mut FsmCtx::open_shared(rel)?, nblocks)
}

pub unsafe fn sift_fsm_alloc(rel: &HostRel, nblocks: u32) -> CSiftExtent {
    pg_call_res(rel.as_ptr(), || alloc(rel, nblocks))
}

/// Takes free extents below `max_blk` into `out`, and returns how many.
pub fn alloc_below(
    rel: &HostRel,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: &mut [CSiftExtent],
) -> Result<usize, SiftError> {
    let mut c = FsmCtx { keep_empty: true, ..FsmCtx::unlocked(rel) }.locked()?;
    alloc_below_locked(&mut c, npages, max_blk, one_run, out)
}

pub unsafe extern "C" fn sift_fsm_alloc_below(
    rel: *mut HostRel,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int {
    // SAFETY: C passes an open relation and room for `max` extents.
    let (rel_ref, out) = unsafe { (&*rel, sift_pg_base::guard::opt_slice_mut(out, max.max(0) as usize)) };
    pg_call_res(rel, || Ok(alloc_below(rel_ref, npages, max_blk, one_run, out)? as c_int))
}

/// Takes `nblocks` blocks in extents of up to `chunk` blocks, into `out` from `next` on.
/// After an error `next` counts the extents that were taken.
pub(crate) fn alloc_stream(
    rel: &HostRel,
    nblocks: u64,
    chunk: u32,
    out: &mut [CSiftExtent],
    next: &mut c_int,
) -> Result<(), SiftError> {
    let max = out.len();
    if nblocks > max.saturating_sub((*next).max(0) as usize) as u64 * u64::from(chunk) {
        return Err(SiftError::limit(
            format!("sift: a stream of {nblocks} blocks in at most {max} extents"),
            "Write the stream in several parts.",
        ));
    }
    alloc_stream_locked(&mut FsmCtx::open_shared(rel)?, nblocks, chunk, out, next)
}

pub(crate) unsafe fn sift_fsm_alloc_stream_into(
    rel: &HostRel,
    nblocks: u64,
    chunk: u32,
    out: &mut [CSiftExtent],
    next: &mut c_int,
) {
    pg_call_res(rel.as_ptr(), || alloc_stream(rel, nblocks, chunk, out, next));
}

pub unsafe extern "C" fn sift_fsm_alloc_stream(
    rel: *mut HostRel,
    nblocks: u64,
    out: *mut CSiftExtent,
    max: c_int,
) -> c_int {
    let mut n: c_int = 0;
    // SAFETY: C passes an open relation and room for `max` extents.
    let (rel, out) = unsafe { (&*rel, sift_pg_base::guard::opt_slice_mut(out, max.max(0) as usize)) };
    unsafe { sift_fsm_alloc_stream_into(rel, nblocks, SIFT_FSM_MAX_EXTENT, out, &mut n) };
    n
}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_20_fsm_rt_core: sift_pg_base::FnTable<2> =
    sift_pg_base::FnTable([sift_fsm_alloc_below as *const (), sift_fsm_alloc_stream as *const ()]);
