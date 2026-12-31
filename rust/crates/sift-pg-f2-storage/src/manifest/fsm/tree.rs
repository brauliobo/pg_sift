use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::fsm::check::reader;
use crate::f2::manifest::fsm::rehome_coalesce::meta_move_active;
use crate::f2::manifest::fsm::repack::repack;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_list_page, read_root};
use crate::f2::manifest::fsm::rt_chain::SlabDir;
use crate::f2::manifest::fsm::rt_lists::{note_shrink, slab_mark, visit_list};
use crate::f2::manifest::fsm::rt_reclaim::reclaim_locked;
use crate::f2::manifest::fsm::rt_release::release;
use crate::f2::manifest::fsm::rt_struct::visit_struct_queue;
use crate::f2::manifest::fsm::rt_sweep::{note_orphans, sweep_due, sweep_orphans};
use crate::f2::manifest::page::Page;
use crate::f2::manifest::pg_io::{
    rel_nblocks, sift_f2_pg_rel_is_index, sift_f2_pg_rel_is_new_file, sift_f2_pg_rel_needs_wal,
    sift_f2_pg_standby_replay_floor, sift_f2_pg_struct_epoch_attach, sift_f2_pg_struct_epoch_floor,
};
use crate::f2::manifest::{CSiftExtent, rel_handle};
use crate::f2::storage::root::rel::meta_ops::read_meta_inner;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::coalesce::ReleaseCheck;
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::repack::RepackMode;
use sift_f2_fsm::slab::{SlabDirectory, slab_used_count};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_NCLASSES, SIFT_FSM_VERSION, SIFT_FSM_WINDOW_CLASSES,
};
pub(crate) use sift_f2_manifest::manifest_fsm_tree_records::{RootPeek, StructHeadPeek};
use sift_host::{BlockNo, SiftError};
use sift_pg_base::pg::xact::hold_interrupts;

fn window_forget(root: &mut Page, cls: u16) {
    let m = root.meta();
    let slot = cls.checked_sub(u16::from(m.window_first)).map(usize::from);
    if let Some(slot) = slot.filter(|&slot| m.version >= 2 && slot < SIFT_FSM_WINDOW_CLASSES) {
        root.v2_mut().window_prev[slot] = INVALID_BLOCK_NUMBER;
    }
}

pub(crate) fn read_meta_hw(rel: &HostRel) -> Result<u32, SiftError> {
    Ok(read_meta_inner(rel)?.high_water)
}

pub(crate) fn high_water_locked(rel: &HostRel) -> Result<u32, SiftError> {
    Ok(PgBuf::lock_meta(rel, Lock::Share)?.page().index_meta().high_water)
}

/// What waits in the two release queues.
pub(crate) fn peek_root(rel: &HostRel) -> Result<RootPeek, SiftError> {
    let root = read_root(rel, Lock::Share)?;
    let root = root.page();
    let m = root.meta();
    let mut peek = RootPeek {
        qblocks: m.quarantine_blocks,
        min_xid: if m.version >= 2 { root.v2().quarantine_min_safexid } else { 0 },
        qhead: m.quarantine_head,
        struct_head: INVALID_BLOCK_NUMBER,
        ..RootPeek::default()
    };
    if m.version == SIFT_FSM_VERSION {
        peek.struct_blocks = root.structs().blocks;
        peek.struct_head = root.structs().head;
        peek.root_lsn = root.lsn();
        peek.has_fence = root.has_replay_fence();
        if peek.has_fence {
            peek.fence_epoch = root.fence().epoch;
            peek.fence_lsn = root.fence().lsn;
        }
    }
    Ok(peek)
}

