//! Empty-slab recycling, unused-suffix trimming, slab rehome planning
//! (preserving `rc18` `SIFT_FSM_REHOME_SLACK`), and effective high-water math
//! (`src/core/f2/fsm/{slab.c,slab_reclaim.c,check.c}`).

use sift_host::BlockNo;

use crate::pages::{FsmChainPage, FsmRootPage};
use crate::slab::{
    SlabDirectory, meta_reserve, slab_all_free, slab_ending_at, slab_mark_allocated,
    slab_mark_free, slab_table_insert, slab_used_count, slab_used_prefix,
};
use crate::wire::{
    SIFT_FSM_KEEP_SLABS, SIFT_FSM_MAX_EXTENT, SIFT_FSM_META_RESERVE, SIFT_FSM_META_SLAB,
    SIFT_FSM_REHOME_SLACK, SIFT_FSM_SLAB_FIRST, SIFT_TAIL_SHRINK_MIN_BLOCKS, SiftFsmExtent,
    SiftFsmSlab,
};

/// Computes idle slab ranges to drop or trim during tail shrink (`sift_fsm_slabs_idle`).
pub fn slabs_idle_from_table(
    slabs: &[SiftFsmSlab],
    mut meta_free: u32,
    end: BlockNo,
    trim_inner: bool,
    is_index: bool,
    is_relation: bool,
) -> Vec<SiftFsmExtent> {
    let mut order: Vec<&SiftFsmSlab> = slabs.iter().skip(1).collect();
    sift_host::sort::sort_by_key(&mut order[..], |b| std::cmp::Reverse(b.start));

    let mut out = Vec::new();
    let mut left = slabs.len() as u32;
    let end_raw = end.as_u32();

    for s in order {
        let used = slab_used_count(s);
        let free_here = s.nblocks - used;
        let elsewhere = meta_free.saturating_sub(free_here);
        let need = meta_reserve(left).saturating_sub(elsewhere);

        if used == 0 && elsewhere >= meta_reserve(left - 1) {
            out.push(SiftFsmExtent::new(s.start, s.nblocks, 0));
            meta_free -= s.nblocks;
            left -= 1;
            continue;
        }

        let mut keep = slab_used_prefix(s).max(used + need);
        let at_end = s.start.saturating_add(s.nblocks) == end_raw;
        let min_trim = SIFT_TAIL_SHRINK_MIN_BLOCKS as u32;
        let trim_tail = at_end && used > 0 && s.nblocks >= keep.max(SIFT_FSM_SLAB_FIRST) + min_trim;
        let trim_reserve = used == 0 && !at_end && is_index && s.nblocks >= keep + min_trim;

        if trim_tail {
            keep = keep.max(SIFT_FSM_SLAB_FIRST);
        } else if !trim_reserve && (!trim_inner || used == 0 || at_end) {
            keep = next_power_of_two_u32(keep);
            if (used > 0 && (at_end || s.nblocks < keep + min_trim))
                || (used == 0 && (!at_end || !is_relation))
            {
                keep = keep.max(SIFT_FSM_SLAB_FIRST);
            }
        }
        if keep < s.nblocks {
            let cut_len = s.nblocks - keep;
            out.push(SiftFsmExtent::new(s.start + keep, cut_len, 0));
            meta_free -= cut_len;
        }
    }
    out
}

/// Computes idle slab ranges to drop or trim during tail shrink (`sift_fsm_slabs_idle`).
pub fn slabs_idle(
    root: &FsmRootPage,
    end: BlockNo,
    trim_inner: bool,
    is_index: bool,
) -> Vec<SiftFsmExtent> {
    slabs_idle_from_table(
        &root.slabs,
        root.meta.meta_free_count,
        end,
        trim_inner,
        is_index,
        !is_index,
    )
}

