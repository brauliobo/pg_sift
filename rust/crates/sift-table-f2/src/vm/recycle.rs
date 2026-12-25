//! Per-relation orphan tracking (`orphan_count.c`), single-pass index orphan
//! sweep (`orphan.c`), generation-stamped closed-empty vblock recycling
//! (`recycle.c`), and V1–V5 `VmVacuumPass` (`vm.c`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use sift_f2_l0::{tid_block, tid_offset};

use crate::vm::state::{
    SIFT_VM_ALL_FROZEN, SIFT_VM_ALL_VISIBLE, VmBitmap, VmClearRange, VmLeaseTable,
};

/// Snapshot of orphan counts read by `VACUUM` (`SiftVmOrphanSeen`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VmOrphanSeen {
    pub orphans: u32,
    pub swept: bool,
    pub made: u64,
}

impl VmOrphanSeen {
    #[inline]
    pub const fn orphans_pending(self) -> bool {
        self.orphans != 0 || !self.swept
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct OrphanEntry {
    orphans: u32,
    swept: bool,
    made: u64,
}

/// Per-relation orphan counter table (`orphan_count.c`).
#[derive(Debug)]
pub struct OrphanTracker {
    next_made: AtomicU64,
    entries: Mutex<HashMap<u32, OrphanEntry>>,
}

impl Default for OrphanTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl OrphanTracker {
    pub fn new() -> Self {
        Self {
            next_made: AtomicU64::new(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub fn ensure(&self, rel_id: u32) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(rel_id).or_insert_with(|| OrphanEntry {
            orphans: 0,
            swept: false,
            made: self.next_made.fetch_add(1, Ordering::Relaxed),
        });
    }

    pub fn note(&self, rel_id: u32) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = map.entry(rel_id).or_insert_with(|| OrphanEntry {
            orphans: 0,
            swept: false,
            made: self.next_made.fetch_add(1, Ordering::Relaxed),
        });
        e.orphans = e.orphans.saturating_add(1);
    }

    pub fn read(&self, rel_id: u32) -> VmOrphanSeen {
        self.ensure(rel_id);
        let map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let e = map.get(&rel_id).copied().unwrap_or_default();
        VmOrphanSeen {
            orphans: e.orphans,
            swept: e.swept,
            made: e.made,
        }
    }

    /// Marks the relation swept and clears the orphan count if no new orphan was
    /// noted since `seen` was read (`sift_tbl_vm_orphan_clear`).
    pub fn clear(&self, rel_id: u32, seen: VmOrphanSeen) -> bool {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(e) = map.get_mut(&rel_id) else {
            return false;
        };
        if e.made != seen.made || e.orphans != seen.orphans {
            return false;
        }
        e.orphans = 0;
        e.swept = true;
        true
    }
}

/// Single-pass index sweep bitmap merging dead TIDs + orphan index entries
/// (`SiftVmOrphanPrep` in `table/f2/vm/orphan.c`).
#[derive(Clone, Debug, Default)]
pub struct OrphanPrep {
    /// Live offset bitmaps for partial closed vblocks: `vblock -> set of live offsets`.
    live_offsets: BTreeMap<u32, BTreeSet<u16>>,
    /// Completely empty gap ranges below `limit` where every index TID is an orphan.
    gaps: Vec<VmClearRange>,
    /// Explicit dead TIDs to delete in the same pass.
    dead_tids: BTreeSet<u64>,
    pub complete: bool,
}

impl OrphanPrep {
    /// Builds an [`OrphanPrep`] covering `0..limit` given live TIDs in closed
    /// vblocks and explicit dead TIDs.
    pub fn build(limit: u32, live_tids: &[u64], dead_tids: &[u64]) -> Self {
        let mut live_offsets: BTreeMap<u32, BTreeSet<u16>> = BTreeMap::new();
        for &tid in live_tids {
            let vb = tid_block(tid);
            if vb < limit {
                live_offsets.entry(vb).or_default().insert(tid_offset(tid));
            }
        }
        let mut gaps = Vec::new();
        let mut cur_lo: Option<u32> = None;
        for vb in 0..limit {
            if !live_offsets.contains_key(&vb) {
                if cur_lo.is_none() {
                    cur_lo = Some(vb);
                }
            } else if let Some(lo) = cur_lo.take() {
                gaps.push(VmClearRange::new(lo, vb - 1));
            }
        }
        if let Some(lo) = cur_lo {
            gaps.push(VmClearRange::new(lo, limit - 1));
        }

        Self {
            live_offsets,
            gaps,
            dead_tids: dead_tids.iter().copied().collect(),
            complete: true,
        }
    }

    /// Returns true if an index entry pointing to `tid` should be reaped in the
    /// single-pass `index_bulk_delete` callback (`sift_tbl_vm_orphan_prep_reaped`).
    pub fn should_reap(&self, tid: u64) -> bool {
        if self.dead_tids.contains(&tid) {
            return true;
        }
        let vb = tid_block(tid);
        if self.gaps.iter().any(|g| g.contains(vb)) {
            return true;
        }
        if let Some(live) = self.live_offsets.get(&vb) {
            return !live.contains(&tid_offset(tid));
        }
        false
    }

    pub fn gap_ranges(&self) -> &[VmClearRange] {
        &self.gaps
    }
}

// ---------------------------------------------------------------------------
// Closed Empty Vblock Recycling (`table/f2/vm/recycle.c`)
// ---------------------------------------------------------------------------

/// Recycled contiguous vblock run handed to a backend's `TidPool`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RecycledRun {
    pub start_vblock: u64,
    pub count: u64,
    pub resv_token: u64,
}

#[derive(Debug, Default)]
struct RecycleState {
    /// Available empty closed vblock runs `[lo, hi]` (inclusive).
    free_runs: Vec<(u64, u64)>,
    /// In-flight unconfirmed pops `token -> floor_vblock`.
    pending_resv: HashMap<u64, u64>,
    pop_gen: u64,
    next_token: u64,
}

/// Generation-stamped closed-empty vblock freelist with reservation floor and
/// confirm tokens (`table/f2/vm/recycle.c`).
#[derive(Debug, Default)]
pub struct VblockRecycler {
    state: Mutex<RecycleState>,
}

impl VblockRecycler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_gen(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_gen
    }

    /// Pops up to `want` (at least `min_want`) recycled vblocks before bumping Block 0.
    pub fn pop(&self, want: u64, min_want: u64) -> Option<RecycledRun> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let idx = st
            .free_runs
            .iter()
            .position(|&(lo, hi)| (hi - lo + 1) >= min_want)?;
        let (lo, hi) = st.free_runs[idx];
        let avail = hi - lo + 1;
        let take = avail.min(want);
        if take == avail {
            st.free_runs.remove(idx);
        } else {
            st.free_runs[idx] = (lo + take, hi);
        }
        st.pop_gen = st.pop_gen.saturating_add(1);
        st.next_token = st.next_token.saturating_add(1);
        let token = st.next_token;
        st.pending_resv.insert(token, lo);
        Some(RecycledRun {
            start_vblock: lo,
            count: take,
            resv_token: token,
        })
    }

