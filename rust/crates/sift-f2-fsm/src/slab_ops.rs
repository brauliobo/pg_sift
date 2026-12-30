//! Safe Rust state machines for slab recycling, suffix trimming, host-page relocation,
//! sparse list-page rehoming, meta-pool dry tracking, and slab bitmap updates
//! (`src/core/f2/fsm/{slab_reclaim.c,slab.c,chain.c,fsm.c}`).

use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::pages::{FsmChainPage, FsmRootPage};
use crate::slab::{
    SlabDirectory, meta_reserve, slab_all_free, slab_first_free, slab_flip_checked,
    slab_table_find, slab_used_count, slab_used_prefix,
};
use crate::slab_reclaim::{
    EmptySlabVictim, HostMovePlan, SuffixTrimVictim, build_relocated_chain_page, plan_empty_slabs,
    plan_sparse_repack_floor, plan_suffix_trims,
};
use crate::sweep::RelLocator;
use crate::wire::{
    SIFT_FSM_CLASS_QUEUE, SIFT_FSM_CLASS_STRUCT_Q, SIFT_FSM_KEEP_SLABS, SIFT_FSM_META_GROW_RESERVE,
    SIFT_FSM_META_RESERVE, SIFT_FSM_REHOME_SLACK, SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmSlab,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Outcome of validating and mutating page buffers for one empty-slab drop.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EmptyDropMutation {
    pub accepted: bool,
    pub at_end: bool,
    pub clear_chain_flag: bool,
    pub new_hw: u32,
    pub nblocks: u32,
}

struct VictimOwner {
    root: FsmRootPage,
    owner_is_root: bool,
    owner_chain: Option<FsmChainPage>,
    at: usize,
    slab: SiftFsmSlab,
}

fn load_victim_owner(
    root_buf: &[u8; BLCKSZ],
    owner_buf: Option<&[u8; BLCKSZ]>,
    owner_blk: BlockNo,
    start: BlockNo,
) -> Result<Option<VictimOwner>, SiftError> {
    let root = FsmRootPage::decode(root_buf)?;
    let owner_is_root = owner_blk.as_u32() == SIFT_FSM_BLKNO;
    let owner_chain = match owner_buf {
        Some(buf) if !owner_is_root => Some(FsmChainPage::decode(owner_blk, buf)?),
        _ => None,
    };
    let slabs = match &owner_chain {
        Some(cp) => cp.slabs.as_slice(),
        None => root.slabs.as_slice(),
    };
    let Some(at) = slab_table_find(slabs, start) else {
        return Ok(None);
    };
    let slab = slabs[at];
    Ok(Some(VictimOwner {
        root,
        owner_is_root,
        owner_chain,
        at,
        slab,
    }))
}

/// Validates and applies one planned empty-slab drop directly to `root_buf` and optional
/// `owner_buf` / `prev_buf` (`exec_empty_victim_fn` in `slab_reclaim.c`).
pub fn apply_empty_victim_on_pages(
    root_buf: &mut [u8; BLCKSZ],
    owner_buf: Option<&mut [u8; BLCKSZ]>,
    prev_buf: Option<&mut [u8; BLCKSZ]>,
    victim: &EmptySlabVictim,
    hw: u32,
    truncating: bool,
) -> Result<EmptyDropMutation, SiftError> {
    let Some(vo) = load_victim_owner(
        root_buf,
        owner_buf.as_deref(),
        victim.owner_blk,
        victim.start,
    )?
    else {
        return Ok(EmptyDropMutation::default());
    };
    let (mut root, owner_is_root, mut owner_chain, at, slab) =
        (vo.root, vo.owner_is_root, vo.owner_chain, vo.at, vo.slab);
    let nslabs = owner_chain
        .as_ref()
        .map_or(root.slabs.len(), |cp| cp.slabs.len());
    if slab.nblocks != victim.nblocks {
        return Ok(EmptyDropMutation::default());
    }

    let lone = !owner_is_root && nslabs == 1 && slab_used_count(&slab) == 1;
    let loss = if lone {
        victim.nblocks.saturating_sub(1)
    } else {
        victim.nblocks
    };
    let at_end = victim.start.as_u32().saturating_add(victim.nblocks) == hw;
    let need = if at_end {
        0
    } else {
        victim.nblocks.count_ones()
    };
    let reserve = if truncating {
        if !owner_is_root && at_end {
            0
        } else {
            SIFT_FSM_REHOME_SLACK
        }
    } else {
        meta_reserve(victim.nslabs_after)
    };

    if lone != victim.lone_host
        || (!slab_all_free(&slab) && !lone)
        || root.meta.meta_free_count < loss.saturating_add(need).saturating_add(reserve)
    {
        return Ok(EmptyDropMutation::default());
    }

    let mut clear_chain_flag = false;
    if lone {
        let next = owner_chain.as_ref().map_or(0, |cp| cp.chain);
        if victim.prev_blk.as_u32() == SIFT_FSM_BLKNO {
            if root.chain != victim.owner_blk.as_u32() {
                return Ok(EmptyDropMutation::default());
            }
            root.chain = next;
        } else if let Some(pbuf) = prev_buf {
            let mut pcp = FsmChainPage::decode(victim.prev_blk, pbuf)?;
            if pcp.chain != victim.owner_blk.as_u32() {
                return Ok(EmptyDropMutation::default());
            }
            pcp.chain = next;
            pcp.encode_into(pbuf, false)?;
        } else {
            return Ok(EmptyDropMutation::default());
        }
        clear_chain_flag = root.chain == 0;
    } else if owner_is_root {
        root.slabs.remove(at);
    } else if let (Some(cp), Some(obuf)) = (owner_chain.as_mut(), owner_buf) {
        cp.slabs.remove(at);
        cp.encode_into(obuf, false)?;
    } else {
        return Ok(EmptyDropMutation::default());
    }

    root.meta.meta_free_count = root.meta.meta_free_count.saturating_sub(loss);
    if !owner_is_root {
        root.chain_stamp = root.chain_stamp.wrapping_add(1);
    }
    root.encode_into(root_buf, false)?;
    Ok(EmptyDropMutation {
        accepted: true,
        at_end,
        clear_chain_flag,
        new_hw: victim.start.as_u32(),
        nblocks: victim.nblocks,
    })
}

/// Outcome of validating and mutating page buffers for one suffix trim.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SuffixTrimMutation {
    pub accepted: bool,
    pub at_end: bool,
    pub new_hw: u32,
    pub trim_start: u32,
    pub trim_nblocks: u32,
}