/// Applies idle slab drops/trims to a mutable slab table and free counter (`sift_fsm_slabs_drop`).
pub fn slabs_drop_in_table(
    slabs: &mut Vec<SiftFsmSlab>,
    meta_free_count: &mut u32,
    idle: &[SiftFsmExtent],
) {
    if idle.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(slabs.len());
    for mut s in slabs.drain(..) {
        let cut = idle
            .iter()
            .find(|c| c.start >= s.start && c.start < s.start.saturating_add(s.nblocks));
        match cut {
            None => kept.push(s),
            Some(c) => {
                *meta_free_count = meta_free_count.saturating_sub(c.nblocks);
                if c.start > s.start {
                    s.nblocks = c.start - s.start;
                    for b in s.nblocks..SIFT_FSM_META_SLAB {
                        s.free[(b / 64) as usize] &= !(1u64 << (b % 64));
                    }
                    kept.push(s);
                }
            }
        }
    }
    *slabs = kept;
}

/// Applies idle slab drops/trims to `root` (`sift_fsm_slabs_drop`).
pub(crate) fn slabs_drop(root: &mut FsmRootPage, idle: &[SiftFsmExtent]) {
    slabs_drop_in_table(&mut root.slabs, &mut root.meta.meta_free_count, idle);
}

/// Planned empty-slab recycling victim (`EmptyVictim` in `slab_reclaim.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct EmptySlabVictim {
    pub start: BlockNo,
    pub nblocks: u32,
    pub owner_blk: BlockNo,
    pub prev_blk: BlockNo,
    pub lone_host: bool,
    pub nslabs_after: u32,
}

/// Planned unused-suffix trim victim (`SuffixVictim` in `slab_reclaim.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SuffixTrimVictim {
    pub start: BlockNo,
    pub old_nblocks: u32,
    pub keep: u32,
    pub owner_blk: BlockNo,
    pub nslabs: u32,
}

struct EmptyPlanState {
    plan: Vec<EmptySlabVictim>,
    taken: Vec<bool>,
    page_nslabs: Vec<u32>,
    sim_nslabs: u32,
    sim_meta_free: u32,
    sim_hw: u32,
    cap: usize,
    truncating: bool,
}

impl EmptyPlanState {
    fn try_add(&mut self, dir: &SlabDirectory, root: &FsmRootPage, k: usize) {
        if self.plan.len() >= self.cap || self.taken[k] {
            return;
        }
        let r = dir.index[k];
        let p = r.page_idx;
        let min_slabs = if self.truncating && p > 0 {
            1
        } else {
            SIFT_FSM_KEEP_SLABS
        };
        if self.sim_nslabs <= min_slabs {
            return;
        }
        if !self.truncating && dir.is_root_kept(k) {
            return;
        }
        let s = dir.slab_at(root, k);
        let host = dir.is_chain_host(k);
        let lone = host && self.page_nslabs[p] == 1 && slab_used_count(s) == 1;
        if !slab_all_free(s) && !lone {
            return;
        }
        let loss = if lone { s.nblocks - 1 } else { s.nblocks };
        let at_end = s.start.saturating_add(s.nblocks) == self.sim_hw;
        let need = if at_end { 0 } else { s.nblocks.count_ones() };
        let reserve = if self.truncating {
            if p > 0 && at_end {
                0
            } else {
                SIFT_FSM_REHOME_SLACK
            }
        } else {
            meta_reserve(self.sim_nslabs - 1)
        };
        if self.sim_meta_free < loss + need + reserve {
            return;
        }
        self.plan.push(EmptySlabVictim {
            start: BlockNo::new(s.start),
            nblocks: s.nblocks,
            owner_blk: dir.page_blks[p],
            prev_blk: if p > 0 {
                dir.page_blks[p - 1]
            } else {
                BlockNo::INVALID
            },
            lone_host: lone,
            nslabs_after: self.sim_nslabs - 1,
        });
        self.taken[k] = true;
        self.sim_meta_free -= loss;
        self.sim_nslabs -= 1;
        self.page_nslabs[p] -= 1;
        if at_end {
            self.sim_hw = s.start;
        }
    }
}

