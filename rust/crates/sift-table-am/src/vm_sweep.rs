#![forbid(unsafe_code)]

//! Visibility Map sweep engine (`VmPlan`, `VmSweepEngine`, `VmOrphanPrep`,
//! partial-vblock flushing, and vacuum orchestration) for Format 2
//! `sift_table` (`src/table/f2/vm/pg.c`).

pub(crate) use crate::vm_plan::{
    MAX_ALLOC_SIZE, SIFT_META_FLAG_VM_ORPHANS, SIFT_PD_TID_MASK, SIFT_ROCOMPAT_TABLE_VM,
    SIFT_ROCOMPAT_TTL, SIFT_VM_ALL_FROZEN, SIFT_VM_ALL_VISIBLE, vm_stripe, xid_newest,
};
use crate::vm_plan::{
    SIFT_TBL_OFFMASK_WORDS, SIFT_TBL_ROWS_PER_VBLOCK, SIFT_VM_BLOCKS_PER_PAGE,
    SIFT_VM_BLOCKS_PER_WORD, SIFT_VM_WORDS_PER_PAGE, VmGapRange, coalesce_u64_ranges,
    tids_to_vblock_spans, vm_all_swept, vm_compute_orphan_gaps, vm_count_window_vblocks,
    vm_next_sweep_base, vm_orphan_reaped_check, vm_swept_find_idx, vm_words_mark,
};
pub use crate::vm_plan::{SIFT_VM_LOCK_SLOTS, vm_horizon_xid};
use sift_abi::format::SIFT_PART_EXT_EXPIRED;
use sift_abi::format::SIFT_PART_FLAG_ALL_VISIBLE;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::format::SIFT_PART_FLAG_UNFROZEN;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::xid::xid_follows;
use sift_abi::xid::xid_is_normal;

const C_SPAN_SIZE: usize = 32;
const C_PARTIAL_ENTRY_BYTES: usize = 12 + SIFT_TBL_OFFMASK_WORDS * 8;

/// Snapshot of per-relation orphan counter state (`SiftVmOrphanSeen`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VmOrphanSeen {
    pub orphans: u32,
    pub swept: bool,
    pub made: u64,
}

impl VmOrphanSeen {
    #[must_use]
    pub const fn pending(self) -> bool {
        self.orphans != 0 || !self.swept
    }
}

/// Metadata snapshot read at `vm_plan_start`.
#[derive(Copy, Clone, Debug, Default)]
pub struct VmMetaSnap {
    pub next_vblock: u64,
    pub ro_compat_flags: u64,
    pub state_flags: u32,
    pub next_xid: u64,
    pub changes: [u64; SIFT_VM_LOCK_SLOTS],
}

/// Per-part metadata supplied by the host while planning a partition.
#[derive(Copy, Clone, Debug, Default)]
pub struct VmPartDescInfo {
    pub tid_min: u64,
    pub tid_max: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub flags: u32,
    pub ext_flags: u8,
    pub has_dv: bool,
    pub part_id: u32,
    /// Opaque host token (index/address of the `SiftPartDesc` valid for this plan).
    pub part_handle: usize,
}

/// Per-partition snapshot returned by the host during `vm_plan_rel`.
#[derive(Clone, Debug, Default)]
pub struct VmPartitionSnap {
    pub found: bool,
    pub has_col_delta: bool,
    pub col_delta_ok: bool,
    pub col_delta_newest: u64,
    pub part_desc_bytes: usize,
    pub l0_tids: Vec<u64>,
    pub pd_tids: Vec<u64>,
    pub parts: Vec<VmPartDescInfo>,
}

/// Clean part span retained by `VmPlan`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VmCleanSpan {
    pub lo: u64,
    pub hi: u64,
    pub xid: u32,
    pub part_id: u32,
    pub part_handle: usize,
}

/// Partial (under-full) vblock queued for orphan reaping + VM publication.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct VmPartialEntry {
    pub vblock: u32,
    pub horizon: u32,
    pub frozen: bool,
    pub publish: bool,
}

/// Prepared orphan-sweep state held across VACUUM's final dead-TID index pass.
#[derive(Clone, Debug, Default)]
pub struct VmOrphanSweepState {
    pub vblocks: Vec<u32>,
    pub live: Vec<u64>,
    pub gaps: Vec<VmGapRange>,
}

