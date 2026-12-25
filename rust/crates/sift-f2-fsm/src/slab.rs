//! Checked metadata slab bitmaps, hysteresis reserve (`16`/`8`), and unified
//! `SlabDirectory` across Block 1 + `FSLB` chain (`src/core/f2/fsm/{slab.c,chain.c}`).

use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, Host, RelHandle, SiftError};

use crate::pages::{FsmChainPage, FsmRootPage};
use crate::wire::{
    SIFT_FSM_CHAIN_SLABS, SIFT_FSM_KEEP_SLABS, SIFT_FSM_META_GROW_RESERVE, SIFT_FSM_META_RESERVE,
    SIFT_FSM_META_SLAB, SIFT_FSM_NCLASSES, SIFT_FSM_POOL_SPAN, SIFT_FSM_ROOT_SLABS,
    SIFT_FSM_SLAB_FIRST, SIFT_FSM_SMALL_META_RESERVE, SIFT_FSM_SMALL_SLAB_LIMIT,
    SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmMetaPageData, SiftFsmSlab,
};

/// Initializes a fresh metadata slab descriptor with all `nblocks` bits marked free.
pub fn slab_init(start: BlockNo, nblocks: u32) -> Result<SiftFsmSlab, SiftError> {
    if nblocks == 0 || nblocks > SIFT_FSM_META_SLAB {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid metadata slab size {nblocks}"),
        });
    }
    let mut free = [0u64; 4];
    for b in 0..nblocks {
        free[(b / 64) as usize] |= 1u64 << (b % 64);
    }
    Ok(SiftFsmSlab {
        start: start.as_u32(),
        nblocks,
        free,
    })
}

/// Checked slab bitmap transition: marks `blk` allocated (clears its free bit).
///
/// Returns `Err(SiftError::CorruptIndex)` if `blk` is outside the slab or
/// ALREADY allocated — guaranteeing detection BEFORE WAL commit.
pub fn slab_mark_allocated(slab: &mut SiftFsmSlab, blk: BlockNo) -> Result<(), SiftError> {
    let bit = slab_bit_index(slab, blk)?;
    let word = &mut slab.free[bit / 64];
    let mask = 1u64 << (bit % 64);
    if (*word & mask) == 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Metadata block {} is taken while in use.", blk.as_u32()),
            detail: format!("slab [{}, +{})", slab.start, slab.nblocks),
        });
    }
    *word &= !mask;
    Ok(())
}

/// Checked slab bitmap transition: marks `blk` free (sets its free bit).
///
/// Returns `Err(SiftError::CorruptIndex)` if `blk` is outside the slab or
/// ALREADY free (double-free!) — guaranteeing detection BEFORE WAL commit.
pub fn slab_mark_free(slab: &mut SiftFsmSlab, blk: BlockNo) -> Result<(), SiftError> {
    let bit = slab_bit_index(slab, blk)?;
    let word = &mut slab.free[bit / 64];
    let mask = 1u64 << (bit % 64);
    if (*word & mask) != 0 {
        return Err(SiftError::CorruptIndex {
            msg: format!("Metadata block {} is freed twice.", blk.as_u32()),
            detail: format!("slab [{}, +{})", slab.start, slab.nblocks),
        });
    }
    *word |= mask;
    Ok(())
}

#[inline]
fn slab_bit_index(slab: &SiftFsmSlab, blk: BlockNo) -> Result<usize, SiftError> {
    let raw = blk.as_u32();
    if raw < slab.start || raw - slab.start >= slab.nblocks {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {raw} is outside its metadata slab."),
            detail: format!("slab [{}, +{})", slab.start, slab.nblocks),
        });
    }
    Ok((raw - slab.start) as usize)
}

#[inline]
pub fn slab_contains(slab: &SiftFsmSlab, blk: BlockNo) -> bool {
    let raw = blk.as_u32();
    raw >= slab.start && raw - slab.start < slab.nblocks
}

