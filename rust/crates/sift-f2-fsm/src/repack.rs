//! Safe Rust FSM reclaim, repack, merge/split, and list-walk state machines
//! (`src/core/f2/fsm/{reclaim.c,merge.h,lists.c,release.c}`).

use sift_f2_wire::page::{BLCKSZ, SIFT_FSM_BLKNO};
use sift_host::{BlockNo, SiftError};

use crate::pages::{FsmChainPage, FsmListPage, FsmRootPage};
use crate::quarantine::{QueueForest, quarantine_note, xid_follows, xid_is_valid, xid_matured};
use crate::slab::{
    SlabDirectory, next_slab_blocks, root_may_recycle, slab_ending_at, slab_init, slab_table_insert,
};
use crate::slab_reclaim::{
    plan_tail_slab_move, slabs_drop_in_table, slabs_idle_from_table, spills_into_empty_tail_slab,
};
use crate::wire::{
    INVALID_FULL_XID, SIFT_FSM_CLASS_QUEUE, SIFT_FSM_META_SLAB, SIFT_FSM_NCLASSES,
    SIFT_FSM_PAGE_CAP, SIFT_FSM_PAGE_DEFERRED, SIFT_FSM_PAGE_DIRECTORY, SIFT_FSM_QUEUE_CAP,
    SiftFsmExtent, SiftFsmRootV2, SiftFsmSlab, class_blocks, class_floor,
};

const INVALID_BLK: u32 = BlockNo::INVALID.as_u32();

/// Mode of [`repack_lists`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RepackMode {
    Reclaim = 0,
    Relist = 1,
    Preview = 2,
}

impl RepackMode {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Relist,
            2 => Self::Preview,
            _ => Self::Reclaim,
        }
    }
}

/// Phase-visit telemetry events emitted during repack/reclaim.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum RepackVisit {
    RepackLists,
    PlanSlabMove,
    FinishRun,
    MergeRuns,
    SplitRuns,
    QueueSummarize,
    NewlogWrite,
    RootWrite,
}

/// Immutable environment snapshot for one [`repack_lists`] execution.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RepackEnv {
    pub replayed: bool,
    pub exclusive: bool,
    pub vacuum_reading: bool,
    pub trim_inner_slabs: bool,
    pub is_index: bool,
    pub is_relation: bool,
    pub meta_move_active: bool,
    pub max_root_slabs: u32,
    pub nblocks: u32,
    pub horizon: u64,
    pub standby_horizon: u64,
    pub standby_lag: u64,
}

/// Complete atomic commit payload produced by one [`repack_lists`] iteration.
#[derive(Clone, Debug)]
pub struct RepackCommit {
    pub take_chain: Vec<u32>,
    pub new_blks: Vec<u32>,
    pub new_imgs: Vec<u8>,
    pub new_root: [u8; BLCKSZ],
    pub new_hw: Option<u32>,
    pub put_chain: Vec<u32>,
}

/// Host callbacks required by [`repack_lists`] (PG buffer/WAL shims in production,
/// mock or `ShadowDisk` in unit tests).
pub trait RepackHost {
    fn check_interrupts(&self) -> Result<(), SiftError>;
    fn high_water(&self) -> Result<u32, SiftError>;
    fn read_root(&self) -> Result<[u8; BLCKSZ], SiftError>;
    fn read_chain_page(&self, blk: u32) -> Result<[u8; BLCKSZ], SiftError>;
    fn read_list_page(&self, blk: u32, cls: u16) -> Result<[u8; BLCKSZ], SiftError>;
    fn quarantine_lag(&self, held: u64) -> Result<u64, SiftError>;
    fn bridge_fenced(&self, start: u32, nblocks: u32, safexid: u64) -> Result<bool, SiftError>;
    fn wal_snapshot_conflict(&self, max_matured: u64) -> Result<(), SiftError>;
    fn claim_slab(&self) -> Result<(), SiftError>;
    fn recycle_tail_slabs(&self) -> Result<(), SiftError>;
    fn commit_repack(&self, commit: &RepackCommit) -> Result<(), SiftError>;
    fn phase_visit(&self, visit: RepackVisit);
}