impl VmOrphanSweepState {
    #[must_use]
    pub fn is_reaped(&self, blk: u32, off: u16) -> bool {
        let idx = vm_swept_find_idx(&self.vblocks, blk);
        let live_opt = if self.live.is_empty() {
            None
        } else {
            Some(self.live.as_slice())
        };
        vm_orphan_reaped_check(blk, off, idx, live_opt, &self.gaps)
    }
}

/// Opaque handle returned by `vm_orphan_prep` to PostgreSQL VACUUM.
#[derive(Clone, Debug, Default)]
pub struct VmOrphanPrep {
    pub sweep: VmOrphanSweepState,
    pub complete: bool,
}

/// Host abstraction implemented by `sift-ffi` (and mocked in unit tests).
pub trait VmSweepHost {
    type Err;

    fn vm_active(&mut self) -> Result<bool, Self::Err>;
    fn is_temp_or_recovery(&mut self) -> Result<bool, Self::Err>;
    fn has_indexes(&mut self) -> Result<bool, Self::Err>;
    fn step_spent(&mut self) -> Result<bool, Self::Err>;
    fn ttl_rearm_rocompat(&mut self) -> Result<(), Self::Err>;
    fn recycle_gen(&mut self) -> Result<u64, Self::Err>;
    fn orphan_read(&mut self) -> Result<VmOrphanSeen, Self::Err>;
    fn orphan_clear(&mut self, seen: VmOrphanSeen) -> Result<bool, Self::Err>;
    fn mark_orphans(&mut self) -> Result<(), Self::Err>;
    fn read_meta_snap(&mut self) -> Result<VmMetaSnap, Self::Err>;
    fn recycle_drain_runs(&mut self) -> Result<(), Self::Err>;
    fn lease_floor(&mut self, limit: u64) -> Result<Option<u64>, Self::Err>;
    fn recycle_resv_floor(&mut self, floor: u64) -> Result<u64, Self::Err>;
    fn lease_vblock_cursor(&mut self) -> Result<u64, Self::Err>;
    fn maint_budget_half(&mut self) -> Result<usize, Self::Err>;
    fn vacuum_delay_point(&mut self) -> Result<(), Self::Err>;
    fn check_interrupts(&mut self) -> Result<(), Self::Err>;
    fn plan_reset_arena(&mut self) -> Result<(), Self::Err>;
    fn manifest_count(&mut self) -> Result<usize, Self::Err>;
    fn read_partition_snap(&mut self, idx: usize) -> Result<VmPartitionSnap, Self::Err>;
    fn read_vm_page(
        &mut self,
        base: u64,
        vi: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
        fr: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
    ) -> Result<(), Self::Err>;
    fn scan_part_tids(
        &mut self,
        part_handle: usize,
        part_id: u32,
        lo_vb: u64,
        hi_vb_excl: u64,
        cb: &mut dyn FnMut(u64),
    ) -> Result<(), Self::Err>;
    fn try_lock_stripes(
        &mut self,
        want_mask: u32,
        changes: &[u64; SIFT_VM_LOCK_SLOTS],
    ) -> Result<u32, Self::Err>;
    fn apply_vm_set_and_unlock(
        &mut self,
        base: u64,
        flags: u8,
        horizon: u32,
        idx: &[u16],
        bits: &[u64],
        locked_mask: u32,
    ) -> Result<(), Self::Err>;
    fn reap_indexes_tid_limit(&mut self) -> Result<u64, Self::Err>;
    fn reap_indexes(&mut self, limit: u64, sweep: &VmOrphanSweepState) -> Result<bool, Self::Err>;
    fn warn_incomplete(&mut self) -> Result<(), Self::Err>;
    fn visibilitymap_count(&mut self) -> Result<(u32, u32), Self::Err>;
    fn store_counts(
        &mut self,
        counts: bool,
        all_visible: u32,
        all_frozen: u32,
        total: u64,
        set_flags: u32,
        clear_flags: u32,
    ) -> Result<(), Self::Err>;
    fn recycle_sweep(
        &mut self,
        limit: u64,
        pop_gen_start: u64,
        occ: &[VmGapRange],
    ) -> Result<(), Self::Err>;
}

struct VmPlan {
    clean: Vec<VmCleanSpan>,
    clean_cap: usize,
    unfit: Vec<(u64, u64)>,
    unfit_cap: usize,
    unfrozen: Vec<(u64, u64)>,
    unfrozen_cap: usize,
    floor: u64,
    limit: u64,
    next_xid: u64,
    bytes: usize,
    budget: usize,
    incomplete: bool,
    changes: [u64; SIFT_VM_LOCK_SLOTS],
}