#[inline]
pub fn slab_is_free(slab: &SiftFsmSlab, blk: BlockNo) -> bool {
    let raw = blk.as_u32();
    if raw < slab.start || raw - slab.start >= slab.nblocks {
        return false;
    }
    let bit = (raw - slab.start) as usize;
    (slab.free[bit / 64] & (1u64 << (bit % 64))) != 0
}

#[inline]
pub fn slab_has_free(slab: &SiftFsmSlab) -> bool {
    slab.free.iter().any(|&w| w != 0)
}

#[inline]
pub fn slab_free_count(slab: &SiftFsmSlab) -> u32 {
    slab.free.iter().map(|w| w.count_ones()).sum()
}

#[inline]
pub fn slab_used_count(slab: &SiftFsmSlab) -> u32 {
    slab.nblocks.saturating_sub(slab_free_count(slab))
}

/// Returns true iff every block in `[0..slab.nblocks)` has its free bit set.
pub fn slab_all_free(slab: &SiftFsmSlab) -> bool {
    let mut w = 0u32;
    while w * 64 < slab.nblocks {
        let bits = (slab.nblocks - w * 64).min(64);
        let want = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        if (slab.free[w as usize] & want) != want {
            return false;
        }
        w += 1;
    }
    true
}

/// First free block in `slab`, or `None` if full.
pub fn slab_first_free(slab: &SiftFsmSlab) -> Option<BlockNo> {
    let mut w = 0u32;
    while w * 64 < slab.nblocks {
        let bits = slab.free[w as usize];
        if bits != 0 {
            let bit = w * 64 + bits.trailing_zeros();
            if bit < slab.nblocks {
                return Some(BlockNo::new(slab.start + bit));
            }
        }
        w += 1;
    }
    None
}

/// Blocks up to and including the last allocated page (`sift_fsm_slab_used_prefix`).
pub fn slab_used_prefix(slab: &SiftFsmSlab) -> u32 {
    let mut end = 0u32;
    for b in 0..slab.nblocks {
        if (slab.free[(b / 64) as usize] & (1u64 << (b % 64))) == 0 {
            end = b + 1;
        }
    }
    end
}

#[inline]
pub fn slab_is_partial(slab: &SiftFsmSlab, chain_host: bool) -> bool {
    let used = slab_used_count(slab);
    let floor_used = u32::from(chain_host);
    used > floor_used && used < slab.nblocks
}

/// Reserve of free metadata blocks (`sift_fsm_meta_reserve`).
#[inline]
pub const fn meta_reserve(nslabs: u32) -> u32 {
    if nslabs <= SIFT_FSM_SMALL_SLAB_LIMIT {
        SIFT_FSM_SMALL_META_RESERVE
    } else {
        SIFT_FSM_META_RESERVE
    }
}

/// True when `meta_free_count < SIFT_FSM_META_GROW_RESERVE` (hysteresis lower bound = 8).
#[inline]
pub const fn meta_below_grow_reserve(meta: &SiftFsmMetaPageData) -> bool {
    meta.meta_free_count < SIFT_FSM_META_GROW_RESERVE
}

/// True when metadata free blocks are below hysteresis grow floor (8) OR below
/// reserve (8/16) while quarantined/structural blocks are pending (`meta_below_reserve`).
#[inline]
pub const fn meta_below_reserve(root: &FsmRootPage) -> bool {
    if root.meta.meta_free_count < SIFT_FSM_META_GROW_RESERVE {
        return true;
    }
    root.meta.meta_free_count < meta_reserve(root.slabs.len() as u32)
        && (root.meta.quarantine_extents > 0 || root.struct_queue.blocks > 0)
}

/// True when root has enough empty/trim candidate space to recycle (`sift_fsm_root_may_recycle`).
#[inline]
pub fn root_may_recycle(root: &FsmRootPage) -> bool {
    let nslabs = root.slabs.len() as u32;
    let reserve = meta_reserve(nslabs);
    ((root.chain != 0 || nslabs > SIFT_FSM_KEEP_SLABS) && root.meta.meta_free_count > reserve)
        || ((root.chain != 0 || nslabs > 1)
            && u64::from(root.meta.meta_free_count)
                >= u64::from(reserve) + SIFT_TAIL_SHRINK_MIN_BLOCKS)
}

