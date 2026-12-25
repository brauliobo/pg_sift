//! Cache-line-aligned 32-lane guided work-stealing [`MorselQueue`] with monotonic
//! `topn_theta` bound (`src/core/par/morsel.c`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Maximum granules in one guided claim (`8 * 8192` rows).
pub const MORSEL_MAX: u32 = 8;
/// Maximum cache-line-aligned lanes in one queue.
pub const MORSEL_LANES: usize = 32;

/// One claimed run of contiguous granules within a single part.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Morsel {
    pub part: u32,
    pub first: u32,
    pub n: u32,
    pub stolen: bool,
}

/// Guided run size for a list with `left` granules remaining across `n_participants`.
///
/// Matches `sift_morsel_run`: largest power of 2 `<= min(left / (4 * n_participants), MORSEL_MAX)`,
/// floored at `1`.
#[inline]
pub const fn morsel_run(left: u32, n_participants: u32) -> u32 {
    let denom = if n_participants == 0 {
        4
    } else {
        n_participants.saturating_mul(4)
    };
    let raw = left / denom;
    let clamped = if raw > MORSEL_MAX { MORSEL_MAX } else { raw };
    if clamped <= 1 {
        1
    } else {
        1u32 << (31 - clamped.leading_zeros())
    }
}

/// Atomically raise an `AtomicU64` bound to `max(current, candidate)` and return the stored value.
#[inline]
pub fn atomic_raise_u64(atom: &AtomicU64, candidate: u64) -> u64 {
    let mut cur = atom.load(Ordering::Relaxed);
    while candidate > cur {
        match atom.compare_exchange_weak(cur, candidate, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return candidate,
            Err(actual) => cur = actual,
        }
    }
    cur
}

/// Atomically drain all remaining granules in one lane `[cursor..end)` and return the count drained.
#[inline]
pub fn drain_lane_atomic(cursor: &AtomicU32, end: u32) -> u32 {
    let mut cur = cursor.load(Ordering::Acquire);
    while cur < end {
        match cursor.compare_exchange_weak(cur, end, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return end - cur,
            Err(actual) => cur = actual,
        }
    }
    0
}

/// Monotonic atomic Top-N threshold (`SiftAtomicBound`), isolated on its own
/// 128-byte cache-line pair to avoid false sharing with lane cursors.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct AtomicBound {
    bits: AtomicU64,
}

impl AtomicBound {
    pub const fn new(initial: u64) -> Self {
        Self {
            bits: AtomicU64::new(initial),
        }
    }

    #[inline]
    pub fn load(&self) -> u64 {
        self.bits.load(Ordering::Acquire)
    }

    /// Monotonically raise the bound to `max(current, candidate)`.
    /// Returns the new stored bound.
    #[inline]
    pub fn raise(&self, candidate: u64) -> u64 {
        atomic_raise_u64(&self.bits, candidate)
    }
}

impl Default for AtomicBound {
    fn default() -> Self {
        Self::new(0)
    }
}

/// Single lane of a [`MorselQueue`], padded to its own 64-byte cache line.
#[repr(C, align(64))]
#[derive(Debug)]
pub struct MorselLane {
    cursor: AtomicU32,
    end: AtomicU32,
}