    /// Confirms that the popping backend published its writer lease for `resv_token`.
    pub fn confirm(&self, resv_token: u64) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending_resv.remove(&resv_token);
    }

    /// Lowest vblock currently held in an unconfirmed pop (`sift_tbl_vm_recycle_resv_floor`).
    pub fn resv_floor(&self) -> Option<u64> {
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending_resv.values().copied().min()
    }

    /// Sweeps empty closed vblocks in `[0, limit)` not covered by `occupied`,
    /// rejecting the sweep if `pop_gen` changed concurrently since `pop_gen_start`.
    pub fn sweep_empty(&self, limit: u64, pop_gen_start: u64, occupied: &[VmClearRange]) -> usize {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.pop_gen != pop_gen_start || limit == 0 {
            return 0;
        }
        let mut sorted: Vec<(u64, u64)> = occupied
            .iter()
            .map(|r| (u64::from(r.lo), u64::from(r.hi)))
            .collect();
        sorted.sort_unstable();

        let mut added_blocks = 0usize;
        let mut cursor = 0u64;
        for (lo, hi) in sorted {
            if lo >= limit {
                break;
            }
            if lo > cursor {
                let end = (lo - 1).min(limit - 1);
                added_blocks += (end - cursor + 1) as usize;
                push_coalesced(&mut st.free_runs, cursor, end);
            }
            cursor = cursor.max(hi.saturating_add(1));
        }
        if cursor < limit {
            let end = limit - 1;
            added_blocks += (end - cursor + 1) as usize;
            push_coalesced(&mut st.free_runs, cursor, end);
        }
        added_blocks
    }

    pub fn drain_all(&self) {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.free_runs.clear();
        st.pending_resv.clear();
    }

    pub fn available_blocks(&self) -> u64 {
        let st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.free_runs.iter().map(|&(lo, hi)| hi - lo + 1).sum()
    }
}