/// Size of the next metadata slab (`sift_fsm_next_slab_blocks`).
pub fn next_slab_blocks(slabs: &[SiftFsmSlab]) -> u32 {
    let mut total = 0u32;
    for s in slabs {
        total = total.saturating_add(s.nblocks);
    }
    let next_nslabs = (slabs.len() as u32).saturating_add(1);
    if next_nslabs > SIFT_FSM_SMALL_SLAB_LIMIT {
        total = total.max(meta_reserve(next_nslabs) + 1);
    }
    let mut n = SIFT_FSM_SLAB_FIRST;
    while n < total && n < SIFT_FSM_META_SLAB {
        n *= 2;
    }
    n
}

/// Inserts a slab in ascending `start` order after index 0 (`sift_fsm_slab_insert`).
pub fn slab_table_insert(slabs: &mut Vec<SiftFsmSlab>, slab: SiftFsmSlab) -> usize {
    let mut at = slabs.len();
    while at > 1 && slabs[at - 1].start > slab.start {
        at -= 1;
    }
    slabs.insert(at, slab);
    at
}

/// Finds the slab containing `blk` in a single table (`sift_fsm_table_find`).
pub fn slab_table_find(slabs: &[SiftFsmSlab], blk: BlockNo) -> Option<usize> {
    let raw = blk.as_u32();
    if let Some(first) = slabs.first()
        && raw >= first.start
        && raw - first.start < first.nblocks
    {
        return Some(0);
    }
    let mut lo = 1usize;
    let mut hi = slabs.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let s = &slabs[mid];
        if raw < s.start {
            hi = mid;
        } else if raw >= s.start.saturating_add(s.nblocks) {
            lo = mid + 1;
        } else {
            return Some(mid);
        }
    }
    None
}

/// Finds a slab (after index 0) ending exactly at `end` (`sift_fsm_slab_ending_at`).
pub fn slab_ending_at(slabs: &[SiftFsmSlab], end: BlockNo) -> Option<&SiftFsmSlab> {
    let e = end.as_u32();
    slabs
        .iter()
        .skip(1)
        .find(|s| s.start.saturating_add(s.nblocks) == e)
}

/// Reference locating one slab inside a [`SlabDirectory`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SlabRef {
    pub page_idx: usize,
    pub slab_idx: usize,
}

/// Unified directory over Block 1 root slabs + all `FSLB` chain pages (`SiftFsmSlabDir`).
#[derive(Clone, Debug)]
pub struct SlabDirectory {
    pub page_blks: Vec<BlockNo>,
    pub chain_pages: Vec<FsmChainPage>,
    pub index: Vec<SlabRef>,
    pub chain_dirty: Vec<bool>,
}

impl SlabDirectory {
    /// Loads the complete slab directory starting from `root` and following `FSLB` chain links.
    pub fn load<H: Host>(
        host: &H,
        rel: RelHandle,
        root: &FsmRootPage,
        max_pages: usize,
    ) -> Result<Self, SiftError> {
        let mut page_blks = vec![BlockNo::new(SIFT_FSM_BLKNO)];
        let mut chain_pages = Vec::new();
        let mut cur = root.chain;
        let mut page_buf = [0u8; BLCKSZ];

        while cur != 0 {
            if page_blks.len() > max_pages {
                return Err(SiftError::CorruptIndex {
                    msg: "The chain of metadata slabs loops.".to_owned(),
                    detail: format!("visited > {max_pages} chain pages"),
                });
            }
            let blk = BlockNo::new(cur);
            host.read_page(rel, cur, &mut page_buf)?;
            let cp = FsmChainPage::decode(blk, &page_buf)?;
            cur = cp.chain;
            page_blks.push(blk);
            chain_pages.push(cp);
        }

        let chain_dirty = vec![false; chain_pages.len()];
        let mut dir = Self {
            page_blks,
            chain_pages,
            index: Vec::new(),
            chain_dirty,
        };
        dir.reindex(root);
        Ok(dir)
    }