impl MorselLane {
    const fn new() -> Self {
        Self {
            cursor: AtomicU32::new(0),
            end: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn cursor(&self) -> u32 {
        self.cursor.load(Ordering::Acquire)
    }

    #[inline]
    pub fn end(&self) -> u32 {
        self.end.load(Ordering::Acquire)
    }
}

/// Helper for partitioning granules across lanes proportionally to estimated work.
#[derive(Clone, Debug)]
pub struct MorselLanePlan {
    n_lanes: usize,
    total: u32,
    total_work: u64,
    cum_g: u32,
    cum_w: u64,
    next_lane: usize,
    ends: [u32; MORSEL_LANES],
}

impl MorselLanePlan {
    pub fn new(n_lanes: usize, total: u32, total_work: u64) -> Self {
        Self {
            n_lanes: n_lanes.clamp(1, MORSEL_LANES),
            total,
            total_work,
            cum_g: 0,
            cum_w: 0,
            next_lane: 1,
            ends: [0; MORSEL_LANES],
        }
    }

    pub fn add(&mut self, ngranules: u32, work: u64) {
        if ngranules == 0 || self.total_work == 0 {
            return;
        }
        let w = if work > 0 { work } else { u64::from(ngranules) };
        while self.next_lane < self.n_lanes {
            let target =
                ((self.total_work as f64) * (self.next_lane as f64) / (self.n_lanes as f64)) as u64;
            if self.cum_w.saturating_add(w) < target {
                break;
            }
            let rem = target.saturating_sub(self.cum_w);
            let off = ((rem as f64) / (w as f64) * (ngranules as f64) + 0.5) as u32;
            let prev = if self.next_lane > 1 {
                self.ends[self.next_lane - 2]
            } else {
                0
            };
            let pos = self
                .cum_g
                .saturating_add(off.min(ngranules))
                .max(prev)
                .min(self.total);
            self.ends[self.next_lane - 1] = pos;
            self.next_lane += 1;
        }
        self.cum_g = self.cum_g.saturating_add(ngranules);
        self.cum_w = self.cum_w.saturating_add(w);
    }

    pub fn finish(&mut self) -> &[u32] {
        if self.total_work == 0 {
            for l in 0..self.n_lanes {
                self.ends[l] =
                    (u64::from(self.total) * ((l + 1) as u64) / (self.n_lanes as u64)) as u32;
            }
        } else {
            while self.next_lane < self.n_lanes {
                self.ends[self.next_lane - 1] = self.total;
                self.next_lane += 1;
            }
            self.ends[self.n_lanes - 1] = self.total;
        }
        &self.ends[..self.n_lanes]
    }
}

/// 32-lane cache-line-aligned guided work-stealing morsel queue (`#[repr(C, align(128))]`).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct MorselQueue {
    total: u32,
    n_parts: u32,
    n_participants: u32,
    n_lanes: u32,
    active_mask: AtomicU32,
    steal_hint: AtomicU32,
    lanes: [MorselLane; MORSEL_LANES],
    topn_theta: AtomicBound,
    part_start: Vec<u32>,
}

impl MorselQueue {
    /// Construct a uniform morsel queue over `granules` (one count per part).
    pub fn new(granules: &[u32], n_participants: u32) -> Result<Self, &'static str> {
        Self::new_weighted(granules, None, n_participants)
    }

    /// Construct a morsel queue partitioning lanes by cumulative estimated `work` per part.
    pub fn new_weighted(
        granules: &[u32],
        work: Option<&[u64]>,
        n_participants: u32,
    ) -> Result<Self, &'static str> {
        let n_participants = n_participants.max(1);
        let n_parts = granules.len();
        let mut part_start = Vec::with_capacity(n_parts + 1);
        let mut total: u64 = 0;
        let mut total_work: u64 = 0;

        for (p, &g) in granules.iter().enumerate() {
            part_start.push(total as u32);
            total += u64::from(g);
            if total > u64::from(u32::MAX) {
                return Err("too many granules in one parallel scan");
            }
            if let Some(w_slice) = work
                && g > 0
            {
                let pw = w_slice.get(p).copied().unwrap_or(0);
                total_work = total_work.saturating_add(if pw > 0 { pw } else { u64::from(g) });
            }
        }
        part_start.push(total as u32);
        let n_lanes = (n_participants as usize).min(MORSEL_LANES);

        let mut q = Self {
            total: total as u32,
            n_parts: n_parts as u32,
            n_participants,
            n_lanes: n_lanes as u32,
            active_mask: AtomicU32::new(0),
            steal_hint: AtomicU32::new(0),
            lanes: core::array::from_fn(|_| MorselLane::new()),
            topn_theta: AtomicBound::new(0),
            part_start,
        };