fn push_coalesced(runs: &mut Vec<(u64, u64)>, lo: u64, hi: u64) {
    runs.push((lo, hi));
    runs.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(runs.len());
    for (s, e) in runs.drain(..) {
        if let Some(last) = merged.last_mut()
            && s <= last.1.saturating_add(1)
        {
            last.1 = last.1.max(e);
            continue;
        }
        merged.push((s, e));
    }
    *runs = merged;
}

// ---------------------------------------------------------------------------
// V1–V5 VM Vacuum Pass (`table/f2/vm/vm.c`)
// ---------------------------------------------------------------------------

/// Input snapshot describing vblock state for a V1–V5 visibility-map pass.
#[derive(Clone, Debug)]
pub struct VmVacuumInput {
    pub rel_id: u32,
    pub reserved_vblocks: u64,
    pub oldest_fxid: u64,
    pub freeze_fxid: u64,
    /// Vblocks that currently hold rows in any L0 slab (violates V2).
    pub slab_vblocks: BTreeSet<u32>,
    /// Vblocks with uncommitted/unsettled deletion vectors or pending deletes (violates V4).
    pub dirty_del_vblocks: BTreeSet<u32>,
    /// Vblocks touched by any column-delta chain (violates V5).
    pub col_delta_vblocks: BTreeSet<u32>,
    /// Per-vblock newest inserter full-XID for occupied vblocks (`max_xmin`).
    pub vblock_max_xmin: BTreeMap<u32, u64>,
}

/// Summary produced by [`VmVacuumPass::run`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VmVacuumReport {
    pub closed_limit: u64,
    pub marked_visible: usize,
    pub marked_frozen: usize,
    pub recycled_vblocks: usize,
    pub orphans_cleared: bool,
}

/// Pure-Rust V1–V5 Visibility Map vacuum pass.
#[derive(Copy, Clone, Debug, Default)]
pub struct VmVacuumPass;

impl VmVacuumPass {
    /// Evaluates V1–V5 invariants, marks eligible closed vblocks all-visible /
    /// all-frozen, clears orphan state when swept, and recycles completely empty
    /// closed vblocks.
    pub fn run(
        input: &VmVacuumInput,
        leases: &VmLeaseTable,
        orphans: &OrphanTracker,
        recycler: &VblockRecycler,
        vm: &mut VmBitmap,
        already_swept: bool,
    ) -> VmVacuumReport {
        let seen = orphans.read(input.rel_id);
        let pop_gen_start = recycler.current_gen();

        // V1: Closed limit bounded by active leases, reserved vblocks, and unconfirmed pops.
        let mut limit = leases.closed_limit(input.reserved_vblocks);
        if let Some(floor) = recycler.resv_floor() {
            limit = limit.min(floor);
        }

        let mut report = VmVacuumReport {
            closed_limit: limit,
            ..VmVacuumReport::default()
        };

        let mut occupied_ranges = Vec::new();
        for (&vb, &max_xmin) in &input.vblock_max_xmin {
            occupied_ranges.push(VmClearRange::new(vb, vb));
            if u64::from(vb) >= limit {
                continue;
            }
            // V2: no slab rows, V4: no active deletes, V5: no col deltas.
            if input.slab_vblocks.contains(&vb)
                || input.dirty_del_vblocks.contains(&vb)
                || input.col_delta_vblocks.contains(&vb)
            {
                continue;
            }
            // V3: every inserter older than oldest active snapshot.
            if max_xmin >= input.oldest_fxid {
                continue;
            }
            let mut bits = SIFT_VM_ALL_VISIBLE;
            if max_xmin < input.freeze_fxid {
                bits |= SIFT_VM_ALL_FROZEN;
            }
            let was_vis = vm.is_all_visible(vb);
            let was_froz = vm.is_all_frozen(vb);
            if vm.set(vb, bits) {
                if !was_vis && vm.is_all_visible(vb) {
                    report.marked_visible += 1;
                }
                if !was_froz && vm.is_all_frozen(vb) {
                    report.marked_frozen += 1;
                }
            }
        }

        if already_swept || !seen.orphans_pending() {
            report.orphans_cleared = orphans.clear(input.rel_id, seen);
        }

        // Recycle completely empty closed vblocks below `limit` (only when orphans are clear).
        if report.orphans_cleared && limit > 0 {
            report.recycled_vblocks = recycler.sweep_empty(limit, pop_gen_start, &occupied_ranges);
        }

        report
    }
}

// ---------------------------------------------------------------------------
// SHM Fixed-Array Vblock Recycle Pool & Reservation Algorithms (`vm/recycle.c`)
// ---------------------------------------------------------------------------