/// Validates and applies one planned unused-suffix trim directly to `root_buf` and optional
/// `owner_buf` (`exec_suffix_victim_fn` in `slab_reclaim.c`).
pub fn apply_suffix_victim_on_pages(
    root_buf: &mut [u8; BLCKSZ],
    owner_buf: Option<&mut [u8; BLCKSZ]>,
    victim: &SuffixTrimVictim,
    hw: u32,
) -> Result<SuffixTrimMutation, SiftError> {
    let Some(mut vo) = load_victim_owner(
        root_buf,
        owner_buf.as_deref(),
        victim.owner_blk,
        victim.start,
    )?
    else {
        return Ok(SuffixTrimMutation::default());
    };
    let s = vo.slab;
    let trim = victim.old_nblocks.saturating_sub(victim.keep);
    let reserve = meta_reserve(victim.nslabs).saturating_add(SIFT_FSM_META_RESERVE);
    let at_end = victim.start.as_u32().saturating_add(victim.old_nblocks) == hw;
    let list_need = if at_end { 0 } else { trim.count_ones() };

    if s.nblocks != victim.old_nblocks
        || slab_used_prefix(&s) > victim.keep
        || vo.root.meta.meta_free_count < trim.saturating_add(list_need).saturating_add(reserve)
    {
        return Ok(SuffixTrimMutation::default());
    }

    let mutate_slab = |slab: &mut SiftFsmSlab| {
        slab.nblocks = victim.keep;
        for b in victim.keep..victim.old_nblocks {
            slab.free[(b / 64) as usize] &= !(1u64 << (b % 64));
        }
    };

    if vo.owner_is_root {
        mutate_slab(&mut vo.root.slabs[vo.at]);
    } else if let (Some(cp), Some(obuf)) = (vo.owner_chain.as_mut(), owner_buf) {
        mutate_slab(&mut cp.slabs[vo.at]);
        vo.root.chain_stamp = vo.root.chain_stamp.wrapping_add(1);
        cp.encode_into(obuf, false)?;
    } else {
        return Ok(SuffixTrimMutation::default());
    }

    vo.root.meta.meta_free_count = vo.root.meta.meta_free_count.saturating_sub(trim);
    vo.root.encode_into(root_buf, false)?;
    let trim_start = victim.start.as_u32().saturating_add(victim.keep);
    Ok(SuffixTrimMutation {
        accepted: true,
        at_end,
        new_hw: trim_start,
        trim_start,
        trim_nblocks: trim,
    })
}