/// Plans up to `cap` empty-slab victims in priority order: tail first, then
/// non-host chain slabs, then host chain slabs, then root slabs (`plan_empty_dir`).
pub fn plan_empty_slabs(
    dir: &SlabDirectory,
    root: &FsmRootPage,
    hw: BlockNo,
    truncating: bool,
    cap: usize,
) -> Vec<EmptySlabVictim> {
    let n = dir.total_slabs();
    let mut page_nslabs: Vec<u32> = Vec::with_capacity(dir.npages());
    page_nslabs.push(root.slabs.len() as u32);
    for cp in &dir.chain_pages {
        page_nslabs.push(cp.slabs.len() as u32);
    }

    let mut st = EmptyPlanState {
        plan: Vec::new(),
        taken: vec![false; n],
        page_nslabs,
        sim_nslabs: n as u32,
        sim_meta_free: root.meta.meta_free_count,
        sim_hw: hw.as_u32(),
        cap,
        truncating,
    };

    for k in (1..n).rev() {
        let s = dir.slab_at(root, k);
        if s.start.saturating_add(s.nblocks) == st.sim_hw {
            st.try_add(dir, root, k);
        }
    }
    if !truncating {
        for k in (0..n).rev() {
            if dir.index[k].page_idx > 0 && !dir.is_chain_host(k) {
                st.try_add(dir, root, k);
            }
        }
        for k in (0..n).rev() {
            if dir.index[k].page_idx > 0 && dir.is_chain_host(k) {
                st.try_add(dir, root, k);
            }
        }
        for k in (0..n).rev() {
            if dir.index[k].page_idx == 0 {
                st.try_add(dir, root, k);
            }
        }
    }
    st.plan
}

/// Plans safe unused-suffix trims across root and chain slabs (`plan_suffix_cb`).
pub fn plan_suffix_trims(
    dir: &SlabDirectory,
    root: &FsmRootPage,
    hw: BlockNo,
    cap: usize,
) -> Vec<SuffixTrimVictim> {
    let mut plan = Vec::new();
    let mut sim_meta_free = root.meta.meta_free_count;
    let n = dir.total_slabs() as u32;
    let min_trim = SIFT_TAIL_SHRINK_MIN_BLOCKS as u32;

    if (root.chain == 0 && root.slabs.len() <= 1)
        || sim_meta_free < meta_reserve(root.slabs.len() as u32) + min_trim
    {
        return plan;
    }

    let reserve = meta_reserve(n) + SIFT_FSM_META_RESERVE;
    let mut sim_hw = hw.as_u32();

    for k in (1..dir.total_slabs()).rev() {
        if plan.len() >= cap {
            break;
        }
        let r = dir.index[k];
        if r.page_idx == 0 && r.slab_idx == 0 {
            continue;
        }
        let s = dir.slab_at(root, k);
        let used = slab_used_count(s);
        if used == 0 {
            continue;
        }
        let prefix = slab_used_prefix(s);
        let elsewhere = sim_meta_free.saturating_sub(s.nblocks - used);
        let need_here = reserve.saturating_sub(elsewhere);
        let keep = prefix.max(used + need_here).max(SIFT_FSM_SLAB_FIRST);
        let at_end = s.start.saturating_add(s.nblocks) == sim_hw;
        if !at_end
            && (s.nblocks < 32
                || s.nblocks.saturating_sub(keep) < (s.nblocks / 4).max(min_trim))
        {
            continue;
        }
        if s.nblocks <= keep || (!at_end && s.nblocks < keep + min_trim) {
            continue;
        }
        let trim = s.nblocks - keep;
        let list_need = if at_end { 0 } else { trim.count_ones() };
        if sim_meta_free < trim + list_need + reserve {
            continue;
        }
        plan.push(SuffixTrimVictim {
            start: BlockNo::new(s.start),
            old_nblocks: s.nblocks,
            keep,
            owner_blk: dir.page_blks[r.page_idx],
            nslabs: n,
        });
        sim_meta_free -= trim + list_need;
        if at_end {
            sim_hw = s.start + keep;
        }
    }
    plan
}

/// Summary of slabs split around a block boundary `from` (`SlabSplit` in `check.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SlabSplit {
    pub used: u32,
    pub room: u32,
    pub below: u32,
    pub nslabs: u32,
    pub top: u32,
    pub boundary: bool,
}