pub(crate) fn peek_struct_head(rel: &HostRel, struct_head: u32) -> Result<StructHeadPeek, SiftError> {
    sift_f2_pg_struct_epoch_attach()?;
    let floor = sift_f2_pg_struct_epoch_floor(rel);
    let mut peek = StructHeadPeek { floor, replayed: u64::MAX, ..StructHeadPeek::default() };
    let head = PgBuf::read(rel, struct_head, Lock::Share)?;
    let head = head.page();
    if let Some(oldest) = head.extents()?.first() {
        peek.first_epoch = oldest.fence;
        peek.page_lsn = head.lsn();
        peek.pflags = head.list().flags;
    }
    peek.needs_wal_live = sift_f2_pg_rel_needs_wal(rel) && !sift_f2_pg_rel_is_new_file(rel);
    if peek.needs_wal_live {
        peek.replayed = sift_f2_pg_standby_replay_floor();
    }
    Ok(peek)
}

/// Refuses a release of blocks that the allocator holds already, free or waiting.
pub(crate) fn check_unheld(rel: &HostRel, root: &Page, check: &ReleaseCheck) -> Result<(), SiftError> {
    let m = root.meta();
    let classes = m.class_head.iter().take(SIFT_FSM_NCLASSES).zip(0..);
    for (&head, cls) in classes.chain([(&m.quarantine_head, SIFT_FSM_CLASS_QUEUE)]) {
        visit_list(rel, head, cls, |page| check.check_unheld(&page.entries))?;
    }
    visit_struct_queue(rel, root, |page| check.check_unheld(&page.entries))
}

/// Releases extents while an error is handled: what fails is left to the orphan sweep.
pub(crate) fn release_quiet(rel: &HostRel, extents: &[CSiftExtent], safexid: u64) {
    let _held = hold_interrupts();
    if release(rel, extents, safexid).is_err() {
        note_orphans(rel);
    }
}

/// The first page of a list, as the page before it names it.
fn list_link(root: &mut Page, cls: u16) -> &mut u32 {
    match cls {
        SIFT_FSM_CLASS_STRUCT_Q => &mut root.structs_mut().head,
        SIFT_FSM_CLASS_QUEUE => &mut root.meta_mut().quarantine_head,
        _ => &mut root.meta_mut().class_head[usize::from(cls)],
    }
}

/// Moves a list page to the lowest free metadata page before it. Returns where the page is now.
pub(crate) fn rehome_list_page(c: &mut FsmCtx<'_>, cls: u16, prev: u32, blk: u32) -> Result<u32, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let mut dir = SlabDir::read(rel, &x, root)?;
    let Some(to) = dir.take_lowest(rel, &mut x)?.filter(|&to| to < blk) else {
        return Ok(blk);
    };
    let old = read_list_page(rel, blk, cls, Lock::Exclusive)?;
    let m = x.page(root).meta();
    let is_only_queue_page = m.quarantine_head == blk && m.quarantine_tail == blk;
    if cls == SIFT_FSM_CLASS_QUEUE && old.page().has_directory() && !is_only_queue_page {
        return Ok(blk);
    }
    let page = x.register_new(PgBuf::new_blk(rel, to)?)?;
    x.page_mut(page).clone_from(old.page());
    drop(old);
    x.page_mut(page).seal_list()?;
    if prev == INVALID_BLOCK_NUMBER {
        *list_link(x.page_mut(root), cls) = to;
    } else {
        let before = x.register(read_list_page(rel, prev, cls, Lock::Exclusive)?)?;
        x.page_mut(before).list_mut().next_blk = to;
        x.page_mut(before).seal_list()?;
    }
    let changed = x.page_mut(root);
    window_forget(changed, cls);
    if cls == SIFT_FSM_CLASS_STRUCT_Q && changed.structs().tail == blk {
        changed.structs_mut().tail = to;
    }
    if cls == SIFT_FSM_CLASS_QUEUE && changed.meta().quarantine_tail == blk {
        changed.meta_mut().quarantine_tail = to;
    }
    let freed = dir.fits(&x, blk);
    if freed {
        dir.put(rel, &mut x, blk)?;
    }
    x.page_mut(root).seal_root();
    x.finish()?;
    if !freed {
        slab_mark(rel, &[blk], true)?;
    }
    Ok(to)
}

