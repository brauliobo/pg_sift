//! Cache-line-aligned 32-lane guided work-stealing [`MorselQueue`] with monotonic
//! `topn_theta` bound (`src/core/par/morsel.c`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Maximum granules in one guided claim (`8 * 8192` rows).
pub(crate) const MORSEL_MAX: u32 = 8;
/// Maximum cache-line-aligned lanes in one queue.
pub const MORSEL_LANES: usize = 32;

/// One claimed run of contiguous granules within a single part.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
#[repr(C)]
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
    loop {
        if cur >= end {
            return 0;
        }
        match cursor.compare_exchange_weak(cur, end, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return end - cur,
            Err(actual) => cur = actual,
        }
    }
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct MorselLane {
    pub cursor: AtomicU32,
    pub end: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MorselLanePlan {
    pub n_lanes: u32,
    pub total: u32,
    pub total_work: u64,
    pub cum_g: u32,
    pub cum_w: u64,
    pub next_lane: u32,
    pub ends: [u32; MORSEL_LANES],
}
impl MorselLanePlan {
    pub fn new(n_lanes: u32, total: u32, total_work: u64) -> Self {
        Self {
            n_lanes: n_lanes.clamp(1, MORSEL_LANES as u32),
            total,
            total_work,
            cum_g: 0,
            cum_w: 0,
            next_lane: 1,
            ends: [0; MORSEL_LANES],
        }
    }
    pub fn for_parts(
        n_participants: u32,
        parts: &[u32],
        weights: &[u64],
        starts: &mut [core::mem::MaybeUninit<u32>],
    ) -> Option<Self> {
        let (mut total, mut total_work) = (0u32, 0u64);
        for (i, &g) in parts.iter().enumerate() {
            starts[i].write(total);
            total = total.checked_add(g)?;
            if g > 0
                && let Some(&w) = weights.get(i)
            {
                total_work = total_work.saturating_add(if w > 0 { w } else { u64::from(g) });
            }
        }
        starts[parts.len()].write(total);
        let mut plan = Self::new(n_participants, total, total_work);
        if plan.n_lanes > 1 {
            for (&g, &w) in parts.iter().zip(weights) {
                plan.add(g, w);
            }
        }
        Some(plan)
    }
    pub fn add(&mut self, ngranules: u32, work: u64) {
        if ngranules == 0 || self.total_work == 0 {
            return;
        }
        let w = if work > 0 { work } else { u64::from(ngranules) };
        while self.next_lane < self.n_lanes {
            let target = ((self.total_work as f64) * f64::from(self.next_lane)
                / f64::from(self.n_lanes)) as u64;
            if self.cum_w.saturating_add(w) < target {
                break;
            }
            let rem = target.saturating_sub(self.cum_w);
            let off = ((rem as f64) / (w as f64) * f64::from(ngranules) + 0.5) as u32;
            let prev = if self.next_lane > 1 {
                self.ends[(self.next_lane - 2) as usize]
            } else {
                0
            };
            let pos = self
                .cum_g
                .saturating_add(off.min(ngranules))
                .max(prev)
                .min(self.total);
            self.ends[(self.next_lane - 1) as usize] = pos;
            self.next_lane += 1;
        }
        self.cum_g = self.cum_g.saturating_add(ngranules);
        self.cum_w = self.cum_w.saturating_add(w);
    }
    pub fn finish(&mut self) -> &[u32] {
        let n_lanes = (self.n_lanes as usize).clamp(1, MORSEL_LANES);
        if self.total_work == 0 {
            for l in 0..n_lanes {
                self.ends[l] = (u64::from(self.total) * ((l + 1) as u64) / (n_lanes as u64)) as u32;
            }
        } else {
            while (self.next_lane as usize) < n_lanes {
                self.ends[(self.next_lane - 1) as usize] = self.total;
                self.next_lane += 1;
            }
            self.ends[n_lanes - 1] = self.total;
        }
        &self.ends[..n_lanes]
    }
}
pub fn lanes(total: u32, ends: &[u32]) -> impl Iterator<Item = MorselLane> + '_ {
    let mut lo = 0;
    ends.iter().enumerate().map(move |(i, &end)| {
        let cursor = AtomicU32::new(lo);
        lo = if i + 1 == ends.len() {
            total
        } else {
            end.clamp(lo, total)
        };
        MorselLane { cursor, end: lo }
    })
}
#[derive(Debug)]
pub struct MorselQueue<'a> {
    pub n_participants: u32,
    pub active_mask: &'a AtomicU32,
    pub steal_hint: &'a AtomicU32,
    pub lanes: &'a [MorselLane],
    pub part_start: &'a [u32],
}
impl MorselQueue<'_> {
    pub fn drain(&self) -> u32 {
        let mut drained = 0u32;
        for (i, lane) in self.lanes.iter().enumerate() {
            drained = drained.saturating_add(drain_lane_atomic(&lane.cursor, lane.end));
            self.mark_lane_empty(i as u32);
        }
        drained
    }

    fn part_of(&self, g: u32) -> u32 {
        let mut lo = 0usize;
        let mut hi = self.part_start.len() - 1;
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
        let end = lane.end;
        let mut cur = lane.cursor.load(Ordering::Acquire);
        loop {
            if cur >= end {
                break;
            }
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
        let n_lanes = self.lanes.len() as u32;
        if n_lanes == 0 {
            return None;
        }
        let own = participant % n_lanes;
        let sharers = self.n_participants.div_ceil(n_lanes).max(1);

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
            let hint = self.steal_hint.load(Ordering::Relaxed) % n_lanes;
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
                .store((target + 1) % n_lanes, Ordering::Relaxed);
        }
    }
}