pub const SIFT_VBLK_RUNS_PER_REL: usize = 128;
pub const SIFT_VBLK_MAX_RESV: usize = 64;
const INVALID_VBLK: u32 = u32::MAX;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ShmVblkRun {
    pub lo: u32,
    pub count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ShmVblkResv {
    pub lo: u32,
    pub count: u32,
    pub token: u64,
}

/// Fixed-capacity SHM relation pool matching `SiftVblkRelPool` (`src/table/f2/vm/recycle.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ShmVblkRelPool {
    pub pop_gen: u64,
    pub next_token: u64,
    pub nruns: u16,
    pub nresv: u16,
    pub pad: u32,
    pub runs: [ShmVblkRun; SIFT_VBLK_RUNS_PER_REL],
    pub resv: [ShmVblkResv; SIFT_VBLK_MAX_RESV],
}

impl Default for ShmVblkRelPool {
    fn default() -> Self {
        Self {
            pop_gen: 0,
            next_token: 0,
            nruns: 0,
            nresv: 0,
            pad: 0,
            runs: [ShmVblkRun::default(); SIFT_VBLK_RUNS_PER_REL],
            resv: [ShmVblkResv::default(); SIFT_VBLK_MAX_RESV],
        }
    }
}

/// Computes the 64-bit SHM dhash key for `loc` in the vblock recycle table.
#[inline]
pub const fn vm_recycle_hash64(loc: sift_shm::RelFileLocator) -> u64 {
    let k = ((loc.db_oid as u64) << 32) | (loc.spc_oid as u64);
    sift_shm::fmix64(sift_shm::fold64(k, loc.rel_number as u64))
}

impl ShmVblkRelPool {
    pub fn insert_run_raw(&mut self, lo: u32, count: u32) {
        if count == 0 {
            return;
        }
        let mut mlo = u64::from(lo);
        let mut mhi = mlo + u64::from(count);
        let mut i = 0usize;
        while i < usize::from(self.nruns) {
            let rlo = u64::from(self.runs[i].lo);
            let rhi = rlo + u64::from(self.runs[i].count);
            if rlo <= mhi && rhi >= mlo {
                mlo = mlo.min(rlo);
                mhi = mhi.max(rhi);
                self.nruns -= 1;
                self.runs[i] = self.runs[usize::from(self.nruns)];
            } else {
                i += 1;
            }
        }
        let mcount = (mhi - mlo).min(u64::from(u32::MAX)) as u32;
        let run = ShmVblkRun {
            lo: mlo as u32,
            count: mcount,
        };
        if usize::from(self.nruns) < SIFT_VBLK_RUNS_PER_REL {
            let idx = usize::from(self.nruns);
            self.runs[idx] = run;
            self.nruns += 1;
        } else {
            let mut smallest = 0usize;
            for idx in 1..usize::from(self.nruns) {
                if self.runs[idx].count < self.runs[smallest].count {
                    smallest = idx;
                }
            }
            if mcount > self.runs[smallest].count {
                self.runs[smallest] = run;
            }
        }
    }

    pub fn push_excluding_resv(&mut self, lo: u64, hi: u64) {
        if lo >= hi {
            return;
        }
        for i in 0..usize::from(self.nresv) {
            let rlo = u64::from(self.resv[i].lo);
            let rhi = rlo + u64::from(self.resv[i].count);
            if hi <= rlo || lo >= rhi {
                continue;
            }
            if lo < rlo {
                self.push_excluding_resv(lo, rlo);
            }
            if hi > rhi {
                self.push_excluding_resv(rhi, hi);
            }
            return;
        }
        self.insert_run_raw(lo as u32, (hi - lo).min(u64::from(u32::MAX)) as u32);
    }

    /// Pops `(out_blk, take, token)` for the lowest run with `count >= min_want`.
    pub fn pop_lowest(&mut self, want: u64, min_want: u64) -> (u32, u32, u64) {
        if self.nruns == 0 || usize::from(self.nresv) >= SIFT_VBLK_MAX_RESV {
            return (INVALID_VBLK, 0, 0);
        }
        let mut best: Option<usize> = None;
        for i in 0..usize::from(self.nruns) {
            if u64::from(self.runs[i].count) >= min_want
                && best.is_none_or(|b| self.runs[i].lo < self.runs[b].lo)
            {
                best = Some(i);
            }
        }
        let Some(b) = best else {
            return (INVALID_VBLK, 0, 0);
        };
        let out = self.runs[b].lo;
        let take = want.min(u64::from(self.runs[b].count)) as u32;
        if take < self.runs[b].count {
            self.runs[b].lo += take;
            self.runs[b].count -= take;
        } else {
            self.nruns -= 1;
            self.runs[b] = self.runs[usize::from(self.nruns)];
        }
        self.pop_gen = self.pop_gen.wrapping_add(1);
        self.next_token = self.next_token.wrapping_add(1);
        if self.next_token == 0 {
            self.next_token = self.next_token.wrapping_add(1);
        }
        let tok = self.next_token;
        let ridx = usize::from(self.nresv);
        if ridx < SIFT_VBLK_MAX_RESV {
            self.resv[ridx] = ShmVblkResv {
                lo: out,
                count: take,
                token: tok,
            };
            self.nresv += 1;
        }
        (out, take, tok)
    }