/// Checks whether a host-move plan is still valid on `owner_buf`, returning `(target_idx, new_blk)`.
pub fn validate_host_move_target(
    owner_buf: &[u8; BLCKSZ],
    plan: &HostMovePlan,
) -> Result<Option<(usize, BlockNo)>, SiftError> {
    let cp = FsmChainPage::decode(plan.owner_blk, owner_buf)?;
    let Some(at) = slab_table_find(&cp.slabs, plan.target_start) else {
        return Ok(None);
    };
    if cp.slabs.len() <= 1
        || slab_used_count(&cp.slabs[0]) != 1
        || at == 0
        || cp.slabs[at].start >= cp.slabs[0].start
    {
        return Ok(None);
    }
    let Some(new_blk) = slab_first_free(&cp.slabs[at]) else {
        return Ok(None);
    };
    Ok(Some((at, new_blk)))
}

/// Applies the relocated chain-page rewrite to `new_page_buf`, `prev_buf` / `root_buf`.
pub fn apply_host_move_on_pages(
    root_buf: &mut [u8; BLCKSZ],
    owner_buf: &[u8; BLCKSZ],
    prev_buf: Option<&mut [u8; BLCKSZ]>,
    new_page_buf: &mut [u8; BLCKSZ],
    plan: &HostMovePlan,
    target_idx: usize,
    new_blk: BlockNo,
) -> Result<bool, SiftError> {
    let mut root = FsmRootPage::decode(root_buf)?;
    let cp = FsmChainPage::decode(plan.owner_blk, owner_buf)?;
    if plan.prev_blk.as_u32() == SIFT_FSM_BLKNO {
        if root.chain != plan.owner_blk.as_u32() {
            return Ok(false);
        }
        root.chain = new_blk.as_u32();
    } else if let Some(pbuf) = prev_buf {
        let mut pcp = FsmChainPage::decode(plan.prev_blk, pbuf)?;
        if pcp.chain != plan.owner_blk.as_u32() {
            return Ok(false);
        }
        pcp.chain = new_blk.as_u32();
        pcp.encode_into(pbuf, false)?;
    } else {
        return Ok(false);
    }
    let new_cp =
        build_relocated_chain_page(&cp.slabs, cp.chain, plan.owner_blk, target_idx, new_blk)?;
    new_cp.encode_into(new_page_buf, true)?;
    root.chain_stamp = root.chain_stamp.wrapping_add(1);
    root.encode_into(root_buf, false)?;
    Ok(true)
}

/// Patches remaining `prev_blk` pointers in an empty-slab plan after a lone host was unlinked.
pub fn patch_plan_prev_after_unlink(plan: &mut [EmptySlabVictim], from_idx: usize) {
    let unlinked_owner = plan[from_idx].owner_blk;
    let unlinked_prev = plan[from_idx].prev_blk;
    for v in plan.iter_mut().skip(from_idx + 1) {
        if v.prev_blk == unlinked_owner {
            v.prev_blk = unlinked_prev;
        }
    }
}

/// Per-relation continuation cursor for online sparse list-page repacking (`SparseScanCursor`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SparseScanCursor {
    pub locator: RelLocator,
    pub root_lsn: u64,
    pub floor: u32,
    pub cls: i32,
    pub skip: u32,
    pub prev_blk: u32,
    pub next_blk: u32,
    pub any_moved: bool,
    pub parked: bool,
}

impl SparseScanCursor {
    pub fn reset(&mut self, floor: u32, parked: bool) {
        self.floor = floor;
        self.cls = 0;
        self.skip = 0;
        self.prev_blk = INVALID_BLK;
        self.next_blk = INVALID_BLK;
        self.any_moved = false;
        self.parked = parked;
    }
}

/// Fixed 16-slot clock cache of per-relation sparse repack cursors (`sparse_cursors[16]`).
#[derive(Clone, Debug, Default)]
pub struct SparseCursorCache {
    slots: [SparseScanCursor; 16],
    clock: usize,
}