    pub fn reindex(&mut self, root: &FsmRootPage) {
        let mut entries: Vec<(u32, SlabRef)> = Vec::new();
        for (i, s) in root.slabs.iter().enumerate() {
            entries.push((
                s.start,
                SlabRef {
                    page_idx: 0,
                    slab_idx: i,
                },
            ));
        }
        for (p, cp) in self.chain_pages.iter().enumerate() {
            for (i, s) in cp.slabs.iter().enumerate() {
                entries.push((
                    s.start,
                    SlabRef {
                        page_idx: p + 1,
                        slab_idx: i,
                    },
                ));
            }
        }
        entries.sort_by_key(|(start, _)| *start);
        self.index = entries.into_iter().map(|(_, r)| r).collect();
    }

    #[inline]
    pub fn total_slabs(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub fn npages(&self) -> usize {
        self.page_blks.len()
    }

    #[inline]
    pub fn slab_at<'a>(&'a self, root: &'a FsmRootPage, k: usize) -> &'a SiftFsmSlab {
        let r = self.index[k];
        if r.page_idx == 0 {
            &root.slabs[r.slab_idx]
        } else {
            &self.chain_pages[r.page_idx - 1].slabs[r.slab_idx]
        }
    }

    #[inline]
    pub fn slab_mut<'a>(&'a mut self, root: &'a mut FsmRootPage, k: usize) -> &'a mut SiftFsmSlab {
        let r = self.index[k];
        if r.page_idx == 0 {
            &mut root.slabs[r.slab_idx]
        } else {
            self.chain_dirty[r.page_idx - 1] = true;
            &mut self.chain_pages[r.page_idx - 1].slabs[r.slab_idx]
        }
    }

    #[inline]
    pub fn is_chain_host(&self, k: usize) -> bool {
        let r = self.index[k];
        r.page_idx > 0 && r.slab_idx == 0
    }

    #[inline]
    pub fn is_root_kept(&self, k: usize) -> bool {
        let r = self.index[k];
        r.page_idx == 0 && r.slab_idx < SIFT_FSM_KEEP_SLABS as usize
    }

    #[inline]
    pub fn owner_blk(&self, k: usize) -> BlockNo {
        self.page_blks[self.index[k].page_idx]
    }

    /// `O(log S)` binary search for the sorted slab index containing `blk`.
    pub fn find(&self, root: &FsmRootPage, blk: BlockNo) -> Option<usize> {
        let raw = blk.as_u32();
        let mut lo = 0usize;
        let mut hi = self.index.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let s = self.slab_at(root, mid);
            if raw < s.start {
                hi = mid;
            } else if raw >= s.start.saturating_add(s.nblocks) {
                lo = mid + 1;
            } else {
                return Some(mid);
            }
        }
        None
    }