impl VmPlan {
    fn new(meta: &VmMetaSnap, floor: u64, budget: usize) -> Self {
        Self {
            clean: Vec::new(),
            clean_cap: 0,
            unfit: Vec::new(),
            unfit_cap: 0,
            unfrozen: Vec::new(),
            unfrozen_cap: 0,
            floor,
            limit: meta.next_vblock.min(u64::from(INVALID_BLOCK_NUMBER)),
            next_xid: meta.next_xid,
            bytes: 0,
            budget,
            incomplete: false,
            changes: meta.changes,
        }
    }

    fn reserve_span_slot(&mut self, len: usize, cap: &mut usize) -> bool {
        if len < *cap {
            return true;
        }
        let next_cap = if *cap != 0 { cap.saturating_mul(2) } else { 64 };
        self.bytes = self
            .bytes
            .saturating_add(C_SPAN_SIZE.saturating_mul(next_cap.saturating_sub(*cap)));
        if next_cap > i32::MAX as usize || self.bytes > self.budget {
            self.incomplete = true;
            return false;
        }
        *cap = next_cap;
        true
    }

    fn push_clean(&mut self, span: VmCleanSpan) {
        let (len, mut cap) = (self.clean.len(), self.clean_cap);
        if self.reserve_span_slot(len, &mut cap) {
            self.clean_cap = cap;
            self.clean.push(span);
        }
    }

    fn push_unfit(&mut self, lo: u64, hi: u64) {
        let (len, mut cap) = (self.unfit.len(), self.unfit_cap);
        if self.reserve_span_slot(len, &mut cap) {
            self.unfit_cap = cap;
            self.unfit.push((lo, hi));
        }
    }

    fn push_unfrozen(&mut self, lo: u64, hi: u64) {
        let (len, mut cap) = (self.unfrozen.len(), self.unfrozen_cap);
        if self.reserve_span_slot(len, &mut cap) {
            self.unfrozen_cap = cap;
            self.unfrozen.push((lo, hi));
        }
    }

    fn push_tids_unfit(&mut self, tids: &[u64]) {
        if tids.is_empty() || self.incomplete {
            return;
        }
        for (lo, hi) in tids_to_vblock_spans(tids, SIFT_PD_TID_MASK) {
            if self.incomplete {
                break;
            }
            self.push_unfit(lo, hi);
        }
    }

    fn prepare(&mut self) {
        sift_host::sort::sort_unstable_by(&mut self.clean[..], &mut |a, b| {
            a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi))
        });
        let nu = coalesce_u64_ranges(&mut self.unfit);
        self.unfit.truncate(nu);
        let nf = coalesce_u64_ranges(&mut self.unfrozen);
        self.unfrozen.truncate(nf);
    }

    fn clean_bounds(&self) -> Vec<(u64, u64)> {
        self.clean.iter().map(|s| (s.lo, s.hi)).collect()
    }
}

struct CountWindow {
    base: u64,
    nvblocks: u64,
    counts: Vec<u16>,
    counted: bool,
}

impl CountWindow {
    fn new(budget: usize, limit: u64) -> Self {
        let nvblocks = vm_count_window_vblocks(budget, MAX_ALLOC_SIZE, limit);
        Self {
            base: 0,
            nvblocks,
            counts: vec![0u16; nvblocks as usize],
            counted: false,
        }
    }

    fn position(&mut self, b: u64) {
        if b < self.base || b >= self.base.saturating_add(self.nvblocks) {
            self.base = (b / self.nvblocks) * self.nvblocks;
            self.counted = false;
        }
    }
}

#[derive(Default)]
struct VmSweepCursor {
    clean_next: usize,
    unfit_pos: usize,
    unfrozen_pos: usize,
    active: Vec<usize>,
}

fn plan_start<H: VmSweepHost>(
    host: &mut H,
    drain_runs: bool,
) -> Result<Option<(VmMetaSnap, u64)>, H::Err> {
    let meta = host.read_meta_snap()?;
    if (meta.ro_compat_flags & SIFT_ROCOMPAT_TTL) != 0 {
        return Ok(None);
    }
    if drain_runs {
        host.recycle_drain_runs()?;
    }
    let limit = meta.next_vblock.min(u64::from(INVALID_BLOCK_NUMBER));
    let Some(floor0) = host.lease_floor(limit)? else {
        return Ok(None);
    };
    let floor = host.recycle_resv_floor(floor0)?;
    if floor == 0 {
        return Ok(None);
    }
    Ok(Some((meta, floor)))
}