pub fn split_slabs(dir: &SlabDirectory, root: &FsmRootPage, from: BlockNo) -> SlabSplit {
    let from_raw = from.as_u32();
    let mut split = SlabSplit {
        nslabs: dir.total_slabs() as u32,
        ..SlabSplit::default()
    };
    for k in 0..dir.total_slabs() {
        let s = dir.slab_at(root, k);
        split.top = split.top.max(s.start);
        split.boundary |= s.start == from_raw;
        if s.start >= from_raw {
            let used = slab_used_count(s);
            let host = u32::from(dir.is_chain_host(k));
            split.used += used.saturating_sub(host);
        } else {
            let end = s.start.saturating_add(s.nblocks);
            let limit = if end <= from_raw {
                s.nblocks
            } else {
                from_raw - s.start
            };
            if limit == s.nblocks {
                split.room += s.nblocks - slab_used_count(s);
            } else {
                let mut w = 0u32;
                while w * 64 < limit {
                    let rem = limit - w * 64;
                    let mask = if rem >= 64 {
                        u64::MAX
                    } else {
                        (1u64 << rem) - 1
                    };
                    split.room += (s.free[w as usize] & mask).count_ones();
                    w += 1;
                }
            }
            split.below += 1;
        }
    }
    split
}

/// Computes the start of the highest metadata slab (or contiguous tail slab run)
/// eligible for rehoming (`sift_fsm_slab_rehome_start` in `check.c`), preserving
/// the `rc18` `SIFT_FSM_REHOME_SLACK` headroom guard!
pub fn slab_rehome_start(dir: &SlabDirectory, root: &FsmRootPage, end: BlockNo) -> Option<BlockNo> {
    let n = dir.total_slabs();
    if n <= 1 {
        return None;
    }
    let mut top = 0usize;
    for k in 1..n {
        if dir.slab_at(root, k).start > dir.slab_at(root, top).start {
            top = k;
        }
    }
    if top == 0 {
        return None;
    }

    let slab = dir.slab_at(root, top);
    let used = slab_used_count(slab);
    let host = u32::from(dir.is_chain_host(top));

    if slab.start.saturating_add(slab.nblocks) == end.as_u32() {
        let mut run_start = slab.start;
        let mut run_used = used.saturating_sub(host);

        for _ in 0..n {
            let prev = (0..n).find(|&k| {
                let s = dir.slab_at(root, k);
                s.start.saturating_add(s.nblocks) == run_start
            });
            let Some(prev_k) = prev else {
                break;
            };
            let prev_slab = dir.slab_at(root, prev_k);
            let prev_host = u32::from(dir.is_chain_host(prev_k));
            let prev_used = slab_used_count(prev_slab).saturating_sub(prev_host);

            let mut room_below = 0u64;
            let mut below = 0u32;
            for k in 0..n {
                let s = dir.slab_at(root, k);
                if s.start < prev_slab.start {
                    room_below += u64::from(s.nblocks - slab_used_count(s));
                    below += 1;
                }
            }
            let slack = SIFT_FSM_REHOME_SLACK.max(meta_reserve(below));
            if u64::from(run_used + prev_used + slack) > room_below {
                break;
            }
            run_used += prev_used;
            run_start = prev_slab.start;
        }
        return Some(BlockNo::new(run_start));
    }

    let min_trim = SIFT_TAIL_SHRINK_MIN_BLOCKS as u32;
    if used > host
        && slab.nblocks >= used + min_trim
        && root.meta.meta_free_count >= slab.nblocks + meta_reserve((n as u32) - 1)
    {
        return Some(BlockNo::new(slab.start));
    }
    None
}