    fn update_slab_block(
        &mut self,
        root: &mut FsmRootPage,
        blk: BlockNo,
        allocate: bool,
    ) -> Result<BlockNo, SiftError> {
        let k = self
            .find(root, blk)
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: format!(
                    "Block {} is freed or taken as a metadata page and is in no metadata slab.",
                    blk.as_u32()
                ),
                detail: String::new(),
            })?;
        let owner = self.owner_blk(k);
        if allocate {
            slab_mark_allocated(self.slab_mut(root, k), blk)?;
            root.meta.meta_free_count =
                root.meta.meta_free_count.checked_sub(1).ok_or_else(|| {
                    SiftError::CorruptIndex {
                        msg: "FSM meta_free_count underflow on claim".to_owned(),
                        detail: String::new(),
                    }
                })?;
        } else {
            slab_mark_free(self.slab_mut(root, k), blk)?;
            root.meta.meta_free_count =
                root.meta.meta_free_count.checked_add(1).ok_or_else(|| {
                    SiftError::CorruptIndex {
                        msg: "FSM meta_free_count overflow on put".to_owned(),
                        detail: String::new(),
                    }
                })?;
        }
        Ok(owner)
    }

    /// Checked claim of specific metadata block `blk`.
    pub fn claim(&mut self, root: &mut FsmRootPage, blk: BlockNo) -> Result<BlockNo, SiftError> {
        self.update_slab_block(root, blk, true)
    }

    /// Checked return of specific metadata block `blk`.
    pub fn put(&mut self, root: &mut FsmRootPage, blk: BlockNo) -> Result<BlockNo, SiftError> {
        self.update_slab_block(root, blk, false)
    }

    /// Picks the lowest-address free metadata block, preferring warm partial slabs
    /// unless `meta_move_active` is true (`sift_fsm_dir_take`).
    pub fn take(
        &mut self,
        root: &mut FsmRootPage,
        meta_move_active: bool,
    ) -> Result<Option<(BlockNo, BlockNo)>, SiftError> {
        let mut lowest_free: Option<usize> = None;
        let mut lowest_partial: Option<usize> = None;
        for k in 0..self.index.len() {
            let s = self.slab_at(root, k);
            if slab_has_free(s) {
                if lowest_free.is_none() {
                    lowest_free = Some(k);
                }
                if lowest_partial.is_none() && slab_is_partial(s, self.is_chain_host(k)) {
                    lowest_partial = Some(k);
                }
            }
        }
        let chosen = match (meta_move_active, lowest_free, lowest_partial) {
            (_, None, _) => return Ok(None),
            (true, Some(lf), _) | (false, Some(lf), None) => lf,
            (false, Some(lf), Some(lp)) => {
                if self.index.len() > 1 && lp == self.index.len() - 1 && lf < lp {
                    lf
                } else {
                    lp
                }
            }
        };

        let Some(blk) = slab_first_free(self.slab_at(root, chosen)) else {
            return Ok(None);
        };
        let owner = self.claim(root, blk)?;
        Ok(Some((blk, owner)))
    }

    /// Takes up to `n` free metadata blocks inside one `SIFT_FSM_POOL_SPAN` (32-block) window.
    pub fn take_window(
        &mut self,
        root: &mut FsmRootPage,
        n: usize,
        meta_move_active: bool,
    ) -> Result<Option<(BlockNo, u32, BlockNo)>, SiftError> {
        if n == 0 {
            return Ok(None);
        }
        let Some((first_blk, owner)) = self.take(root, meta_move_active)? else {
            return Ok(None);
        };
        let k = self
            .find(root, first_blk)
            .ok_or_else(|| SiftError::Invariant {
                msg: "newly taken metadata block vanished from slab directory".to_owned(),
            })?;
        let mut mask = 1u32;
        let mut got = 1usize;
        let lo = first_blk.as_u32();

        let (start, nblocks) = {
            let s = self.slab_at(root, k);
            (s.start, s.nblocks)
        };
        for b in (lo - start + 1)..nblocks {
            if got >= n {
                break;
            }
            let blk_raw = start + b;
            let delta = blk_raw - lo;
            if delta >= SIFT_FSM_POOL_SPAN {
                break;
            }
            if slab_is_free(self.slab_at(root, k), BlockNo::new(blk_raw)) {
                slab_mark_allocated(self.slab_mut(root, k), BlockNo::new(blk_raw))?;
                root.meta.meta_free_count -= 1;
                mask |= 1u32 << delta;
                got += 1;
            }
        }
        Ok(Some((first_blk, mask, owner)))
    }

    /// Adds a new slab to root, an existing chain page, or a new `FSLB` chain page.
    pub fn add_slab(
        &mut self,
        root: &mut FsmRootPage,
        start: BlockNo,
        nblocks: u32,
        root_cap: usize,
        chain_cap: usize,
    ) -> Result<Option<BlockNo>, SiftError> {
        let cap_r = root_cap.min(SIFT_FSM_ROOT_SLABS);
        let cap_c = chain_cap.min(SIFT_FSM_CHAIN_SLABS);
        let mut slab = slab_init(start, nblocks)?;

        if root.slabs.len() < cap_r {
            slab_table_insert(&mut root.slabs, slab);
            root.meta.meta_free_count += nblocks;
            self.reindex(root);
            return Ok(None);
        }

        root.chain_stamp = root.chain_stamp.wrapping_add(1);
        for (p, cp) in self.chain_pages.iter_mut().enumerate() {
            if cp.slabs.len() < cap_c {
                slab_table_insert(&mut cp.slabs, slab);
                self.chain_dirty[p] = true;
                root.meta.meta_free_count += nblocks;
                self.reindex(root);
                return Ok(None);
            }
        }

        slab_mark_allocated(&mut slab, start)?;
        let new_cp = FsmChainPage {
            chain: 0,
            slabs: vec![slab],
        };
        if let Some(last) = self.chain_pages.last_mut() {
            last.chain = start.as_u32();
            if let Some(d) = self.chain_dirty.last_mut() {
                *d = true;
            }
        } else {
            root.chain = start.as_u32();
        }
        self.page_blks.push(start);
        self.chain_pages.push(new_cp);
        self.chain_dirty.push(true);
        root.meta.meta_free_count += nblocks - 1;
        self.reindex(root);
        Ok(Some(start))
    }

    /// Spills one slab from root to the chain when `root.slabs.len() > capacity`.
    pub fn spill_root_slab(
        &mut self,
        root: &mut FsmRootPage,
        capacity: usize,
    ) -> Result<Option<BlockNo>, SiftError> {
        if root.slabs.len() <= capacity {
            return Ok(None);
        }
        let last_idx = root.slabs.len() - 1;
        for (p, cp) in self.chain_pages.iter_mut().enumerate() {
            if cp.slabs.len() < SIFT_FSM_CHAIN_SLABS {
                let slab = root.slabs.remove(last_idx);
                slab_table_insert(&mut cp.slabs, slab);
                self.chain_dirty[p] = true;
                root.chain_stamp = root.chain_stamp.wrapping_add(1);
                self.reindex(root);
                return Ok(None);
            }
        }
        let mut at = last_idx;
        while at > 0 && (root.slabs[at].free[0] & 1) == 0 {
            at -= 1;
        }
        if at == 0 {
            return Err(SiftError::Prereq {
                msg: "cannot spill root slab without a free host block".to_owned(),
                detail: String::new(),
                hint: "Claim a new metadata slab first.".to_owned(),
            });
        }
        let mut slab = root.slabs.remove(at);
        let host_blk = BlockNo::new(slab.start);
        slab_mark_allocated(&mut slab, host_blk)?;
        root.meta.meta_free_count -= 1;
        let new_cp = FsmChainPage {
            chain: root.chain,
            slabs: vec![slab],
        };
        root.chain = host_blk.as_u32();
        root.chain_stamp = root.chain_stamp.wrapping_add(1);
        self.page_blks.insert(1, host_blk);
        self.chain_pages.insert(0, new_cp);
        self.chain_dirty.insert(0, true);
        self.reindex(root);
        Ok(Some(host_blk))
    }
}