fn plan_all_swept<H: VmSweepHost>(host: &mut H, plan: &VmPlan) -> Result<bool, H::Err> {
    let cursor = host.lease_vblock_cursor()?;
    let meta_nv = if cursor != u64::MAX {
        0
    } else {
        host.read_meta_snap()?.next_vblock
    };
    Ok(vm_all_swept(
        plan.incomplete,
        plan.unfit.len(),
        plan.floor,
        cursor,
        meta_nv,
    ))
}

fn plan_relation<H: VmSweepHost>(
    host: &mut H,
    oldest: u64,
    freeze: u64,
    plan: &mut VmPlan,
    pre_settle: bool,
    keep_dead: bool,
) -> Result<(), H::Err> {
    loop {
        let nentries = host.manifest_count()?;
        let mut split = false;
        for i in 0..nentries {
            if plan.incomplete {
                break;
            }
            host.vacuum_delay_point()?;
            let snap = host.read_partition_snap(i)?;
            if !snap.found {
                split = true;
                break;
            }
            let dx = vm_horizon_xid(snap.col_delta_newest, plan.next_xid);
            let ds = snap.col_delta_ok
                && (!snap.has_col_delta
                    || (snap.col_delta_newest != 0 && snap.col_delta_newest < oldest));
            plan.bytes = plan.bytes.saturating_add(snap.part_desc_bytes);
            plan.push_tids_unfit(&snap.l0_tids);
            plan.push_tids_unfit(&snap.pd_tids);
            for d in &snap.parts {
                let (lo, hi) = if d.tid_max != 0 {
                    (d.tid_min >> 16, d.tid_max >> 16)
                } else {
                    (0, u64::MAX)
                };
                let x = vm_horizon_xid(d.max_xid, plan.next_xid);
                let dvx = vm_horizon_xid(d.dv_max_xid, plan.next_xid);
                let ins = (d.flags & SIFT_PART_FLAG_UNFROZEN) == 0
                    || ((pre_settle || (d.flags & SIFT_PART_FLAG_ALL_VISIBLE) != 0)
                        && d.max_xid < oldest);
                let del = !d.has_dv
                    || (!keep_dead
                        && (pre_settle || (d.flags & SIFT_PART_FLAG_DV_SETTLED) != 0)
                        && d.dv_max_xid < oldest);
                let frz = (d.flags & SIFT_PART_FLAG_UNFROZEN) == 0
                    && !d.has_dv
                    && (d.max_xid == 0 || d.max_xid < freeze);
                if !(ins
                    && del
                    && ds
                    && (d.ext_flags & SIFT_PART_EXT_EXPIRED) == 0
                    && d.tid_max != 0)
                {
                    plan.push_unfit(lo, hi);
                } else {
                    plan.push_clean(VmCleanSpan {
                        lo,
                        hi,
                        xid: xid_newest(xid_newest(x, dvx), dx),
                        part_id: d.part_id,
                        part_handle: d.part_handle,
                    });
                    if !frz {
                        plan.push_unfrozen(lo, hi);
                    }
                }
            }
        }
        if !split || plan.incomplete {
            return Ok(());
        }
        host.check_interrupts()?;
        host.plan_reset_arena()?;
        plan.clean.clear();
        plan.unfit.clear();
        plan.unfrozen.clear();
        plan.clean_cap = 0;
        plan.unfit_cap = 0;
        plan.unfrozen_cap = 0;
        plan.bytes = 0;
    }
}

fn fill_orphan_live<H: VmSweepHost>(
    host: &mut H,
    clean: &[VmCleanSpan],
    partials: &[VmPartialEntry],
    sweep: &mut VmOrphanSweepState,
) -> Result<(), H::Err> {
    sweep.vblocks = partials.iter().map(|p| p.vblock).collect();
    sweep.live.clear();
    if partials.is_empty() {
        return Ok(());
    }
    let n = partials.len();
    sweep.live.resize(n * SIFT_TBL_OFFMASK_WORDS, 0);
    let lo = u64::from(partials[0].vblock);
    let hi = u64::from(partials[n - 1].vblock);
    let vblocks = &sweep.vblocks;
    let live = &mut sweep.live;
    for sp in clean {
        if sp.lo > hi {
            break;
        }
        if sp.hi < lo {
            continue;
        }
        host.scan_part_tids(
            sp.part_handle,
            sp.part_id,
            lo,
            hi.saturating_add(1),
            &mut |tid| {
                let b = (tid >> 16) as u32;
                let of = (tid & 0xFFFF) as u16;
                if u64::from(b) < lo
                    || u64::from(b) > hi
                    || !(1..=SIFT_TBL_ROWS_PER_VBLOCK).contains(&of)
                {
                    return;
                }
                if let Some(ix) = vm_swept_find_idx(vblocks, b) {
                    let of_u = usize::from(of);
                    live[ix * SIFT_TBL_OFFMASK_WORDS + (of_u / 64)] |= 1u64 << (of_u % 64);
                }
            },
        )?;
    }
    Ok(())
}

