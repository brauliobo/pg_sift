//! The queue of structure pages that wait for their last readers, and the pages that carry a large release.

use crate::f2::consts::SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES;
use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::common::SIFT_COMPAT_PACK_OWNERS;
use crate::f2::manifest::edit::{Lock, PageSlot, PgBuf, PgXlog};
use crate::f2::manifest::fsm::alloc::{grow_meta, struct_release_room};
use crate::f2::manifest::fsm::check::stats_fast;
use crate::f2::manifest::fsm::core::ranges;
use crate::f2::manifest::fsm::release_guard::release_guard;
use crate::f2::manifest::fsm::rt::{FsmCtx, read_list_page, read_root};
use crate::f2::manifest::fsm::rt_chain::spill_root_slab;
use crate::f2::manifest::fsm::rt_lists::{push_class_in, slab_can_put, slab_contains, slab_put, slab_take, visit_list};
use crate::f2::manifest::fsm::rt_reclaim::release_mvcc_in;
use crate::f2::manifest::fsm::rt_slab::claim_slab;
use crate::f2::manifest::fsm_quarantine::Forest;
use crate::f2::manifest::page::{Page, Table};
use crate::f2::manifest::pg_io::{
    SIFT_FSM_BLKNO, sift_f2_pg_f24_write_allowed, sift_f2_pg_format_version, sift_f2_pg_meta_memo_inval,
    sift_f2_pg_phase_visit, sift_f2_pg_rel_is_new_file, sift_f2_pg_rel_needs_wal, sift_f2_pg_struct_epoch_advance,
    sift_f2_pg_struct_epoch_bump_stat, sift_f2_pg_struct_epoch_floor, sift_f2_pg_struct_reuse_log,
};
use sift_abi::HostRel;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_fsm::pages::{FsmListPage, FsmRootPage};
use sift_f2_fsm::quarantine::quarantine_note;
use sift_f2_fsm::slab_ops::{advance_struct_head_page, stamp_detached_release_page};
use sift_f2_fsm::struct_queue::{
    StructQueueDrainDecision, append_entries_to_page_buf, evaluate_struct_head_drain, validate_struct_queue_entries,
};
use sift_f2_fsm::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_STRUCT_BATCH,
    SIFT_FSM_ROOT_SLABS, SIFT_FSM_ROOT_SLABS_V3, SIFT_FSM_VERSION, SiftFsmExtent,
};
use sift_host::{BlockNo, SiftError};
const SIFT_F24_FSM_STRUCT_HEAD: u64 = 1 << 51;

/// Extents that a change releases. The last ones are here, and the earlier ones on pages of their own.
#[derive(Debug)]
pub struct ReleaseBatch {
    pub extents: Vec<CSiftExtent>,
    pub count: u32,
    pub blocks: u64,
    pub size_class: u16,
    head: u32,
    tail: u32,
}

impl ReleaseBatch {
    const fn new(size_class: u16) -> Self {
        let none = INVALID_BLOCK_NUMBER;
        Self { extents: Vec::new(), count: 0, blocks: 0, size_class, head: none, tail: none }
    }

    pub fn push(&mut self, extents: &[CSiftExtent]) {
        self.extents.extend_from_slice(extents);
        self.count += extents.len() as u32;
        self.blocks += extents.iter().map(|e| u64::from(e.nblocks)).sum::<u64>();
    }

    pub const fn has_pages(&self) -> bool {
        self.head != INVALID_BLOCK_NUMBER
    }
}

/// Everything that a change of the manifest releases.
#[derive(Debug)]
pub struct Retire {
    pub structural: ReleaseBatch,
    pub payload: ReleaseBatch,
    pub packed: u64,
}

impl Default for Retire {
    fn default() -> Self {
        let (structural, payload) = (SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_CLASS_QUEUE);
        Self { structural: ReleaseBatch::new(structural), payload: ReleaseBatch::new(payload), packed: 0 }
    }
}