/// Coalesced free-extent runs produced by [`merge_runs_and_coalesce`] (replaces `merge.h`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MergedRuns {
    pub runs: Vec<(u32, u32)>,
    pub last: (u32, u32),
    pub before: (u32, u32),
    pub first: [u32; SIFT_FSM_META_SLAB as usize + 1],
    pub largest: u32,
}

/// Per-class output produced by [`split_runs`] (replaces `FsmOutput` in `merge.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClassSplit {
    pub starts: Vec<u32>,
    pub matched: usize,
}

fn finish_run(
    merged: &mut MergedRuns,
    run: (u32, u32),
    record_runs: bool,
    on_finish: &mut impl FnMut(),
) {
    on_finish();
    let cap = run.1.min(SIFT_FSM_META_SLAB);
    while merged.largest < cap {
        merged.largest += 1;
        merged.first[merged.largest as usize] = run.0;
    }
    merged.before = merged.last;
    merged.last = run;
    if record_runs {
        merged.runs.push(run);
    }
}

/// Sorts `listed` and `added`, merges both streams, rejects overlaps, and coalesces
/// adjacent runs (`merge_runs` in `merge.h`). `listed` is left sorted ascending by `start`.
pub fn merge_runs_and_coalesce(
    listed: &mut [(u32, u32)],
    mut added: Vec<(u32, u32)>,
    record_runs: bool,
    mut on_finish: impl FnMut(),
) -> Result<MergedRuns, SiftError> {
    sift_host::sort::sort_unstable_by_key(&mut listed[..], |&(start, _)| start);
    sift_host::sort::sort_unstable_by_key(&mut added[..], |&(start, _)| start);

    let mut merged = MergedRuns {
        runs: Vec::new(),
        last: (0, 0),
        before: (0, 0),
        first: [0u32; SIFT_FSM_META_SLAB as usize + 1],
        largest: 0,
    };

    let (mut ia, mut ib) = (0usize, 0usize);
    let mut run = (0u32, 0u32);
    while ia < listed.len() || ib < added.len() {
        let take_a = ia < listed.len() && (ib >= added.len() || listed[ia].0 < added[ib].0);
        let next = if take_a {
            let v = listed[ia];
            ia += 1;
            v
        } else {
            let v = added[ib];
            ib += 1;
            v
        };
        let end = u64::from(run.0) + u64::from(run.1);
        if u64::from(next.0) < end {
            return Err(SiftError::corrupt_index(format!(
                "Free extents overlap at block {}.",
                next.0
            )));
        }
        if u64::from(next.0) == end {
            run.1 = run.1.saturating_add(next.1);
        } else {
            if run.1 > 0 {
                finish_run(&mut merged, run, record_runs, &mut on_finish);
            }
            run = next;
        }
    }
    if run.1 > 0 {
        finish_run(&mut merged, run, record_runs, &mut on_finish);
    }
    Ok(merged)
}

/// Returns the start of the contiguous free tail ending at `end`, skipping any `home`
/// slab prefix carved from that run (`tail_start` in `merge.h`).
#[inline]
pub fn tail_start(merged: &MergedRuns, end: u32, home: Option<(u32, u32)>) -> u32 {
    let run = if merged.last.0 < end {
        merged.last
    } else {
        merged.before
    };
    if u64::from(run.0) + u64::from(run.1) != u64::from(end) {
        return end;
    }
    match home {
        Some((hs, hn)) if hs == run.0 => run.0.saturating_add(hn),
        _ => run.0,
    }
}