/// Groups slabs above a reusable hole (`sift_fsm_rehome_cut`).
pub fn rehome_cut(dir: &SlabDirectory, root: &FsmRootPage, top: BlockNo, end: BlockNo) -> BlockNo {
    let room = root
        .meta
        .reusable_blocks()
        .min(u64::from(SIFT_FSM_MAX_EXTENT));
    let mut cut = top.as_u32();
    let end_raw = end.as_u32();
    for k in 1..dir.total_slabs() {
        let s = dir.slab_at(root, k);
        if s.start < cut && u64::from(end_raw.saturating_sub(s.start)) <= room {
            cut = s.start;
        }
    }
    BlockNo::new(cut)
}

/// Shortfall of free metadata pages below `from` (`sift_fsm_meta_short_below`).
pub fn meta_short_below(
    dir: &SlabDirectory,
    root: &FsmRootPage,
    from: BlockNo,
    for_move: bool,
) -> u32 {
    let s = split_slabs(dir, root, from);
    let want = s.used
        + if for_move {
            SIFT_FSM_REHOME_SLACK.max(meta_reserve(s.below))
        } else {
            0
        };
    want.saturating_sub(s.room)
}

/// Shortfall for moving `pages` metadata pages below `cut` (`sift_fsm_meta_move_short_below`).
pub fn meta_move_short_below(
    dir: &SlabDirectory,
    root: &FsmRootPage,
    cut: BlockNo,
    pages: u32,
    exclusive: bool,
) -> u32 {
    let s = split_slabs(dir, root, cut);
    if exclusive {
        return pages.saturating_sub(s.room);
    }
    let need_base = pages.saturating_sub(1);
    if s.room >= need_base + meta_reserve(s.nslabs) {
        return 0;
    }
    (need_base + meta_reserve(s.nslabs + 1)).saturating_sub(s.room)
}

/// Excludes unextended free metadata slab blocks past physical EOF (`sift_fsm_effective_high_water`).
pub fn effective_high_water(
    dir: &SlabDirectory,
    root: &FsmRootPage,
    hw: BlockNo,
    nblocks: u32,
) -> BlockNo {
    let hw_raw = hw.as_u32();
    if hw_raw <= nblocks {
        return hw;
    }
    let mut unwritten_free = 0u64;
    for k in 0..dir.total_slabs() {
        let s = dir.slab_at(root, k);
        if u64::from(s.start) + u64::from(s.nblocks) <= u64::from(nblocks) {
            continue;
        }
        let from = nblocks.saturating_sub(s.start);
        for b in from..s.nblocks {
            if (s.free[(b / 64) as usize] & (1u64 << (b % 64))) != 0 {
                unwritten_free += 1;
            }
        }
    }
    let diff = u64::from(hw_raw - nblocks);
    let subtract = unwritten_free.min(diff) as u32;
    BlockNo::new(hw_raw - subtract)
}

#[inline]
fn next_power_of_two_u32(v: u32) -> u32 {
    if v <= 1 {
        1
    } else {
        v.checked_next_power_of_two().unwrap_or(1u32 << 31)
    }
}

/// Plan to relocate a chain page whose host slab holds only itself into a lower
/// slab on the same chain page (`HostMovePlan` in `slab_reclaim.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HostMovePlan {
    pub owner_blk: BlockNo,
    pub prev_blk: BlockNo,
    pub target_start: BlockNo,
}

/// Plans relocation of an empty chain-page host slab (`plan_host_move_cb`).
/// Prefers a lower slab with free space on the same chain page, falling back to
/// the lowest-start free slab across `dir`.
pub fn plan_host_move(dir: &SlabDirectory, root: &FsmRootPage) -> Option<HostMovePlan> {
    if root.chain == 0 {
        return None;
    }
    let mut cross_page: Option<HostMovePlan> = None;
    for (p_idx, cp) in dir.chain_pages.iter().enumerate() {
        let page = p_idx + 1;
        if cp.slabs.len() <= 1 || slab_used_count(&cp.slabs[0]) != 1 {
            continue;
        }
        let host_start = cp.slabs[0].start;
        if let Some(s) = cp
            .slabs
            .iter()
            .skip(1)
            .find(|s| s.start < host_start && slab_used_count(s) < s.nblocks)
        {
            return Some(HostMovePlan {
                owner_blk: dir.page_blks[page],
                prev_blk: dir.page_blks[page - 1],
                target_start: BlockNo::new(s.start),
            });
        }
        if cross_page.is_none() {
            for k in 0..dir.total_slabs() {
                let s = dir.slab_at(root, k);
                if s.start >= host_start {
                    break;
                }
                if slab_used_count(s) < s.nblocks {
                    cross_page = Some(HostMovePlan {
                        owner_blk: dir.page_blks[page],
                        prev_blk: dir.page_blks[page - 1],
                        target_start: BlockNo::new(s.start),
                    });
                    break;
                }
            }
        }
    }
    cross_page
}