impl SparseCursorCache {
    pub const fn new() -> Self {
        Self {
            slots: [SparseScanCursor {
                locator: RelLocator {
                    spc_oid: 0,
                    db_oid: 0,
                    rel_number: 0,
                },
                root_lsn: 0,
                floor: INVALID_BLK,
                cls: 0,
                skip: 0,
                prev_blk: INVALID_BLK,
                next_blk: INVALID_BLK,
                any_moved: false,
                parked: false,
            }; 16],
            clock: 0,
        }
    }

    pub fn get_mut(&mut self, loc: RelLocator) -> &mut SparseScanCursor {
        for i in 0..self.slots.len() {
            if self.slots[i].locator == loc {
                return &mut self.slots[i];
            }
        }
        let idx = self.clock % self.slots.len();
        self.clock = self.clock.wrapping_add(1);
        self.slots[idx] = SparseScanCursor {
            locator: loc,
            root_lsn: 0,
            floor: INVALID_BLK,
            cls: 0,
            skip: 0,
            prev_blk: INVALID_BLK,
            next_blk: INVALID_BLK,
            any_moved: false,
            parked: false,
        };
        &mut self.slots[idx]
    }
}

/// Host callbacks for bounded online sparse list-page repacking.
pub trait SparseRehomeHost {
    fn root_lsn(&self) -> Result<u64, SiftError>;
    fn sparse_repack_floor(&self) -> Result<(u32, bool), SiftError>;
    fn list_head(&self, cls: i32) -> Result<u32, SiftError>;
    fn list_next(&self, cls: i32, blk: u32) -> Result<u32, SiftError>;
    fn rehome_list_page(&self, cls: i32, prev: u32, blk: u32) -> Result<u32, SiftError>;
}

/// Bounded online sparse repacking of allocator list pages (`sift_fsm_rehome_sparse_lists`).
///
/// Returns `(moved_pages, scanned_dir)`.
pub fn rehome_sparse_lists<H: SparseRehomeHost>(
    cache: &mut SparseCursorCache,
    loc: RelLocator,
    host: &H,
    max_pages: u32,
    scan_max: u32,
) -> Result<(u32, bool), SiftError> {
    if max_pages == 0 {
        return Ok((0, false));
    }
    let lsn = host.root_lsn()?;
    let cur = cache.get_mut(loc);
    if cur.parked && lsn != 0 && cur.root_lsn == lsn {
        return Ok((0, false));
    }
    let (from, scanned) = host.sparse_repack_floor()?;
    if from == INVALID_BLK {
        cur.reset(INVALID_BLK, true);
        cur.root_lsn = lsn;
        return Ok((0, scanned));
    }
    if cur.parked || cur.floor != from {
        cur.reset(from, false);
    }

    let mut moved = 0u32;
    let mut visited = 0u32;
    let max_cls = i32::from(SIFT_FSM_CLASS_STRUCT_Q);
    while cur.cls <= max_cls && moved < max_pages && visited < scan_max {
        let mut prev = INVALID_BLK;
        let mut blk;
        if cur.next_blk != INVALID_BLK && lsn != 0 && cur.root_lsn == lsn {
            prev = cur.prev_blk;
            blk = cur.next_blk;
        } else {
            if cur.skip >= scan_max {
                cur.skip = 0;
            }
            blk = host.list_head(cur.cls)?;
            let mut skipped = 0u32;
            for _ in 0..cur.skip {
                if blk == INVALID_BLK || visited >= scan_max {
                    break;
                }
                prev = blk;
                blk = host.list_next(cur.cls, blk)?;
                skipped += 1;
                visited += 1;
            }
            cur.skip = skipped;
        }
        while blk != INVALID_BLK && moved < max_pages && visited < scan_max {
            let next = host.list_next(cur.cls, blk)?;
            let at = if blk >= from {
                host.rehome_list_page(cur.cls, prev, blk)?
            } else {
                blk
            };
            visited += 1;
            cur.skip += 1;
            if at != blk {
                moved += 1;
                cur.any_moved = true;
            }
            prev = at;
            blk = next;
        }
        if blk == INVALID_BLK {
            cur.cls += 1;
            cur.skip = 0;
            cur.prev_blk = INVALID_BLK;
            cur.next_blk = INVALID_BLK;
        } else {
            cur.prev_blk = prev;
            cur.next_blk = blk;
        }
    }
    cur.root_lsn = host.root_lsn()?;
    if cur.cls > max_cls {
        let any_moved = cur.any_moved;
        cur.reset(from, !any_moved);
    }
    Ok((moved, scanned))
}