/// Decomposes coalesced runs into power-of-two size classes while counting how many
/// pieces match the previously listed extents (`split_runs` in `merge.h`).
pub fn split_runs(
    merged: &MergedRuns,
    listed_sorted: &[(u32, u32)],
    home: Option<(u32, u32)>,
    cut: u32,
) -> [ClassSplit; SIFT_FSM_NCLASSES] {
    let mut out: [ClassSplit; SIFT_FSM_NCLASSES] = core::array::from_fn(|_| ClassSplit::default());
    let mut old_idx = 0usize;

    for &(mut start, mut nblocks) in &merged.runs {
        if let Some((hs, hn)) = home
            && start == hs
        {
            start = start.saturating_add(hn);
            nblocks = nblocks.saturating_sub(hn);
        }
        if start == cut {
            continue;
        }
        while nblocks > 0 {
            let k = class_floor(u64::from(nblocks));
            let n = class_blocks(k);
            while old_idx < listed_sorted.len() && listed_sorted[old_idx].0 < start {
                old_idx += 1;
            }
            if old_idx < listed_sorted.len()
                && listed_sorted[old_idx].0 == start
                && listed_sorted[old_idx].1 == n
            {
                out[k].matched += 1;
            }
            out[k].starts.push(start);
            start = start.saturating_add(n);
            nblocks -= n;
        }
    }
    out
}

#[inline]
fn blocks_below(start: u32, nblocks: u32, end: u32) -> u32 {
    if start >= end {
        0
    } else {
        nblocks.min(end - start)
    }
}

#[inline]
fn pages_within(slab: &SiftFsmSlab, pages: &[u32]) -> u32 {
    let end = slab.start.saturating_add(slab.nblocks);
    pages
        .iter()
        .filter(|&&b| b >= slab.start && b < end)
        .count() as u32
}

#[inline]
pub(crate) const fn pages_for(n: usize) -> usize {
    n.div_ceil(SIFT_FSM_PAGE_CAP)
}

#[inline]
pub(crate) const fn queue_pages_for(n: usize) -> usize {
    n.div_ceil(SIFT_FSM_QUEUE_CAP)
}

fn load_slab_dir_via<H: RepackHost>(
    host: &H,
    root: &FsmRootPage,
    max_pages: usize,
) -> Result<SlabDirectory, SiftError> {
    let mut page_blks = vec![BlockNo::new(SIFT_FSM_BLKNO)];
    let mut chain_pages = Vec::new();
    let mut cur = root.chain;
    while cur != 0 {
        if page_blks.len() > max_pages {
            return Err(
                SiftError::corrupt_index("The chain of metadata slabs loops.")
                    .with_detail(format!("visited > {max_pages} chain pages")),
            );
        }
        let blk = BlockNo::new(cur);
        let buf = host.read_chain_page(cur)?;
        let cp = FsmChainPage::decode(blk, &buf)?;
        cur = cp.chain;
        page_blks.push(blk);
        chain_pages.push(cp);
    }
    let chain_dirty = vec![false; chain_pages.len()];
    let mut dir = SlabDirectory {
        page_blks,
        chain_pages,
        index: Vec::new(),
        chain_dirty,
    };
    dir.reindex(root);
    Ok(dir)
}

fn walk_list_via<H: RepackHost>(
    host: &H,
    head: u32,
    cls: u16,
    max_steps: usize,
    what: &str,
    pages_out: &mut Vec<u32>,
    entries_out: &mut Vec<SiftFsmExtent>,
) -> Result<u32, SiftError> {
    let mut blk = head;
    let mut steps = 0usize;
    let mut tail = INVALID_BLK;
    while blk != INVALID_BLK {
        host.check_interrupts()?;
        if steps >= max_steps {
            return Err(
                SiftError::corrupt_index(format!("The chain of {what} loops."))
                    .with_detail(format!("exceeded {max_steps} pages")),
            );
        }
        steps += 1;
        let buf = host.read_list_page(blk, cls)?;
        let page = FsmListPage::decode(&buf, cls)?;
        pages_out.push(blk);
        entries_out.extend_from_slice(&page.entries);
        tail = blk;
        blk = page.next_blk;
    }
    Ok(tail)
}