pub(crate) fn list_head(rel: &HostRel, cls: u16) -> Result<u32, SiftError> {
    let root = read_root(rel, Lock::Exclusive)?;
    let root = root.page();
    Ok(match cls {
        SIFT_FSM_CLASS_STRUCT_Q if root.meta().version == SIFT_FSM_VERSION => root.structs().head,
        SIFT_FSM_CLASS_STRUCT_Q => INVALID_BLOCK_NUMBER,
        SIFT_FSM_CLASS_QUEUE => root.meta().quarantine_head,
        _ => root.meta().class_head[usize::from(cls)],
    })
}

pub(crate) fn list_next(rel: &HostRel, cls: u16, blk: u32) -> Result<u32, SiftError> {
    Ok(read_list_page(rel, blk, cls, Lock::Exclusive)?.page().list().next_blk)
}

/// The next `n` metadata pages that the allocator would take.
pub(crate) fn next_meta_pages(rel: &HostRel, root: &Page, n: usize) -> Result<Vec<u32>, SiftError> {
    let mut root = FsmRootPage::decode(root)?;
    let mut dir = SlabDirectory::load(&CAbiHost, rel_handle(rel), &root, rel_nblocks(rel)? as usize)?;
    let moving = meta_move_active(rel);
    let mut next = || Ok(dir.take(&mut root, moving)?.map_or(INVALID_BLOCK_NUMBER, |(blk, _)| blk.as_u32()));
    (0..n).map(|_| next()).collect()
}

/// The metadata pages that a truncation at `end` could free.
#[derive(Debug, Default)]
pub(crate) struct PendingMeta {
    pub pool_blocks: u64,
    pub slab_ends_there: bool,
    pub slab_blocks: u32,
    pub slab_used: u32,
    pub meta_free: u32,
    pub slabs: u32,
}

pub(crate) fn pending_meta(rel: &HostRel, end: u32) -> Result<PendingMeta, SiftError> {
    let fsm = reader(rel);
    let root = fsm.read_root()?;
    let dir = fsm.load_slab_dir(&root)?;
    let last = dir.find(&root, BlockNo::new(end.wrapping_sub(1))).filter(|&k| k > 0);
    let last = last.map(|k| dir.slab_at(&root, k)).filter(|slab| slab.start + slab.nblocks == end);
    Ok(PendingMeta {
        pool_blocks: u64::from(root.meta.pool_mask.count_ones()),
        slab_ends_there: last.is_some(),
        slab_blocks: last.map_or(0, |slab| slab.nblocks),
        slab_used: last.map_or(0, slab_used_count),
        meta_free: root.meta.meta_free_count,
        slabs: dir.total_slabs() as u32,
    })
}

/// Remembers on the metapage what kept a truncation from cutting the relation.
pub(crate) fn note_shrink_rel(rel: &HostRel, blocked: u16, cut: bool) -> Result<(), SiftError> {
    let meta = PgBuf::lock_meta(rel, Lock::Exclusive)?;
    if !cut && meta.page().index_meta().shrink_blocked == blocked {
        return Ok(());
    }
    note_shrink(rel, meta, blocked, cut)
}

/// Where the used blocks could end, and the blocks that this frees. With `preview` nothing changes.
pub(crate) fn tail_cut(
    rel: &HostRel,
    relocated: bool,
    exclusive: bool,
    standby_horizon: u64,
    preview: bool,
) -> Result<(u32, u64), SiftError> {
    let mut c = FsmCtx::open(rel)?;
    c.exclusive = exclusive;
    c.trim_inner_slabs = relocated && sift_f2_pg_rel_is_index(rel);
    c.standby_horizon = standby_horizon;
    let (freed, cut) = if preview { repack(&mut c, true, RepackMode::Preview)? } else { reclaim_locked(&mut c, true)? };
    Ok((cut, freed))
}

pub(crate) fn sweep_if_due(rel: &HostRel) -> Result<(), SiftError> {
    if sweep_due(rel)? {
        sweep_orphans(rel)?;
    }
    Ok(())
}