/// Validates all slabs in a slab table (`sift_fsm_slabs_ok`).
pub fn slabs_ok(slabs: &[SiftFsmSlab], cap: u32) -> bool {
    if slabs.len() > cap as usize {
        return false;
    }
    slabs.iter().all(|s| {
        s.nblocks > 0
            && s.nblocks <= SIFT_FSM_META_SLAB
            && u64::from(s.start) + u64::from(s.nblocks) <= u64::from(BlockNo::INVALID.as_u32())
    })
}

/// Selects a free-list size class to claim a metadata slab from (`slab_free_class`).
pub fn slab_free_class(
    class_free_extents: &[u32; SIFT_FSM_NCLASSES],
    want: usize,
    split: bool,
) -> Option<usize> {
    let want_clamped = want.min(SIFT_FSM_NCLASSES);
    if split {
        for (k, &cnt) in class_free_extents.iter().enumerate().skip(want_clamped) {
            if cnt > 0 {
                return Some(k);
            }
        }
    }
    let hi = want.min(SIFT_FSM_NCLASSES.saturating_sub(1));
    (1..=hi).rev().find(|&k| class_free_extents[k] > 0)
}

/// Takes up to `max_take` free metadata blocks within a `SIFT_FSM_POOL_SPAN`-block
/// window from `slab`, returning `(lo, mask, got)` (`sift_fsm_slab_take_window`).
pub fn slab_take_window(slab: &mut SiftFsmSlab, max_take: u32) -> (u32, u32, u32) {
    let mut lo = 0u32;
    let mut mask = 0u32;
    let mut got = 0u32;
    for b in 0..slab.nblocks {
        if got >= max_take {
            break;
        }
        let bit = 1u64 << (b % 64);
        if (slab.free[(b / 64) as usize] & bit) == 0 {
            continue;
        }
        let blk = slab.start + b;
        if got == 0 {
            lo = blk;
        }
        if blk - lo >= SIFT_FSM_POOL_SPAN {
            break;
        }
        slab.free[(b / 64) as usize] &= !bit;
        mask |= 1u32 << (blk - lo);
        got += 1;
    }
    (lo, mask, got)
}