/// Builds the replacement chain page for `exec_host_move_fn` by freeing `owner_blk`
/// in the old host slab, allocating `new_blk` in `old_slabs[target_idx]`, placing
/// the new host at slot 0, and inserting the remaining slabs sorted by `start`.
pub fn build_relocated_chain_page(
    old_slabs: &[SiftFsmSlab],
    chain: u32,
    owner_blk: BlockNo,
    target_idx: usize,
    new_blk: BlockNo,
) -> Result<FsmChainPage, sift_host::SiftError> {
    if old_slabs.len() <= 1 || target_idx == 0 || target_idx >= old_slabs.len() {
        return Err(sift_host::SiftError::new(
            sift_host::SiftErrorKind::InvalidParam {
                msg: "invalid chain host move target slab".to_owned(),
            },
        ));
    }
    let mut old_host = old_slabs[0];
    let mut new_host = old_slabs[target_idx];
    slab_mark_free(&mut old_host, owner_blk)?;
    slab_mark_allocated(&mut new_host, new_blk)?;
    let mut slabs = Vec::with_capacity(old_slabs.len());
    slabs.push(new_host);
    for (k, &s) in old_slabs.iter().enumerate().skip(1) {
        let entry = if k == target_idx { old_host } else { s };
        slab_table_insert(&mut slabs, entry);
    }
    Ok(FsmChainPage { chain, slabs })
}

/// Lowest start of a sparse recyclable slab (root or chain) with free room below
/// it (`sparse_floor_cb` in `slab_reclaim.c`).
pub fn plan_sparse_repack_floor(dir: &SlabDirectory, root: &FsmRootPage) -> Option<BlockNo> {
    let root_nslabs = root.slabs.len() as u32;
    if (root.chain == 0 && root_nslabs <= SIFT_FSM_KEEP_SLABS)
        || root.meta.meta_free_count <= meta_reserve(root_nslabs)
    {
        return None;
    }
    let mut room_below = 0u32;
    let reserve = meta_reserve(dir.total_slabs() as u32);
    let min_trim = SIFT_TAIL_SHRINK_MIN_BLOCKS as u32;
    for k in 0..dir.total_slabs() {
        let s = dir.slab_at(root, k);
        let used = slab_used_count(s);
        let host = u32::from(dir.is_chain_host(k));
        if !dir.is_root_kept(k)
            && used > host
            && s.nblocks >= used + min_trim
            && room_below > reserve
        {
            return Some(BlockNo::new(s.start));
        }
        room_below = room_below.saturating_add(s.nblocks - used);
    }
    None
}