/// Walks any FSM class, quarantine, or structural list via a page-reading callback
/// (`sift_fsm_walk_list` in `lists.c`).
pub fn walk_list_pages(
    head: u32,
    cls: u16,
    max_steps: usize,
    mut read_page: impl FnMut(u32) -> Result<[u8; BLCKSZ], SiftError>,
    mut check_interrupts: impl FnMut() -> Result<(), SiftError>,
) -> Result<(u32, Vec<SiftFsmExtent>, Vec<u32>), SiftError> {
    let mut blk = head;
    let mut left = max_steps;
    let mut tail = INVALID_BLK;
    let mut entries = Vec::new();
    let mut pages = Vec::new();
    while blk != INVALID_BLK {
        check_interrupts()?;
        if left == 0 {
            return Err(SiftError::corrupt_index("An allocator list loops."));
        }
        left -= 1;
        let buf = read_page(blk)?;
        let page = FsmListPage::decode(&buf, cls)?;
        entries.extend_from_slice(&page.entries);
        pages.push(blk);
        tail = blk;
        blk = page.next_blk;
    }
    Ok((tail, entries, pages))
}

struct BuiltRepackPages {
    heads: [u32; SIFT_FSM_NCLASSES],
    qhead: u32,
    qtail: u32,
    new_blks: Vec<u32>,
    new_imgs: Vec<u8>,
}

fn build_repack_pages(
    taken: &[u32],
    byclass: &[ClassSplit; SIFT_FSM_NCLASSES],
    keep: &[bool; SIFT_FSM_NCLASSES],
    meta_only: bool,
    pending: &[SiftFsmExtent],
    on_queue_summarize: &mut impl FnMut(),
) -> Result<BuiltRepackPages, SiftError> {
    let mut heads = [INVALID_BLK; SIFT_FSM_NCLASSES];
    let mut qhead = INVALID_BLK;
    let mut qtail = INVALID_BLK;
    let mut ntaken = 0usize;
    let mut new_blks = Vec::with_capacity(taken.len());
    let mut new_imgs = Vec::with_capacity(taken.len() * BLCKSZ);

    for k in 0..=SIFT_FSM_CLASS_QUEUE as usize {
        let is_queue = k == SIFT_FSM_CLASS_QUEUE as usize;
        if !is_queue && (meta_only || keep[k]) {
            continue;
        }
        let total = if is_queue {
            pending.len()
        } else {
            byclass[k].starts.len()
        };
        let npages = if is_queue {
            queue_pages_for(total)
        } else {
            pages_for(total)
        };
        if !is_queue {
            heads[k] = if npages > 0 {
                taken[ntaken + npages - 1]
            } else {
                INVALID_BLK
            };
        } else if npages > 0 {
            qhead = taken[ntaken];
            qtail = taken[ntaken + npages - 1];
        }

        let mut forest = QueueForest::default();
        let mut read_off = 0usize;
        let mut remaining = total;
        for p in (0..npages).rev() {
            let cap = if is_queue {
                SIFT_FSM_QUEUE_CAP
            } else {
                SIFT_FSM_PAGE_CAP
            };
            let cnt = remaining.min(cap);
            let slot = ntaken + p;
            let blk = taken[slot];
            let next = if is_queue {
                forest.trees.last().map_or(INVALID_BLK, |t| t.blk.as_u32())
            } else if p > 0 {
                taken[slot - 1]
            } else {
                INVALID_BLK
            };
            let mut page = FsmListPage::new(
                k as u16,
                if is_queue { SIFT_FSM_PAGE_DEFERRED } else { 0 },
                next,
            );
            if is_queue {
                page.entries
                    .extend_from_slice(&pending[read_off..read_off + cnt]);
                forest.push(BlockNo::new(blk), &mut page)?;
                on_queue_summarize();
            } else {
                let nb = class_blocks(k);
                page.entries.reserve(cnt);
                for j in (0..cnt).rev() {
                    page.entries.push(SiftFsmExtent {
                        start: byclass[k].starts[read_off + j],
                        nblocks: nb,
                        fence: INVALID_FULL_XID,
                    });
                }
            }
            let mut img = [0u8; BLCKSZ];
            page.encode_into(&mut img, true)?;
            new_blks.push(blk);
            new_imgs.extend_from_slice(&img);
            read_off += cnt;
            remaining -= cnt;
        }
        ntaken += npages;
    }

    Ok(BuiltRepackPages {
        heads,
        qhead,
        qtail,
        new_blks,
        new_imgs,
    })
}