/// Whether every standby replayed a page of the queue, so that its blocks can be used again.
pub(crate) fn payload_replayed(rel: &HostRel, meta: &Page, page_lsn: u64) -> bool {
    let lsn = if page_lsn == 0 { meta.lsn() } else { page_lsn };
    meta.index_meta().common.compat_flags & SIFT_COMPAT_PACK_OWNERS == 0
        || !sift_f2_pg_rel_needs_wal(rel)
        || sift_f2_pg_rel_is_new_file(rel)
        || lsn <= (crate::host::bindings().crt.sift_standby_replay_floor)()
}

fn change_root(rel: &HostRel, x: &mut PgXlog<'_>) -> Result<PageSlot, SiftError> {
    match x.find(SIFT_FSM_BLKNO) {
        Some(root) => Ok(root),
        None => x.register(read_root(rel, Lock::Exclusive)?),
    }
}

fn change_list_page(rel: &HostRel, x: &mut PgXlog<'_>, blk: u32, size_class: u16) -> Result<PageSlot, SiftError> {
    x.register(read_list_page(rel, blk, size_class, Lock::Exclusive)?)
}

/// Hands every page of the structural queue to `visit`, and compares the queue with the allocator root.
pub(crate) fn visit_struct_queue(
    rel: &HostRel,
    root: &Page,
    mut visit: impl FnMut(&FsmListPage) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    if root.meta().version != SIFT_FSM_VERSION {
        return Ok(());
    }
    let q = root.structs();
    let (mut extents, mut epoch) = (0_u64, 0);
    let tail = visit_list(rel, q.head, SIFT_FSM_CLASS_STRUCT_Q, |page| {
        extents += page.entries.len() as u64;
        epoch = validate_struct_queue_entries(&page.entries, epoch, q.struct_epoch)?;
        visit(page)
    })?;
    let bad_fence = root.has_replay_fence() && root.fence().epoch > q.struct_epoch;
    if tail != q.tail
        || extents != u64::from(q.extents)
        || u64::from(q.extents) != q.blocks
        || q.reserved != 0
        || bad_fence
    {
        return Err(SiftError::corrupt_index("The structural queue disagrees with the allocator root."));
    }
    Ok(())
}

/// Appends an empty page to the structural queue when its last one has no room for `n` pages.
pub(crate) fn prepare_struct_tail(c: &mut FsmCtx<'_>, n: u32) -> Result<(), SiftError> {
    let rel = c.rel;
    if struct_release_room(rel, n, false)? {
        return Ok(());
    }
    if stats_fast(rel)?.meta_free == 0 {
        grow_meta(c)?;
    }
    let (mut x, root) = c.change_root()?;
    let no_page = || SiftError::invariant("the allocator reserves a page for the structural queue");
    let blk = slab_take(rel, &mut x, root)?.ok_or_else(no_page)?;
    let tail = x.page(root).structs().tail;
    if tail == INVALID_BLOCK_NUMBER {
        x.page_mut(root).structs_mut().head = blk;
    } else {
        let tail = change_list_page(rel, &mut x, tail, SIFT_FSM_CLASS_STRUCT_Q)?;
        x.page_mut(tail).list_mut().next_blk = blk;
        x.page_mut(tail).seal_list()?;
    }
    x.page_mut(root).structs_mut().tail = blk;
    let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
    x.page_mut(page).init_list(SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_PAGE_DEFERRED, INVALID_BLOCK_NUMBER);
    x.page_mut(page).seal_list()?;
    x.page_mut(root).seal_root();
    x.finish()
}

fn append_entries(page: &mut Page, extents: &[CSiftExtent], fence: u64) -> Result<(), SiftError> {
    let version = sift_f2_pg_format_version() as u16;
    if append_entries_to_page_buf(page, &ranges(extents)?, fence, sift_f2_pg_f24_write_allowed(), version)? {
        sift_f2_pg_phase_visit(1);
    }
    Ok(())
}