struct FlushState<'a> {
    plan: &'a VmPlan,
    nindexes: usize,
    orphans: Option<VmOrphanSweepState>,
    skip_partial: bool,
    deferred: bool,
}

fn publish_vm_page_words<H: VmSweepHost>(
    host: &mut H,
    base: u64,
    changes: &[u64; SIFT_VM_LOCK_SLOTS],
    vis: &[u64; SIFT_VM_WORDS_PER_PAGE],
    ufr: &[u64; SIFT_VM_WORDS_PER_PAGE],
    horizon: u32,
) -> Result<(), H::Err> {
    let mut want_mask = 0u32;
    for (w, &v) in vis.iter().enumerate() {
        if v != 0 {
            let stp = vm_stripe((base + (w as u64) * SIFT_VM_BLOCKS_PER_WORD) as u32);
            want_mask |= 1u32 << stp;
        }
    }
    if want_mask == 0 {
        return Ok(());
    }
    let locked_mask = host.try_lock_stripes(want_mask, changes)?;
    let mut idx = [0u16; SIFT_VM_WORDS_PER_PAGE];
    let mut bits = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut n = 0usize;
    let mut fl = SIFT_VM_ALL_VISIBLE;
    for w in 0..SIFT_VM_WORDS_PER_PAGE {
        if vis[w] == 0 {
            continue;
        }
        let stp = vm_stripe((base + (w as u64) * SIFT_VM_BLOCKS_PER_WORD) as u32);
        if (locked_mask & (1u32 << stp)) == 0 {
            continue;
        }
        let fr = vis[w] & !ufr[w];
        idx[n] = w as u16;
        bits[n] = vis[w] | (fr << 1);
        n += 1;
        if fr != 0 {
            fl |= SIFT_VM_ALL_FROZEN;
        }
    }
    host.apply_vm_set_and_unlock(base, fl, horizon, &idx[..n], &bits[..n], locked_mask)
}

fn flush_partials<H: VmSweepHost>(
    host: &mut H,
    partials: &mut Vec<VmPartialEntry>,
    fc: &mut FlushState<'_>,
) -> Result<(), H::Err> {
    let has_gaps = fc.orphans.as_ref().is_some_and(|o| !o.gaps.is_empty());
    if fc.deferred || (partials.is_empty() && !has_gaps) {
        return Ok(());
    }
    if let Some(sw) = fc.orphans.as_mut()
        && fc.nindexes > 0
    {
        let lim = host.reap_indexes_tid_limit()?;
        if lim == 0 {
            fc.deferred = true;
        } else {
            fill_orphan_live(host, &fc.plan.clean, partials, sw)?;
            let done_all = host.reap_indexes(lim, sw)?;
            sw.live.clear();
            sw.gaps.clear();
            fc.deferred = !done_all;
        }
    }
    if !fc.deferred {
        for grp in partials.chunk_by(|a, b| {
            u64::from(a.vblock) / SIFT_VM_BLOCKS_PER_PAGE
                == u64::from(b.vblock) / SIFT_VM_BLOCKS_PER_PAGE
        }) {
            let base =
                (u64::from(grp[0].vblock) / SIFT_VM_BLOCKS_PER_PAGE) * SIFT_VM_BLOCKS_PER_PAGE;
            let mut vis = [0u64; SIFT_VM_WORDS_PER_PAGE];
            let mut ufr = [0u64; SIFT_VM_WORDS_PER_PAGE];
            let mut hz = 0u32;
            let mut any = false;
            for &p in grp {
                if !p.publish {
                    continue;
                }
                any = true;
                let vb = u64::from(p.vblock);
                vm_words_mark(&mut vis, base, vb, vb);
                if !p.frozen {
                    vm_words_mark(&mut ufr, base, vb, vb);
                }
                hz = xid_newest(hz, p.horizon);
            }
            if any {
                publish_vm_page_words(host, base, &fc.plan.changes, &vis, &ufr, hz)?;
            }
        }
    }
    partials.clear();
    Ok(())
}