    pub fn confirm_resv(&mut self, token: u64) {
        for i in 0..usize::from(self.nresv) {
            if self.resv[i].token == token {
                self.nresv -= 1;
                self.resv[i] = self.resv[usize::from(self.nresv)];
                return;
            }
        }
    }

    pub fn push_batch(&mut self, pop_gen_start: u64, gaps: &[VmClearRange]) {
        if self.pop_gen != pop_gen_start {
            return;
        }
        for g in gaps {
            self.push_excluding_resv(u64::from(g.lo), u64::from(g.hi) + 1);
        }
    }

    pub fn clamp_resv_floor(&self, mut floor: u64) -> u64 {
        for i in 0..usize::from(self.nresv) {
            if self.resv[i].count > 0 && u64::from(self.resv[i].lo) < floor {
                floor = u64::from(self.resv[i].lo);
            }
        }
        floor
    }
}

/// Computes empty vblock gap ranges in `[0, limit)` excluding `occ` and optional
/// active reservations in `snap`, invoking `flush` in batches of up to `SIFT_VBLK_RUNS_PER_REL`.
pub fn vm_recycle_compute_gaps(
    limit: u64,
    occ: &[VmClearRange],
    snap: Option<&ShmVblkRelPool>,
    mut flush: impl FnMut(&mut [VmClearRange]),
) {
    if limit == 0 {
        return;
    }
    let mut merged: Vec<VmClearRange> = occ.to_vec();
    if let Some(pool) = snap {
        for i in 0..usize::from(pool.nresv) {
            let r = pool.resv[i];
            if r.count > 0 {
                merged.push(VmClearRange {
                    lo: r.lo,
                    hi: r.lo.saturating_add(r.count - 1),
                });
            }
        }
    }
    merged.sort_unstable_by_key(|r| (r.lo, r.hi));

    let mut gaps = [VmClearRange::default(); SIFT_VBLK_RUNS_PER_REL];
    let mut ngaps = 0usize;
    let mut cur = 0u64;

    for r in &merged {
        if cur >= limit {
            break;
        }
        if u64::from(r.lo) > cur {
            let gap_hi = u64::from(r.lo).min(limit) - 1;
            let cnt = (gap_hi - cur + 1).min(u64::from(u32::MAX)) as u32;
            gaps[ngaps] = VmClearRange {
                lo: cur as u32,
                hi: (cur + u64::from(cnt) - 1) as u32,
            };
            ngaps += 1;
            if ngaps == SIFT_VBLK_RUNS_PER_REL {
                flush(&mut gaps[..ngaps]);
                ngaps = 0;
            }
        }
        let next = u64::from(r.hi) + 1;
        if next > cur {
            cur = next;
        }
    }
    if cur < limit {
        let cnt = (limit - cur).min(u64::from(u32::MAX)) as u32;
        gaps[ngaps] = VmClearRange {
            lo: cur as u32,
            hi: (cur + u64::from(cnt) - 1) as u32,
        };
        ngaps += 1;
    }
    if ngaps > 0 {
        flush(&mut gaps[..ngaps]);
    }
}

/// Backend-local active checkout reservation tracker (`before_shmem_exit`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ActiveResvTracker {
    active: bool,
    loc: sift_shm::RelFileLocator,
    token: u64,
}

impl ActiveResvTracker {
    pub fn set(&mut self, loc: sift_shm::RelFileLocator, token: u64) {
        self.active = true;
        self.loc = loc;
        self.token = token;
    }

    pub fn clear(&mut self, loc: Option<sift_shm::RelFileLocator>, token: u64) {
        if !self.active {
            return;
        }
        if let Some(l) = loc
            && self.loc == l
            && (token == 0 || self.token == token)
        {
            self.active = false;
        }
    }

    pub fn clear_db(&mut self, db: u32) {
        if self.active && self.loc.db_oid == db {
            self.active = false;
        }
    }

    pub fn take_exit(&mut self) -> Option<(sift_shm::RelFileLocator, u64)> {
        if !self.active {
            return None;
        }
        self.active = false;
        Some((self.loc, self.token))
    }
}