        if let Some(w_slice) = work
            && total_work > 0
            && n_lanes > 1
        {
            let mut plan = MorselLanePlan::new(n_lanes, q.total, total_work);
            for (p, &g) in granules.iter().enumerate() {
                plan.add(g, w_slice.get(p).copied().unwrap_or(0));
            }
            let ends = plan.finish();
            q.set_lanes(ends);
        } else {
            let mut ends = [0u32; MORSEL_LANES];
            for (l, dst) in ends.iter_mut().enumerate().take(n_lanes) {
                *dst = (total * ((l + 1) as u64) / (n_lanes as u64)) as u32;
            }
            q.set_lanes(&ends[..n_lanes]);
        }
        Ok(q)
    }

    /// Re-partition lanes using monotonic end offsets (`lane_ends.len() >= n_lanes`).
    pub fn set_lanes(&mut self, lane_ends: &[u32]) {
        let mut mask = 0u32;
        let mut lo = 0u32;
        let n_lanes = self.n_lanes as usize;
        for l in 0..n_lanes {
            let hi = if l + 1 == n_lanes {
                self.total
            } else {
                lane_ends
                    .get(l)
                    .copied()
                    .unwrap_or(self.total)
                    .max(lo)
                    .min(self.total)
            };
            self.lanes[l].cursor.store(lo, Ordering::Relaxed);
            self.lanes[l].end.store(hi, Ordering::Relaxed);
            if lo < hi {
                mask |= 1u32 << l;
            }
            lo = hi;
        }
        self.active_mask.store(mask, Ordering::Release);
        self.steal_hint.store(0, Ordering::Release);
    }

    #[inline]
    pub const fn total(&self) -> u32 {
        self.total
    }

    #[inline]
    pub const fn n_parts(&self) -> u32 {
        self.n_parts
    }

    #[inline]
    pub const fn n_lanes(&self) -> u32 {
        self.n_lanes
    }

    #[inline]
    pub fn active_mask(&self) -> u32 {
        self.active_mask.load(Ordering::Acquire)
    }

    #[inline]
    pub fn theta_load(&self) -> u64 {
        self.topn_theta.load()
    }

    #[inline]
    pub fn theta_raise(&self, bits: u64) -> u64 {
        self.topn_theta.raise(bits)
    }

    fn part_of(&self, g: u32) -> u32 {
        let mut lo = 0usize;
        let mut hi = self.n_parts as usize;
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.part_start[mid] <= g {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo as u32
    }

    fn lane_claim(&self, lane: &MorselLane, sharers: u32) -> Option<Morsel> {
        let end = lane.end.load(Ordering::Acquire);
        let mut cur = lane.cursor.load(Ordering::Acquire);
        while cur < end {
            let part = self.part_of(cur);
            let part_end = self.part_start[part as usize + 1];
            let run = morsel_run(end - cur, sharers).min(part_end - cur);
            match lane.cursor.compare_exchange_weak(
                cur,
                cur + run,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Morsel {
                        part,
                        first: cur - self.part_start[part as usize],
                        n: run,
                        stolen: false,
                    });
                }
                Err(actual) => cur = actual,
            }
        }
        None
    }

    #[inline]
    fn mark_lane_empty(&self, lane_idx: u32) {
        let bit = 1u32 << lane_idx;
        if (self.active_mask.load(Ordering::Acquire) & bit) != 0 {
            self.active_mask.fetch_and(!bit, Ordering::AcqRel);
        }
    }

    /// Claim the next guided morsel for `participant` (`0..n_participants`),
    /// stealing from another active lane via `active_mask` + `steal_hint` once its
    /// home lane is exhausted.
    pub fn claim(&self, participant: u32) -> Option<Morsel> {
        if self.n_lanes == 0 || self.total == 0 {
            return None;
        }
        let own = participant % self.n_lanes;
        let sharers = self.n_participants.div_ceil(self.n_lanes).max(1);

        if (self.active_mask.load(Ordering::Acquire) & (1u32 << own)) != 0 {
            if let Some(m) = self.lane_claim(&self.lanes[own as usize], sharers) {
                return Some(m);
            }
            self.mark_lane_empty(own);
        }

        loop {
            let mask = self.active_mask.load(Ordering::Acquire);
            if mask == 0 {
                return None;
            }
            let hint = self.steal_hint.load(Ordering::Relaxed) % self.n_lanes;
            let target = if (mask & (1u32 << hint)) != 0 {
                hint
            } else {
                let hi = mask & (!0u32 << hint);
                let chosen = (if hi != 0 { hi } else { mask }).trailing_zeros();
                self.steal_hint.store(chosen, Ordering::Relaxed);
                chosen
            };
            if let Some(mut m) = self.lane_claim(&self.lanes[target as usize], self.n_participants)
            {
                m.stolen = true;
                return Some(m);
            }
            self.mark_lane_empty(target);
            self.steal_hint
                .store((target + 1) % self.n_lanes, Ordering::Relaxed);
        }
    }

    /// Atomically consume all unclaimed granules across every lane and return the count drained.
    pub fn drain(&self) -> u32 {
        let mut drained = 0u32;
        for l in 0..(self.n_lanes as usize) {
            let lane = &self.lanes[l];
            let end = lane.end.load(Ordering::Acquire);
            drained = drained.saturating_add(drain_lane_atomic(&lane.cursor, end));
            self.mark_lane_empty(l as u32);
        }
        drained
    }
}