/// Finds the first slab with a free block in a root or chain slab table (`first_free`).
pub fn table_first_free(
    slabs: &[SiftFsmSlab],
    chain: u32,
    is_chain: bool,
    partial_only: bool,
) -> Option<usize> {
    if !partial_only {
        return slabs.iter().position(slab_has_free);
    }
    if !is_chain {
        let warm = slabs.len().min(SIFT_FSM_KEEP_SLABS as usize);
        let limit = if chain == 0 && slabs.len() > warm {
            slabs.len() - 1
        } else {
            slabs.len()
        };
        for (k, s) in slabs.iter().enumerate().take(warm) {
            if slab_has_free(s) {
                return Some(k);
            }
        }
        for (k, s) in slabs.iter().enumerate().take(limit).skip(warm) {
            if slab_is_partial(s, false) {
                return Some(k);
            }
        }
        return None;
    }
    slabs
        .iter()
        .enumerate()
        .position(|(k, s)| slab_is_partial(s, k == 0))
}

/// Updates a slab-availability bitmap and cached lowest set bit (`bitmap_set_lowest`).
pub fn bitmap_set_lowest(bits: &mut [u64], lowest: &mut i32, k: usize, on: bool) {
    let word_idx = k >> 6;
    if word_idx >= bits.len() {
        return;
    }
    let mask = 1u64 << (k & 63);
    if on {
        bits[word_idx] |= mask;
        if *lowest < 0 || (k as i32) < *lowest {
            *lowest = k as i32;
        }
        return;
    }
    bits[word_idx] &= !mask;
    if *lowest == k as i32 {
        *lowest = -1;
        for (w, &val) in bits.iter().enumerate().skip(word_idx) {
            if val != 0 {
                *lowest = (w * 64 + val.trailing_zeros() as usize) as i32;
                break;
            }
        }
    }
}

/// Chooses the slab index to allocate a metadata block from (`sift_fsm_dir_take`).
#[inline]
pub const fn slab_dir_choose_take(
    n: usize,
    lowest_free: i32,
    lowest_partial: i32,
    move_active: bool,
) -> Option<usize> {
    let pick = if move_active
        || lowest_partial < 0
        || (n > 1 && lowest_partial == (n as i32) - 1 && lowest_free < lowest_partial)
    {
        lowest_free
    } else {
        lowest_partial
    };
    if pick < 0 { None } else { Some(pick as usize) }
}

/// Checked bitmap flip: sets `blk` free when `free == true`, or allocates it when `free == false`.
pub fn slab_flip_checked(
    slab: &mut SiftFsmSlab,
    blk: BlockNo,
    free: bool,
) -> Result<(), SiftError> {
    if free {
        slab_mark_free(slab, blk)
    } else {
        slab_mark_allocated(slab, blk)
    }
}

/// Evaluates `meta_below_reserve` from raw root fields (`slab.c:meta_below_reserve`).
#[inline]
pub const fn meta_below_reserve_raw(
    meta_free_count: u32,
    nslabs: u32,
    quarantine_extents: u32,
    struct_pending_blocks: u64,
) -> bool {
    if meta_free_count < SIFT_FSM_META_GROW_RESERVE {
        return true;
    }
    meta_free_count < meta_reserve(nslabs) && (quarantine_extents > 0 || struct_pending_blocks > 0)
}