/// Moves the extents of the batch to the page `blk`, which nothing names yet.
pub(crate) fn stage_batch(rel: &HostRel, batch: &mut ReleaseBatch, blk: u32) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(6);
    let mut flags = SIFT_FSM_PAGE_DEFERRED;
    if batch.size_class == SIFT_FSM_CLASS_STRUCT_Q {
        flags |= SIFT_FSM_PAGE_STRUCT_BATCH;
    }
    release_guard(rel, read_root(rel, Lock::Share)?.page(), &batch.extents)?;
    let mut x = PgXlog::start(rel)?;
    let page = x.register_new(PgBuf::new_blk(rel, blk)?)?;
    let page = x.page_mut(page);
    page.init_list(batch.size_class, flags, batch.head);
    append_entries(page, &batch.extents, 0)?;
    x.finish()?;
    if !batch.has_pages() {
        batch.tail = blk;
    }
    batch.head = blk;
    batch.extents.clear();
    Ok(())
}

/// The first and the last page of a queue.
type Ends = (u32, u32);

/// Notes the fence on every page of the batch. The pages of the release queue also join it here.
fn fence_batch(rel: &HostRel, b: &ReleaseBatch, fence: u64, queue: Ends) -> Result<Ends, SiftError> {
    sift_f2_pg_phase_visit(7);
    let (mut head, mut tail) = queue;
    let is_queue = b.size_class == SIFT_FSM_CLASS_QUEUE;
    let mut forest = if is_queue { Some(Forest::load(rel, head)?) } else { None };
    let mut blk = b.head;
    let mut left = b.count;
    while left > 0 {
        let mut x = PgXlog::start(rel)?;
        let page = change_list_page(rel, &mut x, blk, b.size_class)?;
        let page = x.page_mut(page);
        let (n, next) =
            stamp_detached_release_page(page, blk, b.size_class, left as i32, b.tail, fence, is_queue, head)?;
        left -= n;
        if let Some(forest) = &mut forest {
            forest.push(blk, page)?;
            if head == INVALID_BLOCK_NUMBER {
                tail = blk;
            }
            head = blk;
            page.seal_list()?;
        }
        blk = next;
        x.finish()?;
    }
    Ok((head, tail))
}

/// Adds the pages of the batch to its queue.
fn link_batch(rel: &HostRel, x: &mut PgXlog<'_>, queue: Ends, b: &ReleaseBatch, fence: u64) -> Result<Ends, SiftError> {
    let (head, tail) = fence_batch(rel, b, fence, queue)?;
    if b.size_class == SIFT_FSM_CLASS_QUEUE {
        return Ok((head, tail));
    }
    if tail == INVALID_BLOCK_NUMBER {
        return Ok((b.head, b.tail));
    }
    let old = change_list_page(rel, x, tail, b.size_class)?;
    x.page_mut(old).list_mut().next_blk = b.head;
    x.page_mut(old).seal_list()?;
    Ok((head, b.tail))
}

/// Releases everything that the change retired, as part of the change.
pub(crate) fn attach_batches(rel: &HostRel, x: &mut PgXlog<'_>, r: &Retire, safexid: u64) -> Result<(), SiftError> {
    sift_f2_pg_phase_visit(8);
    let root = change_root(rel, x)?;
    let (s, p) = (&r.structural, &r.payload);
    for batch in [s, p] {
        if !batch.extents.is_empty() {
            release_guard(rel, x.page(root), &batch.extents)?;
        }
    }
    if s.count > 0 {
        let q = *x.page(root).structs();
        let epoch = sift_f2_pg_struct_epoch_advance(q.struct_epoch);
        x.page_mut(root).structs_mut().struct_epoch = epoch;
        if s.extents.is_empty() {
            let (head, tail) = link_batch(rel, x, (q.head, q.tail), s, epoch)?;
            let q = x.page_mut(root).structs_mut();
            (q.head, q.tail) = (head, tail);
        } else {
            let tail = change_list_page(rel, x, q.tail, s.size_class)?;
            append_entries(x.page_mut(tail), &s.extents, epoch)?;
        }
        let q = x.page_mut(root).structs_mut();
        q.extents += s.count;
        q.blocks += s.blocks;
    }
    if !p.extents.is_empty() {
        release_mvcc_in(rel, x, root, &p.extents, safexid)?;
    } else if p.count > 0 {
        let m = x.page(root).meta();
        let (head, tail) = link_batch(rel, x, (m.quarantine_head, m.quarantine_tail), p, safexid)?;
        let page = x.page_mut(root);
        let m = page.meta_mut();
        (m.quarantine_head, m.quarantine_tail) = (head, tail);
        m.quarantine_extents += p.count;
        m.quarantine_blocks += p.blocks;
        if m.version == SIFT_FSM_VERSION {
            (0..p.count).for_each(|_| quarantine_note(page.v2_mut(), safexid));
        }
    }
    x.page_mut(root).seal_root();
    Ok(())
}

