//! SHM Fixed-Array Vblock Recycle Pool & Reservation Algorithms (`vm/recycle.c`).

use super::state::VmClearRange;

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
        while i != usize::from(self.nruns) {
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
    sift_host::sort::sort_unstable_by_key(&mut merged[..], |r| (r.lo, r.hi));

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
