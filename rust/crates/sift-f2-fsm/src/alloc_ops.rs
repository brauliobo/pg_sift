//! Safe Rust FSM allocation, stream-allocation, below-cut allocation, meta-growth,
//! and batch-reclaim orchestration state machines (`src/core/f2/fsm/{fsm.c,slab.c,reclaim.c}`).

use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::ops_helpers::{choose_below_extent, choose_lowest_class, choose_reuse_class};
use crate::pages::{FsmListPage, FsmRootPage};
use crate::slab::{meta_below_reserve, meta_reserve, root_may_recycle};
use crate::wire::{
    SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_META_GROW_RESERVE, SIFT_FSM_NCLASSES, SIFT_FSM_PAGE_CAP,
    SIFT_FSM_POOL_SPAN, SIFT_FSM_QUEUE_CAP, SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES,
    SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS, class_blocks, class_ceil, class_floor,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Snapshot returned by `lowest_class` (`FsmBestClass` in `fsm.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BestClassInfo {
    pub id: i32,
    pub queued: bool,
    pub struct_pending: bool,
    pub may_recycle: bool,
    pub below_reserve: bool,
    pub reusable: u64,
}

/// Host callbacks for FSM extent & metadata allocation flows (`fsm.c`, `slab.c`).
pub trait FsmAllocHost {
    fn check_interrupts(&self) -> Result<(), SiftError>;
    fn is_shared(&self) -> bool;
    fn in_reclaim(&self) -> bool;
    fn keep_empty(&self) -> bool;
    fn recycled_empty(&self) -> bool;
    fn set_recycled_empty(&self, v: bool);
    fn ctx_exclusive(&self) -> Result<(), SiftError>;
    fn lowest_class(&self, cls: i32) -> Result<BestClassInfo, SiftError>;
    fn reuse_class(
        &self,
        nblocks: u64,
        minimum: u32,
        cls: i32,
    ) -> Result<Option<(i32, i32)>, SiftError>;
    fn find_below(
        &self,
        npages: u64,
        max_blk: u32,
        one_run: bool,
        last: bool,
    ) -> Result<Option<(u32, i32)>, SiftError>;
    fn reclaim_batch(&self) -> Result<(), SiftError>;
    fn reclaim_locked(&self) -> Result<(), SiftError>;
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError>;
    fn coalesce_lists(&self, target: i32) -> Result<bool, SiftError>;
    fn pop_class(&self, cls: i32) -> Result<Option<u32>, SiftError>;
    fn push_free_run_step(&self, start: u32, n: u32) -> Result<u32, SiftError>;
    fn extend_high_water(&self, n: u32) -> Result<u32, SiftError>;
    fn below_reserve(&self) -> Result<bool, SiftError>;
    fn grow_meta(&self) -> Result<(), SiftError>;
}

/// Pushes `[start, start + n)` back to power-of-two free lists, growing the metadata
/// reserve if needed (`sift_fsm_push_free_run` in `fsm.c`).
pub fn push_free_run_loop<H: FsmAllocHost>(
    host: &H,
    mut start: u32,
    mut n: u32,
) -> Result<(), SiftError> {
    while n > 0 {
        host.check_interrupts()?;
        let mut done = host.push_free_run_step(start, n)?;
        if done == 0 {
            host.grow_meta()?;
            done = host.push_free_run_step(start, n)?;
            if done == 0 {
                return Err(SiftError::CorruptIndex {
                    msg: "The allocator could not enqueue a free run after growing its reserve."
                        .to_owned(),
                    detail: String::new(),
                });
            }
        }
        start = start.saturating_add(done);
        n -= done;
    }
    Ok(())
}

/// Pops one extent from `cls`, pushes back the unused tail, and returns its start block.
fn carve_free<H: FsmAllocHost>(host: &H, cls: i32, n: u32) -> Result<Option<u32>, SiftError> {
    let Some(start) = host.pop_class(cls)? else {
        return Ok(None);
    };
    let cls_blocks = class_blocks(cls as usize);
    if cls_blocks > n {
        push_free_run_loop(host, start.saturating_add(n), cls_blocks - n)?;
    }
    Ok(Some(start))
}

/// Finds a class `>= cls` with a free extent, triggering batch reclaim, empty-slab
/// recycling, and list coalescing when empty (`find_class_ex` in `fsm.c`).
pub fn find_class_ex<H: FsmAllocHost>(host: &H, cls: i32) -> Result<(i32, u64, bool), SiftError> {
    let nclasses = SIFT_FSM_NCLASSES as i32;
    let mut found = host.lowest_class(cls)?;
    if found.id == nclasses && found.queued {
        host.reclaim_batch()?;
        found = host.lowest_class(cls)?;
    }
    if found.id == nclasses
        && !host.in_reclaim()
        && !host.keep_empty()
        && !host.recycled_empty()
        && found.may_recycle
    {
        host.ctx_exclusive()?;
        host.set_recycled_empty(true);
        if host.recycle_empty_slabs(SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS)? > 0 {
            found = host.lowest_class(cls)?;
        }
    }
    if found.id == nclasses
        && found.reusable >= u64::from(class_blocks(cls as usize))
        && host.coalesce_lists(cls)?
    {
        found = host.lowest_class(cls)?;
    }
    Ok((found.id, found.reusable, found.below_reserve))
}

fn take_extent_ex<H: FsmAllocHost>(
    host: &H,
    k: i32,
    n: u32,
    check_reserve: bool,
) -> Result<Option<ExtentRange>, SiftError> {
    let nclasses = SIFT_FSM_NCLASSES as i32;
    let start = if k == nclasses {
        host.extend_high_water(n)?
    } else {
        match carve_free(host, k, n)? {
            Some(s) => s,
            None => return Ok(None),
        }
    };
    if check_reserve && (k == nclasses || !host.is_shared()) && host.below_reserve()? {
        host.grow_meta()?;
    }
    Ok(Some(ExtentRange::new(BlockNo::new(start), n)?))
}

/// Single-extent allocation under `FsmCtx` (`alloc_locked` in `fsm.c`).
pub fn alloc_locked_flow<H: FsmAllocHost>(
    host: &H,
    nblocks: u32,
) -> Result<ExtentRange, SiftError> {
    host.check_interrupts()?;
    let cls = class_ceil(nblocks)? as i32;
    let (k, _, _) = find_class_ex(host, cls)?;
    if let Some(ext) = take_extent_ex(host, k, nblocks, true)? {
        return Ok(ext);
    }
    host.ctx_exclusive()?;
    let (k2, _, _) = find_class_ex(host, cls)?;
    take_extent_ex(host, k2, nblocks, true)?.ok_or_else(|| SiftError::CorruptIndex {
        msg: "A free run disappeared while the allocator held it exclusively.".to_owned(),
        detail: String::new(),
    })
}

/// Reused-only allocation without extending EOF (`sift_fsm_alloc_reused_locked` in `fsm.c`).
pub fn alloc_reused_locked_flow<H: FsmAllocHost>(
    host: &H,
    want_blocks: u32,
) -> Result<Option<ExtentRange>, SiftError> {
    let cls = class_ceil(want_blocks)? as i32;
    let (k, _, _) = find_class_ex(host, cls)?;
    if k < SIFT_FSM_NCLASSES as i32
        && let Some(start) = carve_free(host, k, want_blocks)?
    {
        return Ok(Some(ExtentRange::new(BlockNo::new(start), want_blocks)?));
    }
    let floor = class_floor(u64::from(want_blocks)) as i32;
    for ck in (0..=floor).rev() {
        if let Some(start) = host.pop_class(ck)? {
            return Ok(Some(ExtentRange::new(
                BlockNo::new(start),
                class_blocks(ck as usize),
            )?));
        }
    }
    Ok(None)
}

/// Allocates `npages` strictly below `max_blk` in at most `max_extents` runs, rolling back
/// on failure (`alloc_below_cb` in `fsm.c`).
pub fn alloc_below_flow<H: FsmAllocHost>(
    host: &H,
    mut npages: u64,
    max_blk: u32,
    one_run: bool,
    max_extents: usize,
) -> Result<Vec<ExtentRange>, SiftError> {
    host.reclaim_locked()?;
    let mut out: Vec<ExtentRange> = Vec::new();
    while npages > 0 {
        let found = if out.len() == max_extents {
            None
        } else {
            host.find_below(npages, max_blk, one_run, max_extents - out.len() == 1)?
        };
        let Some((take, from)) = found else {
            for e in out.drain(..) {
                push_free_run_loop(host, e.start.as_u32(), e.nblocks)?;
            }
            return Ok(Vec::new());
        };
        let Some(start) = carve_free(host, from, take)? else {
            for e in out.drain(..) {
                push_free_run_loop(host, e.start.as_u32(), e.nblocks)?;
            }
            return Ok(Vec::new());
        };
        out.push(ExtentRange::new(BlockNo::new(start), take)?);
        npages -= u64::from(take);
    }
    Ok(out)
}

/// Allocates a multi-extent stream of `nblocks` in chunks of at most `chunk` blocks
/// (`alloc_stream_cb` in `fsm.c`), invoking `on_extent` after each allocated extent so
/// caller-owned output arrays remain crash-consistent across errors.
pub fn alloc_stream_flow<H: FsmAllocHost>(
    host: &H,
    mut nblocks: u64,
    chunk: u32,
    max_remaining: usize,
    mut on_extent: impl FnMut(ExtentRange),
) -> Result<(), SiftError> {
    let nclasses = SIFT_FSM_NCLASSES as i32;
    let mut emitted = 0usize;
    while nblocks > 0 {
        let want_u64 = nblocks.min(u64::from(chunk));
        let mut want = want_u64 as u32;
        let later =
            (max_remaining.saturating_sub(emitted + 1) as u64).saturating_mul(u64::from(chunk));
        let minimum = if nblocks > later {
            (nblocks - later) as u32
        } else {
            1
        };
        let cls = class_ceil(want)? as i32;
        let (mut k, reusable, below_reserve) = find_class_ex(host, cls)?;
        host.check_interrupts()?;
        if k == nclasses
            && reusable > 0
            && let Some((small, from_k)) = host.reuse_class(nblocks, minimum, cls)?
        {
            want = class_blocks(small as usize);
            k = from_k;
        }
        if k == nclasses && host.is_shared() {
            host.ctx_exclusive()?;
            continue;
        }
        let Some(ext) = take_extent_ex(host, k, want, below_reserve || k != nclasses)? else {
            if !host.is_shared() {
                return Err(SiftError::CorruptIndex {
                    msg: "A free run disappeared while the allocator held it exclusively."
                        .to_owned(),
                    detail: String::new(),
                });
            }
            host.ctx_exclusive()?;
            continue;
        };
        on_extent(ext);
        nblocks -= u64::from(want);
        emitted += 1;
    }
    Ok(())
}

/// Validates stream capacity (`sift_fsm_alloc_stream_into` in `fsm.c`).
pub fn check_stream_capacity(
    nblocks: u64,
    chunk: u32,
    max_remaining: i32,
    max_total: i32,
) -> Result<(), SiftError> {
    if max_remaining < 0 || nblocks > (max_remaining as u64).saturating_mul(u64::from(chunk)) {
        return Err(SiftError::limit(
            format!("sift: a stream of {nblocks} blocks in at most {max_total} extents"),
            "Write the stream in several parts.",
        ));
    }
    Ok(())
}

/// Splits a release count `n` into `SIFT_FSM_QUEUE_CAP`-bounded batches (`release_loop` in `fsm.c`).
pub fn release_batch_chunks(mut n: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while n > 0 {
        let take = n.min(SIFT_FSM_QUEUE_CAP);
        out.push((off, take));
        off += take;
        n -= take;
    }
    out
}

/// Host callbacks for metadata reserve growth & single metadata page allocation (`slab.c`).
pub trait MetaGrowHost {
    fn check_interrupts(&self) -> Result<(), SiftError>;
    fn is_in_reclaim(&self) -> bool;
    fn set_in_reclaim(&self, v: bool);
    fn keep_empty(&self) -> bool;
    fn meta_move_active(&self) -> bool;
    fn ctx_exclusive(&self) -> Result<(), SiftError>;
    fn meta_take(&self) -> Result<u32, SiftError>;
    fn reclaim_struct_batch(&self, max_pages: u32) -> Result<u64, SiftError>;
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError>;
    fn below_reserve(&self) -> Result<bool, SiftError>;
    fn below_grow_reserve(&self) -> Result<bool, SiftError>;
    fn has_queued(&self) -> Result<bool, SiftError>;
    fn reclaim_batch(&self) -> Result<(), SiftError>;
    fn drain_lease_pool_to_slabs(&self) -> Result<(), SiftError>;
    fn claim_slab(&self) -> Result<(), SiftError>;
}

/// Reclaims matured structural pages and optionally recycles empty slabs (`reclaim_struct_for_alloc`).
pub fn reclaim_struct_for_alloc_flow<H: MetaGrowHost>(
    host: &H,
    recycle: bool,
) -> Result<(), SiftError> {
    if host.is_in_reclaim() {
        return Ok(());
    }
    host.set_in_reclaim(true);
    let res = (|| -> Result<(), SiftError> {
        let reclaimed = host.reclaim_struct_batch(SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES)?;
        if recycle && (reclaimed > 0 || host.below_reserve()?) {
            let _ = host.recycle_empty_slabs(SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS)?;
        }
        Ok(())
    })();
    host.set_in_reclaim(false);
    res
}

/// Grows the metadata slab reserve (`sift_fsm_grow_meta` in `slab.c`).
pub fn grow_meta_flow<H: MetaGrowHost>(host: &H) -> Result<(), SiftError> {
    host.ctx_exclusive()?;
    let recycle = !host.keep_empty() && !host.meta_move_active();
    reclaim_struct_for_alloc_flow(host, recycle)?;
    if !host.is_in_reclaim() && host.has_queued()? {
        host.reclaim_batch()?;
    }
    if host.below_grow_reserve()? {
        host.drain_lease_pool_to_slabs()?;
        if host.below_grow_reserve()? {
            host.claim_slab()?;
        }
    }
    Ok(())
}

/// Allocates one metadata page, escalating to structural reclaim + exclusive growth if needed
/// (`sift_fsm_alloc_meta_page_try` + `alloc_meta_locked` in `slab.c`).
/// Returns `(blkno, grew)`.
pub fn alloc_meta_page_flow<H: MetaGrowHost>(host: &H) -> Result<(u32, bool), SiftError> {
    let mut blk = host.meta_take()?;
    if blk != INVALID_BLK {
        return Ok((blk, false));
    }
    reclaim_struct_for_alloc_flow(host, false)?;
    blk = host.meta_take()?;
    if blk != INVALID_BLK {
        return Ok((blk, false));
    }
    let moving = host.meta_move_active();
    host.ctx_exclusive()?;
    let grew = !moving && host.below_reserve()?;
    if grew {
        grow_meta_flow(host)?;
    }
    host.check_interrupts()?;
    blk = host.meta_take()?;
    if blk == INVALID_BLK {
        grow_meta_flow(host)?;
        blk = host.meta_take()?;
        if blk == INVALID_BLK {
            return Err(SiftError::CorruptIndex {
                msg: "The allocator could not take a metadata page after growing its reserve."
                    .to_owned(),
                detail: String::new(),
            });
        }
    }
    Ok((blk, grew))
}

/// Flips a block's free bit in a slab and updates `has_free_bits`/`has_partial_bits`
/// (`flip` in `chain.c`).
pub fn slab_flip_and_update_dir_bits(
    slab: &mut crate::wire::SiftFsmSlab,
    blk: BlockNo,
    free: bool,
    chain_host: bool,
    k: usize,
    has_free_bits: &mut [u64],
    has_partial_bits: &mut [u64],
    lowest_free: &mut i32,
    lowest_partial: &mut i32,
) -> Result<(), SiftError> {
    use crate::slab::{bitmap_set_lowest, slab_flip_checked, slab_has_free, slab_is_partial};

    slab_flip_checked(slab, blk, free)?;
    let hf = free || slab_has_free(slab);
    let hp = hf && slab_is_partial(slab, chain_host);
    bitmap_set_lowest(has_free_bits, lowest_free, k, hf);
    bitmap_set_lowest(has_partial_bits, lowest_partial, k, hp);
    Ok(())
}

/// Host callbacks for `sift_fsm_reclaim_batch` and `reclaim_head` (`reclaim.c`).
pub trait ReclaimBatchHost {
    fn check_interrupts(&self) -> Result<(), SiftError>;
    fn is_in_reclaim(&self) -> bool;
    fn is_reclaimed_batch(&self) -> bool;
    fn keep_empty(&self) -> bool;
    fn set_in_reclaim(&self, v: bool);
    fn set_reclaimed_batch(&self, v: bool);
    fn ctx_exclusive(&self) -> Result<(), SiftError>;
    /// Inspects root + head LSN; returns `0` = break, `1` = run full repack, `2` = selected head ready (`head_blk`, `lag`).
    fn inspect_and_select_head(&self, promoted: i32) -> Result<(i32, u32, u64), SiftError>;
    fn reclaim_head(&self, head: u32, lag: u64, promoted: &mut i32) -> Result<bool, SiftError>;
    fn repack_reclaim(&self) -> Result<(), SiftError>;
    fn recycle_empty_slabs(&self, limit: u32) -> Result<u32, SiftError>;
}

pub const RECLAIM_BATCH_EXTENTS: i32 = 512;

/// Orchestrates `sift_fsm_reclaim_batch` (`reclaim.c`) in safe Rust.
pub fn reclaim_batch_flow<H: ReclaimBatchHost>(host: &H) -> Result<(), SiftError> {
    if host.is_in_reclaim() || host.is_reclaimed_batch() {
        return Ok(());
    }
    host.set_in_reclaim(true);
    let res = (|| -> Result<(), SiftError> {
        host.ctx_exclusive()?;
        host.set_reclaimed_batch(true);
        let mut promoted = 0i32;
        while promoted < RECLAIM_BATCH_EXTENTS {
            host.check_interrupts()?;
            let (action, head, lag) = host.inspect_and_select_head(promoted)?;
            match action {
                0 => break,
                2 => {
                    if !host.reclaim_head(head, lag, &mut promoted)? {
                        break;
                    }
                    continue;
                }
                _ => {
                    host.repack_reclaim()?;
                    break;
                }
            }
        }
        if !host.keep_empty() {
            let _ = host.recycle_empty_slabs(RECLAIM_BATCH_EXTENTS as u32)?;
        }
        Ok(())
    })();
    host.set_in_reclaim(false);
    res
}

/// Host callbacks for `sift_fsm_reclaim_struct_batch` (`struct_queue.c`).
pub trait StructReclaimHost {
    fn ctx_exclusive(&self) -> Result<(), SiftError>;
    fn claim_slab(&self) -> Result<(), SiftError>;
    fn prepare_replay_fence(&self, set_head_cap: bool) -> Result<bool, SiftError>;
    /// Runs one `reclaim_head` step; returns `(drained_or_unlinked, need_cap)`.
    fn reclaim_head_step(
        &self,
        limit: u32,
        floor: u64,
        replayed: u64,
        drain: bool,
    ) -> Result<(u32, bool), SiftError>;
}

/// Orchestrates `sift_fsm_reclaim_struct_batch` (`struct_queue.c`) in safe Rust.
pub fn reclaim_struct_batch_flow<H: StructReclaimHost>(
    host: &H,
    max_pages: u32,
    floor: u64,
    replayed: u64,
    need_fence_spill: bool,
) -> Result<u64, SiftError> {
    if floor == 0 {
        return Ok(0);
    }
    if replayed != u64::MAX && need_fence_spill && !host.prepare_replay_fence(false)? {
        host.ctx_exclusive()?;
        host.claim_slab()?;
        if !host.prepare_replay_fence(false)? {
            return Err(SiftError::Invariant {
                msg: "claiming a slab makes room for the structural replay fence".to_owned(),
            });
        }
    }
    let drain = max_pages == u32::MAX;
    let mut freed = 0u64;
    while freed < u64::from(max_pages) {
        let limit = (u64::from(max_pages) - freed) as u32;
        let (n, need_cap) = host.reclaim_head_step(limit, floor, replayed, drain)?;
        if need_cap {
            host.ctx_exclusive()?;
            let _ = host.prepare_replay_fence(true)?;
            continue;
        }
        if n == 0 {
            break;
        }
        freed += u64::from(n);
    }
    Ok(freed)
}

/// Spills one slab from `root_buf` into an existing chain page (`existing_chain_buf`) or
/// creates a new chain page image in `new_chain_buf` (`sift_fsm_spill_root_slab` in `chain.c`).
///
/// Returns `Ok(None)` if no spill is needed (`nslabs <= capacity`), `Ok(Some(0))` if no
/// spillable slab exists, `Ok(Some(1))` if moved into `existing_chain_buf`, or
/// `Ok(Some(new_chain_blk))` if formatted into `new_chain_buf` (caller writes `new_chain_blk`).
pub fn plan_spill_root_slab_on_pages(
    root_buf: &mut [u8; sift_f2_wire::page::BLCKSZ],
    existing_chain_buf: Option<&mut [u8; sift_f2_wire::page::BLCKSZ]>,
    existing_chain_blk: u32,
    new_chain_buf: &mut [u8; sift_f2_wire::page::BLCKSZ],
    capacity: usize,
) -> Result<Option<(u32, u32)>, SiftError> {
    use crate::pages::{FsmChainPage, FsmRootPage};
    use crate::slab::slab_table_insert;
    use crate::wire::SIFT_FSM_CHAIN_SLABS;

    let mut root = FsmRootPage::decode(root_buf)?;
    if root.slabs.len() <= capacity {
        return Ok(None);
    }
    let mut at = root.slabs.len() - 1;
    if let Some(cbuf) = existing_chain_buf {
        let mut cp = FsmChainPage::decode(BlockNo::new(existing_chain_blk), cbuf)?;
        if cp.slabs.len() < SIFT_FSM_CHAIN_SLABS {
            let slab = root.slabs.remove(at);
            slab_table_insert(&mut cp.slabs, slab);
            cp.encode_into(cbuf, false)?;
            root.chain_stamp = root.chain_stamp.wrapping_add(1);
            root.encode_into(root_buf, false)?;
            return Ok(Some((1, 0)));
        }
    }
    while at > 0 && (root.slabs[at].free[0] & 1) == 0 {
        at -= 1;
    }
    if at == 0 {
        return Ok(Some((0, 0)));
    }
    let mut slab = root.slabs.remove(at);
    let blk = slab.start;
    slab.free[0] &= !1u64;
    root.meta.meta_free_count = root.meta.meta_free_count.saturating_sub(1);
    let cp = FsmChainPage {
        chain: root.chain,
        slabs: vec![slab],
    };
    cp.encode_into(new_chain_buf, true)?;
    root.chain = blk;
    root.chain_stamp = root.chain_stamp.wrapping_add(1);
    root.encode_into(root_buf, false)?;
    Ok(Some((2, blk)))
}

fn read_root_via<H: Host>(host: &H, rel: RelHandle) -> Result<FsmRootPage, SiftError> {
    let mut buf = [0u8; BLCKSZ];
    host.read_page(rel, SIFT_FSM_BLKNO, &mut buf)?;
    FsmRootPage::decode(&buf)
}

fn peek_all_lowest_via<H: Host>(
    host: &H,
    rel: RelHandle,
    root: &FsmRootPage,
    from_cls: usize,
) -> Result<[u32; SIFT_FSM_NCLASSES], SiftError> {
    let mut starts = [INVALID_BLK; SIFT_FSM_NCLASSES];
    let mut page_buf = [0u8; BLCKSZ];
    for (k, slot) in starts.iter_mut().enumerate().skip(from_cls) {
        let head = root.meta.class_head[k];
        if head == INVALID_BLK || root.meta.class_free_extents[k] == 0 {
            continue;
        }
        host.read_page(rel, head, &mut page_buf)?;
        let lp = FsmListPage::decode(&page_buf, k as u16)?;
        if let Some(last) = lp.entries.last() {
            *slot = last.start;
        }
    }
    Ok(starts)
}

/// Reads Block 1 + head list pages via `Host` to choose the best free class (`lowest_class`).
pub fn read_lowest_class_via<H: Host>(
    host: &H,
    rel: RelHandle,
    cls: usize,
    best_fit: bool,
) -> Result<BestClassInfo, SiftError> {
    let root = read_root_via(host, rel)?;
    let starts = peek_all_lowest_via(host, rel, &root, cls)?;
    let id = choose_lowest_class(cls, best_fit, &starts) as i32;
    let queued = root.meta.quarantine_head != INVALID_BLK;
    let struct_pending = root.struct_queue.blocks > 0;
    let reusable = root.meta.reusable_blocks();
    let may_recycle = root_may_recycle(&root);
    let below_reserve = meta_below_reserve(&root);
    Ok(BestClassInfo {
        id,
        queued,
        struct_pending,
        may_recycle,
        below_reserve,
        reusable,
    })
}

/// Reads Block 1 + head list pages via `Host` to choose a reuse class (`reuse_class`).
pub fn read_reuse_class_via<H: Host>(
    host: &H,
    rel: RelHandle,
    nblocks: u64,
    minimum: u32,
    cls: usize,
    best_fit: bool,
) -> Result<Option<(i32, i32)>, SiftError> {
    let root = read_root_via(host, rel)?;
    let starts = peek_all_lowest_via(host, rel, &root, 0)?;
    let res = choose_reuse_class(
        nblocks,
        minimum,
        cls,
        root.meta.reusable_blocks(),
        best_fit,
        &starts,
    );
    Ok(res.map(|(small, from)| (small as i32, from as i32)))
}

/// Reads Block 1 + head list pages via `Host` to choose a free run below `max_blk` (`find_below`).
pub fn read_find_below_via<H: Host>(
    host: &H,
    rel: RelHandle,
    npages: u64,
    max_blk: u32,
    one_run: bool,
    last: bool,
) -> Result<Option<(u32, i32)>, SiftError> {
    let root = read_root_via(host, rel)?;
    let starts = peek_all_lowest_via(host, rel, &root, 0)?;
    Ok(choose_below_extent(npages, max_blk, one_run, last, &starts).map(|(t, f)| (t, f as i32)))
}

/// Reads Block 1 via `Host` to evaluate `sift_fsm_meta_has_spare`, `below_reserve`,
/// `below_grow_reserve`, and `queued` (`slab.c`).
pub fn read_meta_flags_via<H: Host>(
    host: &H,
    rel: RelHandle,
) -> Result<(bool, bool, bool, bool), SiftError> {
    let root = read_root_via(host, rel)?;
    let has_spare = root.meta.meta_free_count > meta_reserve(root.slabs.len() as u32);
    let below_res = meta_below_reserve(&root);
    let below_grow = root.meta.meta_free_count < SIFT_FSM_META_GROW_RESERVE;
    let has_queued = root.meta.quarantine_extents > 0;
    Ok((has_spare, below_res, below_grow, has_queued))
}

/// Reads Block 1 + structural queue tail via `Host` (`struct_release_room` in `struct_queue.c`).
pub fn read_struct_release_room_via<H: Host>(
    host: &H,
    rel: RelHandle,
    n: usize,
    check_pressure: bool,
) -> Result<bool, SiftError> {
    let root = read_root_via(host, rel)?;
    if check_pressure
        && root.struct_queue.blocks.saturating_add(n as u64) > u64::from(SIFT_FSM_POOL_SPAN)
    {
        return Ok(false);
    }
    let tail = root.struct_queue.tail;
    if tail == INVALID_BLK {
        return Ok(false);
    }
    let mut page_buf = [0u8; BLCKSZ];
    host.read_page(rel, tail, &mut page_buf)?;
    let lp = FsmListPage::decode(&page_buf, SIFT_FSM_CLASS_STRUCT_Q)?;
    Ok(lp.entries.len() + n <= SIFT_FSM_PAGE_CAP)
}

/// Reads Block 1 + quarantine head via `Host` (`sift_fsm_release_room` in `reclaim.c`).
pub fn read_queue_release_room_via<H: Host>(
    host: &H,
    rel: RelHandle,
    n: usize,
) -> Result<bool, SiftError> {
    let root = read_root_via(host, rel)?;
    let head = root.meta.quarantine_head;
    if head == INVALID_BLK {
        if root.meta.quarantine_tail != INVALID_BLK {
            return Err(SiftError::CorruptIndex {
                msg: "The quarantine has a tail without a head.".to_owned(),
                detail: String::new(),
            });
        }
        return Ok(false);
    }
    let mut page_buf = [0u8; BLCKSZ];
    host.read_page(rel, head, &mut page_buf)?;
    crate::repack::queue_head_has_room(&page_buf, n)
}

/// Picks `(owner_blk, slab_idx, new_hint_blk)` for `sift_fsm_slab_pick` (`chain.c`), reading
/// chain pages via `read_chain_page` (which checks registered WAL working copies first).
/// Returns `Ok(None)` when `meta_free_count == 0`, or `Err(CorruptIndex)` if no free slab exists.
pub fn pick_free_slab_owner(
    root_buf: &[u8; BLCKSZ],
    prefer_partial: bool,
    skip_hint: u32,
    mut read_chain_page: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
) -> Result<Option<(u32, usize, u32)>, SiftError> {
    use crate::pages::FsmChainPage;
    use crate::slab::table_first_free;
    use crate::wire::{
        SIFT_FSM_SLAB_ARRAY_OFF, SIFT_FSM_SLAB_SIZE, SIFT_FSM_SLABS_OFF, SiftFsmSlab, le_u32,
    };
    use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;

    // Decode root slabs directly without verifying root CRC (caller may hold unsealed in-flight root).
    let payload = &root_buf[SIFT_PAGE_DATA_OFFSET..];
    let meta_free = le_u32(
        payload,
        core::mem::offset_of!(crate::wire::SiftFsmMetaPageData, meta_free_count),
    );
    let nslabs = le_u32(payload, SIFT_FSM_SLABS_OFF) as usize;
    let head = le_u32(payload, SIFT_FSM_SLABS_OFF + 4);
    let mut root_slabs = Vec::with_capacity(nslabs);
    for i in 0..nslabs {
        let off = SIFT_FSM_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
        root_slabs.push(SiftFsmSlab::decode(
            &payload[off..off + SIFT_FSM_SLAB_SIZE],
        )?);
    }

    if let Some(at) = table_first_free(&root_slabs, head, false, prefer_partial) {
        return Ok(Some((SIFT_FSM_BLKNO, at, 0)));
    }
    if meta_free == 0 {
        return Ok(None);
    }

    let mut any_chain = 0u32;
    let mut any_chain_at = 0usize;
    if head != 0 {
        let mut skip_next = 0u32;
        if skip_hint != 0 {
            let buf = read_chain_page(skip_hint)?;
            let cp = FsmChainPage::decode(BlockNo::new(skip_hint), &buf)?;
            skip_next = cp.chain;
            if let Some(at) = table_first_free(&cp.slabs, cp.chain, true, prefer_partial) {
                return Ok(Some((skip_hint, at, skip_hint)));
            }
            if prefer_partial && let Some(at) = table_first_free(&cp.slabs, cp.chain, true, false) {
                any_chain = skip_hint;
                any_chain_at = at;
            }
        }
        let mut blk = head;
        while blk != 0 {
            if blk == skip_hint {
                blk = skip_next;
                continue;
            }
            let buf = read_chain_page(blk)?;
            let cp = FsmChainPage::decode(BlockNo::new(blk), &buf)?;
            if let Some(at) = table_first_free(&cp.slabs, cp.chain, true, prefer_partial) {
                return Ok(Some((blk, at, blk)));
            }
            if prefer_partial
                && any_chain == 0
                && let Some(at) = table_first_free(&cp.slabs, cp.chain, true, false)
            {
                any_chain = blk;
                any_chain_at = at;
            }
            blk = cp.chain;
        }
        if prefer_partial {
            if let Some(at) = table_first_free(&root_slabs, head, false, false) {
                return Ok(Some((SIFT_FSM_BLKNO, at, 0)));
            }
            if any_chain != 0 {
                return Ok(Some((any_chain, any_chain_at, any_chain)));
            }
        }
    } else if prefer_partial && let Some(at) = table_first_free(&root_slabs, head, false, false) {
        return Ok(Some((SIFT_FSM_BLKNO, at, 0)));
    }

    Err(SiftError::CorruptIndex {
        msg: "The allocator counts free metadata blocks but no slab has one.".to_owned(),
        detail: String::new(),
    })
}

/// Validates that none of the unpublished blocks or extents being released overlap any
/// currently free, queued, or structural extent in the allocator (`check_owner` in `release.c`).
pub fn check_release_owner_via<H: Host>(
    host: &H,
    rel: RelHandle,
    single_blocks: bool,
    blocks: &[u32],
    extents: &[(u32, u32)],
    check_unheld: bool,
) -> Result<(), SiftError> {
    use crate::coalesce::{release_guard_check_batch, release_guard_check_unheld};
    use crate::repack::walk_list_pages;
    use crate::wire::{SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q};

    let ranges: Vec<ExtentRange> = if single_blocks {
        blocks
            .iter()
            .map(|&b| ExtentRange::single(BlockNo::new(b)))
            .collect::<Result<_, _>>()?
    } else {
        extents
            .iter()
            .map(|&(s, n)| ExtentRange::new(BlockNo::new(s), n))
            .collect::<Result<_, _>>()?
    };
    release_guard_check_batch(&ranges)?;
    if !check_unheld {
        return Ok(());
    }
    let root = read_root_via(host, rel)?;
    let max_steps = u32::MAX as usize;
    let mut held: Vec<ExtentRange> = Vec::new();
    let mut read_pg = |blk: u32| -> Result<[u8; BLCKSZ], SiftError> {
        let mut buf = [0u8; BLCKSZ];
        host.read_page(rel, blk, &mut buf)?;
        Ok(buf)
    };
    let mut chk = || -> Result<(), SiftError> {
        if host.interrupt_pending() {
            host.check_interrupts_slow()?;
        }
        Ok(())
    };
    let mut lists: Vec<(u32, u16)> = (0..SIFT_FSM_NCLASSES)
        .map(|k| (root.meta.class_head[k], k as u16))
        .collect();
    lists.push((root.meta.quarantine_head, SIFT_FSM_CLASS_QUEUE));
    lists.push((root.struct_queue.head, SIFT_FSM_CLASS_STRUCT_Q));
    for (head, cls) in lists {
        let (_, exts, _) = walk_list_pages(head, cls, max_steps, &mut read_pg, &mut chk)?;
        for e in exts {
            held.push(ExtentRange::new(BlockNo::new(e.start), e.nblocks)?);
        }
    }
    release_guard_check_unheld(&ranges, &held)
}