/// Makes room for the replay fence on the root. Returns false when a slab has no place to move to.
fn prepare_replay_fence(c: &mut FsmCtx<'_>) -> Result<bool, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let page = x.page(root);
    if page.meta().version != SIFT_FSM_VERSION
        || page.structs().blocks == 0
        || page.table(Table::Root).nslabs as usize <= SIFT_FSM_ROOT_SLABS
    {
        return Ok(true);
    }
    if !spill_root_slab(rel, &mut x, root, SIFT_FSM_ROOT_SLABS as u32)? {
        return Ok(false);
    }
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(true)
}

/// Notes on the metapage that a page of the structural queue can start with freed entries.
fn allow_partial_head(c: &mut FsmCtx<'_>) -> Result<(), SiftError> {
    let rel = c.rel;
    let mut x = c.change()?;
    let meta = x.register_kept()?;
    x.page_mut(meta).edit_index_meta(|m| {
        m.common.format_minor = m.common.format_minor.max(SIFT_F2_FMT_2_4);
        m.common.compat_flags |= SIFT_F24_FSM_STRUCT_HEAD;
    });
    x.finish()?;
    sift_f2_pg_meta_memo_inval(rel);
    Ok(())
}

enum HeadDrain {
    Freed(u32),
    NeedsPartialHead,
}

/// Until where the structures are out of use, for every reader and every standby.
struct Floors {
    oldest: u64,
    replayed: u64,
    root_lsn: Option<u64>,
}

/// Returns the listed pages to their slabs or to the free lists, and returns how many it took.
fn free_struct_pages(
    rel: &HostRel,
    x: &mut PgXlog<'_>,
    root: PageSlot,
    pages: &[SiftFsmExtent],
) -> Result<usize, SiftError> {
    let Some(first) = pages.first() else {
        return Ok(0);
    };
    let in_slab = slab_contains(rel, x, root, first.start)?;
    let mut n = 0;
    for page in pages {
        if slab_contains(rel, x, root, page.start)? != in_slab || (in_slab && !slab_can_put(rel, x, root, page.start)?)
        {
            break;
        }
        if in_slab {
            slab_put(rel, x, root, page.start)?;
        }
        n += 1;
    }
    if in_slab {
        return Ok(n);
    }
    let free: Vec<_> =
        pages[..n].iter().map(|page| SiftFsmExtent { start: page.start, nblocks: 1, fence: 0 }).collect();
    push_class_in(rel, x, root, 0, &free)
}