/// True when the FSM root has queued structural pages or recyclable slab space.
pub fn root_needs_struct_or_recycle(root_buf: &[u8; BLCKSZ]) -> Result<bool, SiftError> {
    let root = FsmRootPage::decode(root_buf)?;
    Ok(root.struct_queue.blocks > 0 || crate::slab::root_may_recycle(&root))
}

/// Evaluates `list_head_of` for sparse repacking (`slab_reclaim.c`): for the quarantine class,
/// only single-page queues are eligible for in-place rehoming.
pub fn sparse_list_head_from_root(root_buf: &[u8; BLCKSZ], cls: i32) -> Result<u32, SiftError> {
    let root = FsmRootPage::decode(root_buf)?;
    let head = if cls == i32::from(SIFT_FSM_CLASS_STRUCT_Q) {
        root.struct_queue.head
    } else if cls == i32::from(SIFT_FSM_CLASS_QUEUE) {
        if root.meta.quarantine_head == root.meta.quarantine_tail {
            root.meta.quarantine_head
        } else {
            INVALID_BLK
        }
    } else if cls >= 0 && (cls as usize) < root.meta.class_head.len() {
        root.meta.class_head[cls as usize]
    } else {
        INVALID_BLK
    };
    Ok(head)
}

/// Evaluates `meta_batch_record` reserve & pool-lost policy (`slab.c`).
///
/// Returns `Ok(0)` when spare is below reserve, `Ok(-1)` when blocked by `pool_lost`,
/// or `Ok(take_limit > 0)` when a pool batch window may be taken.
pub fn eval_meta_batch_take(
    root_buf: &[u8; BLCKSZ],
    pool_lost: bool,
    names_all_extents: bool,
    pool_span: u32,
) -> Result<i32, SiftError> {
    let root = FsmRootPage::decode(root_buf)?;
    let spare = root.meta.meta_free_count;
    let reserve = if root.meta.quarantine_extents > 0 || root.struct_queue.blocks > 0 {
        meta_reserve(root.slabs.len() as u32)
    } else {
        SIFT_FSM_META_GROW_RESERVE
    };
    let blocked = pool_lost && root.meta.pool_mask != 0 && names_all_extents;
    if spare <= reserve.saturating_add(1) || blocked {
        return Ok(if blocked { -1 } else { 0 });
    }
    Ok(pool_span.min(spare - reserve - 1) as i32)
}

/// Expands a taken pool `(lo, mask)` window into block numbers (`meta_batch_record` in `slab.c`).
pub fn expand_pool_window(lo: u32, mask: u32, pool_span: u32) -> Vec<u32> {
    let out: Vec<_> = (0..pool_span)
        .filter_map(|i| ((mask & (1u32 << i)) != 0).then(|| lo.saturating_add(i)))
        .collect();
    out
}