fn advance_span_cursor(
    spans: &[(u64, u64)],
    pos: &mut usize,
    base: u64,
    last: u64,
    words: &mut [u64; SIFT_VM_WORDS_PER_PAGE],
) {
    while *pos < spans.len() && spans[*pos].1 < base {
        *pos += 1;
    }
    let start = *pos;
    for (offset, &(lo, hi)) in spans[start..].iter().enumerate() {
        if lo > last {
            break;
        }
        vm_words_mark(words, base, lo, hi);
        if hi <= last {
            *pos = start + offset + 1;
        }
    }
}

fn sweep_vm_page<H: VmSweepHost>(
    host: &mut H,
    plan: &VmPlan,
    sw: &mut VmSweepCursor,
    base: u64,
    win: &mut CountWindow,
    partials: &mut Vec<VmPartialEntry>,
    partials_max: usize,
    mut fc: Option<&mut FlushState<'_>>,
    mut ovf: Option<&mut bool>,
) -> Result<u64, H::Err> {
    let mut cl = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut uf = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut uz = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut bl = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut vi = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut fr = [0u64; SIFT_VM_WORDS_PER_PAGE];
    let mut hz = 0u32;
    let last = base + SIFT_VM_BLOCKS_PER_PAGE - 1;

    sw.active.retain(|&idx| plan.clean[idx].hi >= base);
    while sw.clean_next < plan.clean.len() && plan.clean[sw.clean_next].lo <= last {
        if plan.clean[sw.clean_next].hi >= base {
            sw.active.push(sw.clean_next);
        }
        sw.clean_next += 1;
    }
    for &idx in &sw.active {
        let sp = &plan.clean[idx];
        if xid_is_normal(sp.xid) && xid_follows(sp.xid, hz) {
            hz = sp.xid;
        }
        vm_words_mark(&mut cl, base, sp.lo, sp.hi);
    }
    advance_span_cursor(&plan.unfit, &mut sw.unfit_pos, base, last, &mut uf);
    advance_span_cursor(&plan.unfrozen, &mut sw.unfrozen_pos, base, last, &mut uz);
    let bound = plan.floor.min(plan.limit);
    if bound > 0 {
        vm_words_mark(&mut bl, base, 0, bound - 1);
    }
    let mut occ = 0u64;
    let mut ca = 0u64;
    for w in 0..SIFT_VM_WORDS_PER_PAGE {
        occ += u64::from((cl[w] | uf[w]).count_ones());
        cl[w] &= bl[w] & !uf[w];
        ca |= cl[w];
    }
    if ca == 0 {
        return Ok(occ);
    }
    host.read_vm_page(base, &mut vi, &mut fr)?;
    let mut na = 0u64;
    for w in 0..SIFT_VM_WORDS_PER_PAGE {
        na |= (cl[w] & !vi[w]) | ((cl[w] & !uz[w]) & !fr[w]);
    }
    if na == 0 {
        return Ok(occ);
    }
    na = 0;
    for w in 0..SIFT_VM_WORDS_PER_PAGE {
        let mut f = cl[w] & !vi[w];
        while f != 0 {
            let bt = f & f.wrapping_neg();
            f &= f - 1;
            let v = (w as u64) * SIFT_VM_BLOCKS_PER_WORD + u64::from(bt.trailing_zeros() / 2);
            if !win.counted {
                win.counts.fill(0);
                let w_lo = win.base;
                let w_hi = win.base.saturating_add(win.nvblocks);
                for sp in &plan.clean {
                    if sp.lo >= w_hi {
                        break;
                    }
                    if sp.hi < w_lo {
                        continue;
                    }
                    let counts = &mut win.counts;
                    host.scan_part_tids(sp.part_handle, sp.part_id, w_lo, w_hi, &mut |tid| {
                        let vb = tid >> 16;
                        if vb >= w_lo && vb < w_hi {
                            counts[(vb - w_lo) as usize] =
                                counts[(vb - w_lo) as usize].saturating_add(1);
                        }
                    })?;
                }
                win.counted = true;
            }
            let rows = win.counts[(base - win.base + v) as usize];
            if rows == SIFT_TBL_ROWS_PER_VBLOCK {
                continue;
            }
            cl[w] &= !bt;
            if fc.as_deref().is_some_and(|fcs| fcs.skip_partial) {
                continue;
            }
            let keep_entry =
                rows > 0 || fc.is_none() || fc.as_deref().is_some_and(|fcs| fcs.orphans.is_some());
            if keep_entry {
                if partials.len() == partials_max {
                    if let Some(fcs) = fc.as_deref_mut() {
                        flush_partials(host, partials, fcs)?;
                    } else {
                        if let Some(flag) = ovf.as_deref_mut() {
                            *flag = true;
                        }
                        continue;
                    }
                }
                if !fc.as_deref().is_some_and(|fcs| fcs.deferred) {
                    partials.push(VmPartialEntry {
                        vblock: (base + v) as u32,
                        horizon: hz,
                        frozen: (uz[w] & bt) == 0,
                        publish: rows > 0,
                    });
                }
            }
        }
        na |= (cl[w] & !vi[w]) | ((cl[w] & !uz[w]) & !fr[w]);
    }
    if fc.is_some() && na != 0 {
        publish_vm_page_words(host, base, &plan.changes, &cl, &uz, hz)?;
    }
    Ok(occ)
}