/// Full safe-Rust FSM repack state machine (`repack_lists` in `src/core/f2/fsm/reclaim.c`).
///
/// Returns `(freed_blocks, final_hw)`.
pub fn repack_lists<H: RepackHost>(
    host: &H,
    env: &RepackEnv,
    want_hw: bool,
    mode: RepackMode,
) -> Result<(u64, u32), SiftError> {
    host.phase_visit(RepackVisit::RepackLists);
    let preview = mode == RepackMode::Preview;
    let file_end = if preview { env.nblocks } else { INVALID_BLK };
    let max_pages = (env.nblocks as usize).max(16);

    let mut claimed = false;
    let mut claim_from_data = false;
    let mut meta_only = false;
    let mut slab_moved = false;
    let mut freed_before = 0u64;

    loop {
        host.check_interrupts()?;
        let hw = if want_hw { host.high_water()? } else { 0 };
        let mut cut = INVALID_BLK;
        let mut home: Option<(u32, u32)> = None;
        let mut vacated: Option<SiftFsmSlab> = None;

        let root_buf = host.read_root()?;
        let root = FsmRootPage::decode(&root_buf)?;
        let mut meta_free = root.meta.meta_free_count;
        let lag = host.quarantine_lag(root.meta.quarantine_blocks)?;

        if !want_hw
            && mode != RepackMode::Relist
            && (!env.replayed
                || root.meta.quarantine_head == INVALID_BLK
                || !xid_matured(
                    env.exclusive,
                    env.standby_horizon,
                    env.horizon,
                    lag,
                    env.vacuum_reading,
                    root.root_v2.quarantine_min_safexid,
                ))
        {
            return Ok((freed_before, 0));
        }

        let dir = load_slab_dir_via(host, &root, max_pages)?;
        let mut pages: Vec<u32> = Vec::new();
        let mut q_entries: Vec<SiftFsmExtent> = Vec::new();
        walk_list_via(
            host,
            root.meta.quarantine_head,
            SIFT_FSM_CLASS_QUEUE,
            max_pages,
            "the allocator quarantine",
            &mut pages,
            &mut q_entries,
        )?;

        let mut pending: Vec<SiftFsmExtent> = Vec::new();
        let mut pending_blocks = 0u64;
        let mut pending_summary = SiftFsmRootV2::default();
        let mut added: Vec<(u32, u32)> = Vec::new();
        let mut put_root_exts: Vec<(u32, u32)> = Vec::new();
        let mut put_chain_exts: Vec<(u32, u32)> = Vec::new();
        let mut freed = freed_before;
        let mut metafree = 0u64;
        let mut max_matured = INVALID_FULL_XID;

        for q in q_entries {
            let slab = dir.find(&root, BlockNo::new(q.start));
            let is_meta = slab.is_some();
            let is_matured = env.replayed
                && xid_matured(
                    env.exclusive,
                    env.standby_horizon,
                    env.horizon,
                    lag,
                    env.vacuum_reading,
                    q.fence,
                )
                && (!xid_is_valid(q.fence) || !host.bridge_fenced(q.start, q.nblocks, q.fence)?);
            if !is_matured || (meta_only && !is_meta) {
                if !preview {
                    pending.push(q);
                    pending_blocks += u64::from(q.nblocks);
                    quarantine_note(&mut pending_summary, q.fence);
                }
                continue;
            }
            if xid_follows(q.fence, max_matured) {
                max_matured = q.fence;
            }
            let below = u64::from(blocks_below(q.start, q.nblocks, file_end));
            if let Some(slab_idx) = slab {
                if !preview {
                    if dir.index[slab_idx].page_idx > 0 {
                        put_chain_exts.push((q.start, q.nblocks));
                    } else {
                        put_root_exts.push((q.start, q.nblocks));
                    }
                }
                metafree += below;
            } else {
                added.push((q.start, q.nblocks));
                freed += below;
            }
        }

        if !want_hw
            && mode != RepackMode::Relist
            && if meta_only {
                metafree == 0
            } else {
                root.meta.quarantine_extents as usize == pending.len()
            }
        {
            return Ok((freed_before, 0));
        }

        let mut listed_pages: [Vec<u32>; SIFT_FSM_NCLASSES] = core::array::from_fn(|_| Vec::new());
        let mut listed: Vec<(u32, u32)> = Vec::new();
        if !meta_only {
            for (k, lp) in listed_pages.iter_mut().enumerate() {
                let mut cls_entries = Vec::new();
                walk_list_via(
                    host,
                    root.meta.class_head[k],
                    k as u16,
                    max_pages,
                    "an allocator class",
                    lp,
                    &mut cls_entries,
                )?;
                listed.extend(cls_entries.into_iter().map(|e| (e.start, e.nblocks)));
            }
        }

        let mut idle: Vec<SiftFsmExtent> = Vec::new();
        if want_hw && !meta_only && !claimed {
            idle = slabs_idle_from_table(
                &root.slabs,
                meta_free,
                BlockNo::new(hw),
                env.trim_inner_slabs,
                env.is_index,
                env.is_relation,
            );
            for e in &idle {
                added.push((e.start, e.nblocks));
                meta_free = meta_free.saturating_sub(e.nblocks);
            }
        }

        host.phase_visit(RepackVisit::MergeRuns);
        let merged = merge_runs_and_coalesce(&mut listed, added, !preview, || {
            host.phase_visit(RepackVisit::FinishRun);
        })?;

        if claim_from_data && root.slabs.len() < env.max_root_slabs as usize {
            let need = next_slab_blocks(&root.slabs);
            if need <= merged.largest {
                home = Some((merged.first[need as usize], need));
            }
        }

        if want_hw && !meta_only {
            let start = tail_start(&merged, hw, home);
            if start < hw {
                cut = start;
            }
            if !claimed && !slab_moved && home.is_none() {
                host.phase_visit(RepackVisit::PlanSlabMove);
                if let Some(old) = slab_ending_at(&root.slabs, BlockNo::new(start)).copied() {
                    let mut held = pages_within(&old, &pages);
                    for lp in &listed_pages {
                        held += pages_within(&old, lp);
                    }
                    if let Some(h) = plan_tail_slab_move(
                        &root.slabs,
                        BlockNo::new(start),
                        env.max_root_slabs as usize,
                        merged.largest,
                        &merged.first,
                        held,
                    ) {
                        home = Some((h.start, h.nblocks));
                        vacated = Some(old);
                    }
                }
            }
            if preview {
                let out_hw = match vacated {
                    Some(v) => tail_start(&merged, v.start, home),
                    None => start,
                };
                return Ok((freed + metafree, out_hw));
            }
        }

        host.phase_visit(RepackVisit::SplitRuns);
        let byclass = split_runs(&merged, &listed, home, cut);
        let mut keep = [false; SIFT_FSM_NCLASSES];
        let mut lists_changed = false;
        let mut newpages = 0usize;
        if !meta_only {
            for k in 0..SIFT_FSM_NCLASSES {
                keep[k] = byclass[k].matched == byclass[k].starts.len()
                    && byclass[k].starts.len() == root.meta.class_free_extents[k] as usize
                    && vacated.is_none_or(|v| pages_within(&v, &listed_pages[k]) == 0);
                if !keep[k] {
                    lists_changed = true;
                    newpages += pages_for(byclass[k].starts.len());
                    pages.extend_from_slice(&listed_pages[k]);
                }
            }
        }

        if !lists_changed
            && root.meta.quarantine_extents as usize == pending.len()
            && idle.is_empty()
            && home.is_none()
            && cut == INVALID_BLK
        {
            return Ok((freed_before, hw));
        }

        newpages += queue_pages_for(pending.len());
        let home_nblocks = home.map_or(0, |(_, n)| n);
        if newpages > (meta_free + home_nblocks) as usize
            || (want_hw
                && !meta_only
                && metafree > 0
                && home.is_none()
                && spills_into_empty_tail_slab(
                    &root.slabs,
                    BlockNo::new(hw),
                    meta_free,
                    &idle,
                    newpages as i32,
                ))
        {
            if !meta_only && metafree > 0 {
                meta_only = true;
            } else if !claim_from_data {
                claim_from_data = true;
            } else {
                host.claim_slab()?;
                claimed = true;
                claim_from_data = false;
            }
            continue;
        }

        // When holding AccessExclusiveLock (tail_shrink), standby replay has already
        // resolved lock conflicts against every reader of this relation and holds
        // AccessExclusiveLock until commit; emitting a snapshot conflict here would
        // self-deadlock startup against any standby query queued behind that lock.
        if !env.exclusive {
            host.wal_snapshot_conflict(max_matured)?;
        }
        let mut new_root = root.clone();
        let mut new_dir = dir.clone();
        slabs_drop_in_table(
            &mut new_root.slabs,
            &mut new_root.meta.meta_free_count,
            &idle,
        );
        if let Some((hs, hn)) = home {
            slab_table_insert(&mut new_root.slabs, slab_init(BlockNo::new(hs), hn)?);
            new_root.meta.meta_free_count = new_root.meta.meta_free_count.saturating_add(hn);
        }
        new_dir.reindex(&new_root);

        let mut taken = Vec::with_capacity(newpages);
        let mut take_chain = Vec::new();
        for _ in 0..newpages {
            let Some((blk, owner)) = new_dir.take(&mut new_root, env.meta_move_active)? else {
                return Err(SiftError::corrupt_index(
                    "The allocator ran out of metadata pages during repack.",
                ));
            };
            taken.push(blk.as_u32());
            if owner.as_u32() != SIFT_FSM_BLKNO {
                take_chain.push(blk.as_u32());
            }
        }

        let mut put_chain: Vec<u32> = Vec::new();
        for &(start, nblocks) in &put_root_exts {
            for b in 0..nblocks {
                new_dir.put(&mut new_root, BlockNo::new(start + b))?;
            }
        }
        for &(start, nblocks) in &put_chain_exts {
            for b in 0..nblocks {
                put_chain.push(start + b);
            }
        }
        for &blk in &pages {
            let Some(k) = new_dir.find(&new_root, BlockNo::new(blk)) else {
                return Err(SiftError::corrupt_index(format!(
                    "Block {blk} is freed or taken as a metadata page and is in no metadata slab."
                )));
            };
            if new_dir.index[k].page_idx > 0 {
                put_chain.push(blk);
            } else {
                new_dir.put(&mut new_root, BlockNo::new(blk))?;
            }
        }

        let BuiltRepackPages {
            heads,
            qhead,
            qtail,
            new_blks,
            new_imgs,
        } = build_repack_pages(&taken, &byclass, &keep, meta_only, &pending, &mut || {
            host.phase_visit(RepackVisit::QueueSummarize)
        })?;

        if !meta_only {
            for k in 0..SIFT_FSM_NCLASSES {
                if !keep[k] {
                    new_root.meta.class_head[k] = heads[k];
                    new_root.window_forget(k);
                    new_root.meta.class_free_extents[k] = byclass[k].starts.len() as u32;
                }
            }
        }
        new_root.meta.quarantine_head = qhead;
        new_root.meta.quarantine_tail = qtail;
        new_root.meta.quarantine_extents = pending.len() as u32;
        new_root.meta.quarantine_blocks = pending_blocks;
        new_root.root_v2.quarantine_min_safexid = pending_summary.quarantine_min_safexid;
        new_root.root_v2.quarantine_min_count = pending_summary.quarantine_min_count;

        let mut new_root_buf = root_buf;
        new_root.encode_into(&mut new_root_buf, false)?;
        host.phase_visit(RepackVisit::NewlogWrite);
        host.phase_visit(RepackVisit::RootWrite);
        host.commit_repack(&RepackCommit {
            take_chain,
            new_blks,
            new_imgs,
            new_root: new_root_buf,
            new_hw: if want_hw && cut != INVALID_BLK {
                Some(cut)
            } else {
                None
            },
            put_chain,
        })?;

        freed += metafree;
        claim_from_data = false;
        if vacated.is_some() {
            slab_moved = true;
            freed_before = freed;
            continue;
        }
        if meta_only {
            freed_before = freed;
            meta_only = false;
            continue;
        }
        if want_hw && metafree > 0 {
            host.recycle_tail_slabs()?;
            freed_before = freed;
            continue;
        }
        if want_hw && !claimed && !slab_moved && !idle.is_empty() && cut != INVALID_BLK {
            freed_before = freed;
            continue;
        }
        return Ok((freed, if cut != INVALID_BLK { cut } else { hw }));
    }
}