/// Flips a single block's free bit in a root or chain page (`slab_set` in `chain.c`).
///
/// Note: `root_buf` may already have unsealed in-flight edits from the enclosing `SiftXlog`
/// record, so this updates the root slab entry and `meta_free_count` without checking or
/// resealing `root_buf`'s CRC (the caller calls `sift_fsm_root_seal` at commit time).
pub fn slab_set_in_page(
    root_buf: &mut [u8; BLCKSZ],
    owner_chain_buf: Option<&mut [u8; BLCKSZ]>,
    owner_blk: BlockNo,
    blk: BlockNo,
    free: bool,
) -> Result<(), SiftError> {
    use crate::wire::{
        SIFT_FSM_SLAB_ARRAY_OFF, SIFT_FSM_SLAB_SIZE, SIFT_FSM_SLABS_OFF, SiftFsmSlab, le_u32,
        put_le_u32,
    };
    use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;

    if let Some(cbuf) = owner_chain_buf {
        let mut cp = FsmChainPage::decode(owner_blk, cbuf)?;
        let Some(at) = slab_table_find(&cp.slabs, blk) else {
            return Err(SiftError::corrupt_index(format!(
                "Block {} is outside its metadata slab.",
                blk.as_u32()
            )));
        };
        slab_flip_checked(&mut cp.slabs[at], blk, free)?;
        cp.encode_into(cbuf, false)?;
    } else {
        let payload = &mut root_buf[SIFT_PAGE_DATA_OFFSET..];
        let nslabs = le_u32(payload, SIFT_FSM_SLABS_OFF) as usize;
        let mut slabs = Vec::with_capacity(nslabs);
        for i in 0..nslabs {
            let off = SIFT_FSM_SLAB_ARRAY_OFF + i * SIFT_FSM_SLAB_SIZE;
            slabs.push(SiftFsmSlab::decode(
                &payload[off..off + SIFT_FSM_SLAB_SIZE],
            )?);
        }
        let Some(at) = slab_table_find(&slabs, blk) else {
            return Err(SiftError::corrupt_index(format!(
                "Block {} is outside its metadata slab.",
                blk.as_u32()
            )));
        };
        slab_flip_checked(&mut slabs[at], blk, free)?;
        let off = SIFT_FSM_SLAB_ARRAY_OFF + at * SIFT_FSM_SLAB_SIZE;
        slabs[at].encode(&mut payload[off..off + SIFT_FSM_SLAB_SIZE])?;
    }
    let payload = &mut root_buf[SIFT_PAGE_DATA_OFFSET..];
    const META_FREE_COUNT_OFF: usize =
        core::mem::offset_of!(crate::wire::SiftFsmMetaPageData, meta_free_count);
    let cur = le_u32(payload, META_FREE_COUNT_OFF);
    let next = if free {
        cur.saturating_add(1)
    } else {
        cur.saturating_sub(1)
    };
    put_le_u32(payload, META_FREE_COUNT_OFF, next);
    Ok(())
}

/// Cached chain slab address bounds per relation (`SlabMemo` in `chain.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SlabAddress {
    pub start: u32,
    pub end: u32,
    pub owner: u32,
}

#[derive(Clone, Debug)]
struct SlabMemoEntry {
    locator: RelLocator,
    head: u32,
    stamp: u64,
    with_free: u32,
    addrs: Vec<SlabAddress>,
}

/// Bounded per-backend cache of chain slab address bounds (`chain_memos` in `chain.c`).
#[derive(Clone, Debug, Default)]
pub struct SlabMemoCache {
    entries: Vec<SlabMemoEntry>,
}

impl SlabMemoCache {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn forget(&mut self, loc: RelLocator) {
        self.entries.retain(|e| e.locator != loc);
    }

    pub fn lookup(&self, loc: RelLocator, head: u32, stamp: u64) -> Option<(&[SlabAddress], u32)> {
        self.entries
            .iter()
            .find(|e| e.locator == loc && e.head == head && e.stamp == stamp)
            .map(|e| (e.addrs.as_slice(), e.with_free))
    }

    pub fn set_with_free(&mut self, loc: RelLocator, head: u32, stamp: u64, blk: u32) {
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.locator == loc && e.head == head && e.stamp == stamp)
        {
            e.with_free = blk;
        }
    }

    pub fn put(&mut self, loc: RelLocator, head: u32, stamp: u64, addrs: Vec<SlabAddress>) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.locator == loc) {
            e.head = head;
            e.stamp = stamp;
            e.with_free = 0;
            e.addrs = addrs;
            return;
        }
        if self.entries.len() >= 64 {
            self.entries.remove(0);
        }
        self.entries.push(SlabMemoEntry {
            locator: loc,
            head,
            stamp,
            with_free: 0,
            addrs,
        });
    }
}

/// Binary searches sorted chain `SlabAddress` entries for `blk` (`slab_owner` in `chain.c`).
pub fn find_slab_owner_in_addrs(addrs: &[SlabAddress], blk: u32) -> Option<u32> {
    let idx = addrs
        .binary_search_by(|a| {
            if blk < a.start {
                core::cmp::Ordering::Greater
            } else if blk >= a.end {
                core::cmp::Ordering::Less
            } else {
                core::cmp::Ordering::Equal
            }
        })
        .ok()?;
    Some(addrs[idx].owner)
}