/// Returns a `cut` block above which sparse interior slabs can be evacuated into
/// lower slabs when `meta_free_count >= 1024 && meta_free_count > 2 * total_meta_used`
/// and lower slabs have at least `used_above + meta_reserve(below) + SIFT_FSM_REHOME_SLACK`
/// free blocks.
pub fn plan_sparse_interior_slabs(dir: &SlabDirectory, root: &FsmRootPage) -> Option<BlockNo> {
    let n = dir.total_slabs();
    if n <= SIFT_FSM_KEEP_SLABS as usize || root.meta.meta_free_count < 1024 {
        return None;
    }
    let mut total_meta_used = 0u32;
    let mut used_above = 0u32;
    for k in 0..n {
        let u = slab_used_count(dir.slab_at(root, k));
        total_meta_used = total_meta_used.saturating_add(u);
        used_above = used_above.saturating_add(u.saturating_sub(u32::from(dir.is_chain_host(k))));
    }
    if root.meta.meta_free_count <= total_meta_used.saturating_mul(2) {
        return None;
    }
    let mut room_below = 0u32;
    for k in 0..n {
        let s = dir.slab_at(root, k);
        let u = slab_used_count(s);
        let non_host = u.saturating_sub(u32::from(dir.is_chain_host(k)));
        let below = k as u32;
        if below > 0
            && !dir.is_root_kept(k)
            && used_above > 0
            && room_below
                >= used_above
                    .saturating_add(meta_reserve(below))
                    .saturating_add(SIFT_FSM_REHOME_SLACK)
        {
            return Some(BlockNo::new(s.start));
        }
        room_below = room_below.saturating_add(s.nblocks.saturating_sub(u));
        used_above = used_above.saturating_sub(non_host);
    }
    None
}

/// Plans moving a tail slab occupied solely by list pages into the first coalesced
/// run below it (`plan_slab_move` in `reclaim.c`).
pub fn plan_tail_slab_move(
    slabs: &[SiftFsmSlab],
    end: BlockNo,
    max_root_slabs: usize,
    merge_largest: u32,
    merge_first: &[u32],
    held_pages: u32,
) -> Option<SiftFsmExtent> {
    if slabs.len() >= max_root_slabs {
        return None;
    }
    let old = slab_ending_at(slabs, end)?;
    if held_pages == 0 || held_pages != slab_used_count(old) {
        return None;
    }
    let need = old.nblocks.min(next_power_of_two_u32(
        held_pages + meta_reserve(slabs.len() as u32),
    ));
    let idx = need as usize;
    if need <= merge_largest && idx < merge_first.len() && merge_first[idx] < old.start {
        Some(SiftFsmExtent::new(merge_first[idx], need, 0))
    } else {
        None
    }
}

/// True when repacking would spill new list pages into an empty tail slab instead
/// of waiting for matured metadata below it (`spills_into_empty_tail_slab` in `reclaim.c`).
pub fn spills_into_empty_tail_slab(
    slabs: &[SiftFsmSlab],
    hw: BlockNo,
    meta_free: u32,
    idle: &[SiftFsmExtent],
    newpages: i32,
) -> bool {
    let Some(tail) = slab_ending_at(slabs, hw) else {
        return false;
    };
    if slab_used_count(tail) != 0 {
        return false;
    }
    let mut tail_free = tail.nblocks;
    let tail_end = tail.start.saturating_add(tail.nblocks);
    for e in idle {
        if e.start >= tail.start && e.start < tail_end {
            tail_free = tail_free.saturating_sub(e.nblocks);
        }
    }
    newpages > meta_free.saturating_sub(tail_free) as i32
}

/// Computes blocks reclaimable at the tail from pending structural + meta-pool
/// metadata pages (`fsm_shrink.rs:sift_rs_fsm_tail_pending_meta_blocks`).
pub const fn pending_meta_reclaimable_blocks(
    pending: u64,
    found_end_slab: bool,
    slab_nblocks: u32,
    slab_used: u32,
    meta_free: u32,
    nslabs: u32,
) -> u64 {
    if pending == 0 || !found_end_slab {
        return 0;
    }
    let after_free = (meta_free as u64) + pending;
    if (slab_used as u64) <= pending
        && after_free >= (slab_nblocks as u64) + (meta_reserve(nslabs.saturating_sub(1)) as u64)
    {
        return slab_nblocks as u64;
    }
    if slab_used > 0 {
        let rem_used = if (slab_used as u64) > pending {
            slab_used - (pending as u32)
        } else {
            0
        };
        let keep = if rem_used > SIFT_FSM_SLAB_FIRST {
            rem_used
        } else {
            SIFT_FSM_SLAB_FIRST
        };
        let min_trim = SIFT_TAIL_SHRINK_MIN_BLOCKS as u32;
        if slab_nblocks >= keep + min_trim {
            return (slab_nblocks - keep) as u64;
        }
    }
    0
}