/// Checks whether a quarantine head page has room for `n` new entries (`queue_head_with_room`).
pub fn queue_head_has_room(page: &[u8; BLCKSZ], n: usize) -> Result<bool, SiftError> {
    let lp = FsmListPage::decode(page, SIFT_FSM_CLASS_QUEUE)?;
    let indexed = (lp.flags & SIFT_FSM_PAGE_DIRECTORY) != 0;
    Ok(lp.entries.len() + n <= SIFT_FSM_QUEUE_CAP && (indexed || lp.next_blk == INVALID_BLK))
}

/// Decides whether `sift_fsm_reclaim_maintenance` can return immediately as idle.
pub fn root_is_maintenance_idle(root_page: &[u8; BLCKSZ]) -> Result<bool, SiftError> {
    let root = FsmRootPage::decode(root_page)?;
    Ok(root.meta.quarantine_blocks == 0
        && root.meta.quarantine_head == INVALID_BLK
        && root.struct_queue.blocks == 0
        && !root_may_recycle(&root))
}

/// Decides whether `sift_fsm_coalesce_lists` should do a full bounded repack instead of
/// a windowed coalesce (`sift_fsm_coalesce_lists` in `reclaim.c`).
pub fn coalesce_lists_should_repack(
    root_page: &[u8; BLCKSZ],
    exclusive: bool,
    standby_horizon: u64,
    horizon: u64,
    lag: u64,
    vacuum_reading: bool,
) -> Result<bool, SiftError> {
    let root = FsmRootPage::decode(root_page)?;
    let list_extents: u64 = root
        .meta
        .class_free_extents
        .iter()
        .map(|&n| u64::from(n))
        .sum();
    Ok(list_extents <= SIFT_FSM_PAGE_CAP as u64
        && (root.meta.quarantine_head == INVALID_BLK
            || xid_matured(
                exclusive,
                standby_horizon,
                horizon,
                lag,
                vacuum_reading,
                root.root_v2.quarantine_min_safexid,
            )))
}

/// Evaluates eligibility and max conflict XID for every entry on a quarantine head page
/// (`reclaim_head` in `reclaim.c`).
pub fn eval_quarantine_head_eligible(
    page: &[u8; BLCKSZ],
    exclusive: bool,
    standby_horizon: u64,
    horizon: u64,
    lag: u64,
    vacuum_reading: bool,
    mut bridge_fenced: impl FnMut(u32, u32, u64) -> Result<bool, SiftError>,
) -> Result<(Vec<bool>, u64), SiftError> {
    let lp = FsmListPage::decode(page, SIFT_FSM_CLASS_QUEUE)?;
    let mut eligible = Vec::with_capacity(lp.entries.len());
    let mut conflict = INVALID_FULL_XID;
    for e in &lp.entries {
        let ok = xid_matured(
            exclusive,
            standby_horizon,
            horizon,
            lag,
            vacuum_reading,
            e.fence,
        ) && (!xid_is_valid(e.fence) || !bridge_fenced(e.start, e.nblocks, e.fence)?);
        if ok && xid_follows(e.fence, conflict) {
            conflict = e.fence;
        }
        eligible.push(ok);
    }
    Ok((eligible, conflict))
}