/// Stamps `retire_epoch = fence` on every live entry of a detached release page, validates
/// page bounds/tail invariants, and updates `next_blk` when `is_queue` (`fence_batch` in
/// `struct_queue.c`). Returns `(nentries, old_next_blk)`.
pub fn stamp_detached_release_page(
    page: &mut [u8; BLCKSZ],
    blk: u32,
    cls: u16,
    left: i32,
    batch_tail: u32,
    fence: u64,
    is_queue: bool,
    new_queue_next: u32,
) -> Result<(u32, u32), SiftError> {
    let mut lp = crate::pages::FsmListPage::decode(page, cls)?;
    let n = lp.entries.len();
    if n == 0 || (n as i32) > left {
        return Err(SiftError::corrupt_index(format!(
            "Invalid detached release page at block {blk}."
        ))
        .with_detail(format!("nentries={n} left={left}")));
    }
    for e in &mut lp.entries {
        e.fence = fence;
    }
    let rem = left - (n as i32);
    let at_end = blk == batch_tail && lp.next_blk == INVALID_BLK;
    if (rem == 0) != at_end {
        return Err(SiftError::corrupt_index(format!(
            "Invalid detached release tail at block {blk}."
        ))
        .with_detail(format!("rem={rem} tail={batch_tail} next={}", lp.next_blk)));
    }
    let old_next = lp.next_blk;
    if is_queue {
        lp.next_blk = new_queue_next;
    }
    lp.encode_into(page, false)?;
    Ok((n as u32, old_next))
}

/// Applies the post-reclaim compaction/bit-51 head-advance step to a structural queue page
/// (`reclaim_head` in `struct_queue.c`).
pub fn advance_struct_head_page(
    page: &mut [u8; BLCKSZ],
    drained: u32,
    allow_head: bool,
) -> Result<(), SiftError> {
    let mut lp = crate::pages::FsmListPage::decode(page, SIFT_FSM_CLASS_STRUCT_Q)?;
    let n = drained as usize;
    if n > lp.entries.len() {
        return Err(
            SiftError::corrupt_index("Structural queue head drained past nentries.")
                .with_detail(format!("drained={n} len={}", lp.entries.len())),
        );
    }
    lp.entries.drain(..n);
    if lp.entries.is_empty() {
        lp.struct_head = 0;
    } else if allow_head {
        lp.struct_head = lp.struct_head.saturating_add(drained);
    } else {
        lp.struct_head = 0;
    }
    lp.encode_into(page, false)?;
    Ok(())
}

/// Backend per-relation dry-pool backoff table (`MetaPoolMisses dry_pools[128]` in `fsm.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct DryPoolSlot {
    locator: RelLocator,
    misses: u32,
    dry: bool,
}

#[derive(Clone, Debug)]
pub struct MetaPoolDryTable {
    slots: [DryPoolSlot; 128],
}

impl Default for MetaPoolDryTable {
    fn default() -> Self {
        Self::new()
    }
}

impl MetaPoolDryTable {
    pub const fn new() -> Self {
        Self {
            slots: [DryPoolSlot {
                locator: RelLocator {
                    spc_oid: 0,
                    db_oid: 0,
                    rel_number: 0,
                },
                misses: 0,
                dry: false,
            }; 128],
        }
    }

    fn slot_idx(loc: RelLocator) -> usize {
        let (_, idx) = loc.tag_and_slot();
        idx % 128
    }

    fn entry_mut(&mut self, loc: RelLocator) -> &mut DryPoolSlot {
        let idx = Self::slot_idx(loc);
        let slot = &mut self.slots[idx];
        if slot.locator != loc {
            *slot = DryPoolSlot {
                locator: loc,
                misses: 0,
                dry: false,
            };
        }
        slot
    }

    pub fn forget(&mut self, loc: RelLocator) {
        let idx = Self::slot_idx(loc);
        if self.slots[idx].locator == loc {
            self.slots[idx] = DryPoolSlot::default();
        }
    }

    pub fn should_try_refill(&mut self, loc: RelLocator, retry_every: u32) -> bool {
        let entry = self.entry_mut(loc);
        if entry.dry {
            entry.misses = entry.misses.wrapping_add(1);
            entry.misses.is_multiple_of(retry_every.max(1))
        } else {
            true
        }
    }