/// Safe Rust engine for `sift_tbl_vm_orphan_prep`.
pub fn vm_orphan_prep<H: VmSweepHost>(
    host: &mut H,
    oldest: u64,
) -> Result<(VmOrphanSeen, Option<VmOrphanPrep>), H::Err> {
    if !host.vm_active()? {
        return Ok((VmOrphanSeen::default(), None));
    }
    let now = host.orphan_read()?;
    let meta_flags = host.read_meta_snap()?.state_flags;
    if !now.pending() && (meta_flags & SIFT_META_FLAG_VM_ORPHANS) == 0 {
        return Ok((VmOrphanSeen::default(), None));
    }
    let Some((meta, floor)) = plan_start(host, true)? else {
        return Ok((VmOrphanSeen::default(), None));
    };
    let bdg = host.maint_budget_half()?;
    let plan_budget = (bdg - bdg / 4).min(MAX_ALLOC_SIZE);
    let mut plan = VmPlan::new(&meta, floor, plan_budget);
    let mut win = CountWindow::new(bdg, plan.limit);
    let partials_max =
        (bdg / 4 / C_PARTIAL_ENTRY_BYTES).clamp(1, MAX_ALLOC_SIZE / C_PARTIAL_ENTRY_BYTES);
    let mut partials: Vec<VmPartialEntry> = Vec::new();
    let mut ovf = false;
    plan_relation(host, oldest, oldest, &mut plan, true, false)?;
    if !plan.incomplete {
        plan.prepare();
        let clean_b = plan.clean_bounds();
        let mut sw = VmSweepCursor::default();
        let mut b = vm_next_sweep_base(
            &clean_b,
            &sw.active,
            sw.clean_next,
            &plan.unfit,
            sw.unfit_pos,
            plan.limit,
            0,
        );
        loop {
            if b >= plan.limit || ovf {
                break;
            }
            host.vacuum_delay_point()?;
            win.position(b);
            let _ = sweep_vm_page(
                host,
                &plan,
                &mut sw,
                b,
                &mut win,
                &mut partials,
                partials_max,
                None,
                Some(&mut ovf),
            )?;
            b = vm_next_sweep_base(
                &clean_b,
                &sw.active,
                sw.clean_next,
                &plan.unfit,
                sw.unfit_pos,
                plan.limit,
                b + SIFT_VM_BLOCKS_PER_PAGE,
            );
        }
    }
    let complete = !ovf && plan_all_swept(host, &plan)?;
    let mut sweep = VmOrphanSweepState::default();
    if !plan.incomplete {
        let clean_b = plan.clean_bounds();
        sweep.gaps = vm_compute_orphan_gaps(&clean_b, &plan.unfit, plan.floor.min(plan.limit));
    }
    fill_orphan_live(host, &plan.clean, &partials, &mut sweep)?;
    Ok((now, Some(VmOrphanPrep { sweep, complete })))
}