fn reclaim_struct_head(
    c: &mut FsmCtx<'_>,
    limit: u32,
    floors: &mut Floors,
    drain: bool,
) -> Result<HeadDrain, SiftError> {
    let rel = c.rel;
    let (mut x, root) = c.change_root()?;
    let q = *x.page(root).structs();
    if x.page(root).meta().version != SIFT_FSM_VERSION || q.head == INVALID_BLOCK_NUMBER {
        return Ok(HeadDrain::Freed(0));
    }
    let root_lsn = *floors.root_lsn.get_or_insert(x.page(root).lsn());
    let page = change_list_page(rel, &mut x, q.head, SIFT_FSM_CLASS_STRUCT_Q)?;
    let index = x.kept()?.index_meta().common;
    let (write_allowed, version) = (sift_f2_pg_f24_write_allowed(), sift_f2_pg_format_version() as u16);
    let partial_head = write_allowed
        && version >= SIFT_F2_FMT_2_4
        && index.format_minor >= SIFT_F2_FMT_2_4
        && index.compat_flags & SIFT_F24_FSM_STRUCT_HEAD != 0;
    let mut head = FsmListPage::decode(x.page(page), SIFT_FSM_CLASS_STRUCT_Q)?;
    head.page_lsn = x.page(page).lsn();
    let decision = evaluate_struct_head_drain(
        &FsmRootPage::decode(x.page(root))?,
        &head,
        BlockNo::new(q.head),
        limit as usize,
        floors.oldest,
        floors.replayed,
        root_lsn,
        drain,
        write_allowed,
        version,
        index.format_minor,
        index.compat_flags,
    );
    let (through, fence) = match decision {
        StructQueueDrainDecision::NeedHeadCapBit51 { .. } => return Ok(HeadDrain::NeedsPartialHead),
        StructQueueDrainDecision::Empty => (0, None),
        StructQueueDrainDecision::BlockedByReader { .. } => {
            sift_f2_pg_struct_epoch_bump_stat(1);
            (0, None)
        }
        StructQueueDrainDecision::BlockedByReplay { fence, freshly_fenced, .. } => {
            sift_f2_pg_struct_epoch_bump_stat(2);
            (0, freshly_fenced.then_some(fence))
        }
        StructQueueDrainDecision::Drain { through, freshly_fenced, fence, .. } => {
            (through, fence.filter(|_| freshly_fenced))
        }
    };
    if let Some(fence) = fence {
        x.page_mut(root).set_replay_fence(fence);
    }
    let batch = (limit as usize).min(SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES);
    let drained: Vec<_> =
        head.entries.iter().copied().take_while(|e| through != 0 && e.fence <= through).take(batch).collect();
    let n = free_struct_pages(rel, &mut x, root, &drained)?;
    let unlink = n < limit as usize
        && n == head.entries.len()
        && (drain || q.tail != q.head)
        && slab_can_put(rel, &x, root, q.head)?;
    if n == 0 && !unlink && fence.is_none() {
        return Ok(HeadDrain::Freed(0));
    }
    if unlink {
        let next = x.page(page).list().next_blk;
        let structs = x.page_mut(root).structs_mut();
        structs.head = next;
        if next == INVALID_BLOCK_NUMBER {
            structs.tail = INVALID_BLOCK_NUMBER;
        }
        slab_put(rel, &mut x, root, q.head)?;
    }
    if n > 0 {
        sift_f2_pg_struct_reuse_log(rel, &drained[..n])?;
    }
    let n = n as u32;
    advance_struct_head_page(x.page_mut(page), n, partial_head)?;
    let structs = x.page_mut(root).structs_mut();
    structs.blocks -= u64::from(n);
    structs.extents -= n;
    x.page_mut(root).seal_root();
    x.finish()?;
    Ok(HeadDrain::Freed(n + u32::from(unlink)))
}

/// Frees structure pages that nobody reads any more: up to `max_pages`, or all of them with `u32::MAX`.
pub(crate) fn reclaim_struct_batch(c: &mut FsmCtx<'_>, max_pages: u32) -> Result<u64, SiftError> {
    let rel = c.rel;
    let oldest = sift_f2_pg_struct_epoch_floor(rel);
    if oldest == 0 {
        return Ok(0);
    }
    let on_standbys = sift_f2_pg_rel_needs_wal(rel) && !sift_f2_pg_rel_is_new_file(rel);
    let replayed = if on_standbys { (crate::host::bindings().crt.sift_standby_replay_floor)() } else { u64::MAX };
    if replayed != u64::MAX && SIFT_FSM_ROOT_SLABS < SIFT_FSM_ROOT_SLABS_V3 && !prepare_replay_fence(c)? {
        c.make_exclusive()?;
        claim_slab(c)?;
        if !prepare_replay_fence(c)? {
            return Err(SiftError::invariant("claiming a slab makes room for the structural replay fence"));
        }
    }
    let mut floors = Floors { oldest, replayed, root_lsn: None };
    let mut freed = 0;
    while let left @ 1.. = u64::from(max_pages).saturating_sub(freed) {
        match reclaim_struct_head(c, left as u32, &mut floors, max_pages == u32::MAX)? {
            HeadDrain::Freed(0) => break,
            HeadDrain::Freed(n) => freed += u64::from(n),
            HeadDrain::NeedsPartialHead => {
                c.make_exclusive()?;
                allow_partial_head(c)?;
            }
        }
    }
    Ok(freed)
}