    pub fn set_dry(&mut self, loc: RelLocator, dry: bool) {
        self.entry_mut(loc).dry = dry;
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct OnlineReclaimNegativeSlot {
    locator: RelLocator,
    root_lsn: u64,
    hw: u32,
    valid: bool,
}

/// Fixed 16-slot clock cache of negative online slab-reclaim scans keyed by
/// `(RelLocator, root_lsn, hw)`.
#[derive(Clone, Debug)]
pub struct OnlineReclaimNegativeCache {
    slots: [OnlineReclaimNegativeSlot; 16],
    clock: usize,
}

impl Default for OnlineReclaimNegativeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl OnlineReclaimNegativeCache {
    pub const fn new() -> Self {
        Self {
            slots: [OnlineReclaimNegativeSlot {
                locator: RelLocator {
                    spc_oid: 0,
                    db_oid: 0,
                    rel_number: 0,
                },
                root_lsn: 0,
                hw: 0,
                valid: false,
            }; 16],
            clock: 0,
        }
    }

    pub fn is_clean(&self, loc: RelLocator, root_lsn: u64, hw: u32) -> bool {
        if root_lsn == 0 {
            return false;
        }
        self.slots
            .iter()
            .any(|s| s.valid && s.locator == loc && s.root_lsn == root_lsn && s.hw == hw)
    }

    pub fn record_clean(&mut self, loc: RelLocator, root_lsn: u64, hw: u32) {
        if root_lsn == 0 {
            return;
        }
        for s in &mut self.slots {
            if s.valid && s.locator == loc {
                s.root_lsn = root_lsn;
                s.hw = hw;
                return;
            }
        }
        let idx = self.clock % self.slots.len();
        self.clock = self.clock.wrapping_add(1);
        self.slots[idx] = OnlineReclaimNegativeSlot {
            locator: loc,
            root_lsn,
            hw,
            valid: true,
        };
    }

    pub fn forget(&mut self, loc: RelLocator) {
        for s in &mut self.slots {
            if s.valid && s.locator == loc {
                s.valid = false;
            }
        }
    }
}

/// Coalesced single-pass plan for online slab reclamation (`empty`, `suffix`, `sparse_floor`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OnlineReclaimPlan {
    pub empty: Vec<EmptySlabVictim>,
    pub suffix: Vec<SuffixTrimVictim>,
    pub sparse_floor: Option<BlockNo>,
    pub root_lsn: u64,
    pub scanned: bool,
}

/// Plans online empty-slab drops, suffix trims, and sparse repack floor with at most
/// one `SlabDirectory::load` (0 scans on negative-cache hit or below-reserve root).
#[allow(clippy::too_many_arguments)]
pub fn plan_online_reclaim_coalesced<H: Host>(
    host: &H,
    rel: RelHandle,
    root: &FsmRootPage,
    loc: RelLocator,
    hw: u32,
    empty_cap: usize,
    suffix_cap: usize,
    neg_cache: &OnlineReclaimNegativeCache,
) -> Result<OnlineReclaimPlan, SiftError> {
    let root_lsn = root.page_lsn;
    let root_nslabs = root.slabs.len() as u32;
    if neg_cache.is_clean(loc, root_lsn, hw)
        || root.meta.meta_free_count <= meta_reserve(root_nslabs)
        || (root.chain == 0 && root_nslabs <= 1)
    {
        return Ok(OnlineReclaimPlan {
            empty: Vec::new(),
            suffix: Vec::new(),
            sparse_floor: None,
            root_lsn,
            scanned: false,
        });
    }
    let dir = SlabDirectory::load(host, rel, root, (hw as usize).max(16))?;
    let empty = if empty_cap > 0 && (root.chain != 0 || root_nslabs > SIFT_FSM_KEEP_SLABS) {
        plan_empty_slabs(&dir, root, BlockNo::new(hw), false, empty_cap)
    } else {
        Vec::new()
    };
    let suffix = if suffix_cap > 0
        && (root.chain != 0 || root_nslabs > 1)
        && u64::from(root.meta.meta_free_count)
            >= u64::from(meta_reserve(root_nslabs)) + SIFT_TAIL_SHRINK_MIN_BLOCKS
    {
        plan_suffix_trims(&dir, root, BlockNo::new(hw), suffix_cap)
    } else {
        Vec::new()
    };
    let sparse_floor = if root.chain != 0 || root_nslabs > SIFT_FSM_KEEP_SLABS {
        plan_sparse_repack_floor(&dir, root)
    } else {
        None
    };
    Ok(OnlineReclaimPlan {
        empty,
        suffix,
        sparse_floor,
        root_lsn,
        scanned: true,
    })
}