/// Safe Rust engine for `sift_tbl_vm_vacuum_opts`.
pub fn vm_vacuum_opts<H: VmSweepHost>(
    host: &mut H,
    oldest: u64,
    freeze: u64,
    nindexes: usize,
    already_swept: bool,
    seen: VmOrphanSeen,
    skip_indexes: bool,
) -> Result<bool, H::Err> {
    let vm_on = host.vm_active()?;
    if host.is_temp_or_recovery()? {
        return Ok(true);
    }
    if host.step_spent()? {
        return Ok(false);
    }
    if vm_on {
        host.ttl_rearm_rocompat()?;
    }
    let rgen = host.recycle_gen()?;
    let now = host.orphan_read()?;
    let mut ofl =
        now.pending() || (host.read_meta_snap()?.state_flags & SIFT_META_FLAG_VM_ORPHANS) != 0;
    let same_seen = already_swept && now.made == seen.made && now.orphans == seen.orphans;
    let drain = !skip_indexes && ofl && !same_seen;
    let Some((meta, floor)) = plan_start(host, drain)? else {
        let meta_cur = host.read_meta_snap()?;
        if now.orphans != 0 && (meta_cur.state_flags & SIFT_META_FLAG_VM_ORPHANS) == 0 {
            host.mark_orphans()?;
        }
        return Ok(true);
    };
    ofl |= (meta.state_flags & SIFT_META_FLAG_VM_ORPHANS) != 0;
    let bdg = host.maint_budget_half()?;
    let plan_budget = (bdg - bdg / 4).min(MAX_ALLOC_SIZE);
    let mut plan = VmPlan::new(&meta, floor, plan_budget);
    let mut win = CountWindow::new(bdg, plan.limit);
    let keep_dead = skip_indexes && host.has_indexes()?;
    plan_relation(host, oldest, freeze, &mut plan, false, keep_dead)?;
    if plan.incomplete {
        if vm_on {
            host.warn_incomplete()?;
            if (now.orphans != 0 || host.orphan_read()?.orphans != 0)
                && (meta.state_flags & SIFT_META_FLAG_VM_ORPHANS) == 0
            {
                host.mark_orphans()?;
            }
        }
        return Ok(true);
    }
    if vm_on {
        let partials_max =
            (bdg / 4 / C_PARTIAL_ENTRY_BYTES).clamp(1, MAX_ALLOC_SIZE / C_PARTIAL_ENTRY_BYTES);
        let mut partials: Vec<VmPartialEntry> = Vec::new();
        let nsw = !skip_indexes && ofl && !same_seen;
        plan.prepare();
        let clean_b = plan.clean_bounds();
        let orphans = if nsw {
            Some(VmOrphanSweepState {
                vblocks: Vec::new(),
                live: Vec::new(),
                gaps: vm_compute_orphan_gaps(&clean_b, &plan.unfit, plan.floor.min(plan.limit)),
            })
        } else {
            None
        };
        let mut fc = FlushState {
            plan: &plan,
            nindexes,
            orphans,
            skip_partial: keep_dead,
            deferred: false,
        };
        if (meta.ro_compat_flags & SIFT_ROCOMPAT_TABLE_VM) == 0 {
            host.store_counts(false, 0, 0, 0, 0, 0)?;
        }
        let mut sw = VmSweepCursor::default();
        let mut tot = 0u64;
        let mut b = vm_next_sweep_base(
            &clean_b,
            &sw.active,
            sw.clean_next,
            &plan.unfit,
            sw.unfit_pos,
            plan.limit,
            0,
        );
        loop {
            if b >= plan.limit || fc.deferred {
                break;
            }
            host.vacuum_delay_point()?;
            win.position(b);
            tot += sweep_vm_page(
                host,
                &plan,
                &mut sw,
                b,
                &mut win,
                &mut partials,
                partials_max,
                Some(&mut fc),
                None,
            )?;
            b = vm_next_sweep_base(
                &clean_b,
                &sw.active,
                sw.clean_next,
                &plan.unfit,
                sw.unfit_pos,
                plan.limit,
                b + SIFT_VM_BLOCKS_PER_PAGE,
            );
        }
        flush_partials(host, &mut partials, &mut fc)?;
        if fc.deferred {
            return Ok(false);
        }
        let (av, af) = host.visibilitymap_count()?;
        let mut sf = 0u32;
        let mut cf = 0u32;
        if !skip_indexes && plan_all_swept(host, &plan)? && host.orphan_clear(now)? {
            cf = SIFT_META_FLAG_VM_ORPHANS;
        } else if now.orphans != 0 || host.orphan_read()?.orphans != 0 {
            sf = SIFT_META_FLAG_VM_ORPHANS;
        }
        host.store_counts(true, av, af, tot, sf, cf)?;
    }
    if plan.floor > 0 && !skip_indexes && (nindexes == 0 || (vm_on && (!ofl || already_swept))) {
        let mut occ: Vec<_> = (&plan.clean)
            .into_iter()
            .map(|sp| VmGapRange::new(sp.lo as u32, sp.hi as u32))
            .collect();
        for &(lo, hi) in &plan.unfit {
            occ.push(VmGapRange::new(lo as u32, hi as u32));
        }
        host.recycle_sweep(plan.floor.min(plan.limit), rgen, &occ)?;
    }
    Ok(true)
}
