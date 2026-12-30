//! Cache-line-aligned 32-lane guided work-stealing [`MorselQueue`] with monotonic
//! `topn_theta` bound (`src/core/par/morsel.c`).

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Maximum granules in one guided claim (`8 * 8192` rows).
pub(crate) const MORSEL_MAX: u32 = 8;
/// Maximum cache-line-aligned lanes in one queue.
pub const MORSEL_LANES: usize = 32;

/// One claimed run of contiguous granules within a single part.
#[repr(C)]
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
    let denom = if n_participants == 0 { 4 } else { n_participants.saturating_mul(4) };
    let raw = left / denom;
    let clamped = if raw > MORSEL_MAX { MORSEL_MAX } else { raw };
    if clamped <= 1 { 1 } else { 1u32 << (31 - clamped.leading_zeros()) }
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
            let target = ((self.total_work as f64) * (self.next_lane as f64) / (self.n_lanes as f64)) as u64;
            if self.cum_w.saturating_add(w) < target {
                break;
            }
            let rem = target.saturating_sub(self.cum_w);
            let off = ((rem as f64) / (w as f64) * (ngranules as f64) + 0.5) as u32;
            let prev = if self.next_lane > 1 { self.ends[self.next_lane - 2] } else { 0 };
            let pos = self.cum_g.saturating_add(off.min(ngranules)).max(prev).min(self.total);
            self.ends[self.next_lane - 1] = pos;
            self.next_lane += 1;
        }
        self.cum_g = self.cum_g.saturating_add(ngranules);
        self.cum_w = self.cum_w.saturating_add(w);
    }

    pub fn finish(&mut self) -> &[u32] {
        if self.total_work == 0 {
            for l in 0..self.n_lanes {
                self.ends[l] = (u64::from(self.total) * ((l + 1) as u64) / (self.n_lanes as u64)) as u32;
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

/// One lane, alone on its cache line.
#[repr(C)]
#[derive(Debug)]
struct MorselLane {
    cursor: AtomicU32,
    end: AtomicU32,
    _pad: [u8; 120],
}

/// Fixed part of a shared morsel queue, the layout of `SiftMorselQueue` (`core/scan_types.h`) up to its
/// `part_start` tail, which follows directly. Every byte that a participant may change is atomic, so
/// participants share it by `&`.
#[repr(C)]
#[derive(Debug)]
pub struct MorselHead {
    total: AtomicU32,
    n_parts: AtomicU32,
    n_participants: AtomicU32,
    n_lanes: AtomicU32,
    active_mask: AtomicU32,
    steal_hint: AtomicU32,
    _pad0: [u8; 104],
    lanes: [MorselLane; MORSEL_LANES],
    _pad1: [u8; 128],
    pub topn_theta: AtomicU64,
}

const _: () = assert!(core::mem::offset_of!(MorselHead, topn_theta) + 8 == size_of::<MorselHead>());

impl Default for MorselHead {
    fn default() -> Self {
        Self {
            total: AtomicU32::new(0),
            n_parts: AtomicU32::new(0),
            n_participants: AtomicU32::new(0),
            n_lanes: AtomicU32::new(0),
            active_mask: AtomicU32::new(0),
            steal_hint: AtomicU32::new(0),
            _pad0: [0; 104],
            lanes: core::array::from_fn(|_| MorselLane {
                cursor: AtomicU32::new(0),
                end: AtomicU32::new(0),
                _pad: [0; 120],
            }),
            _pad1: [0; 128],
            topn_theta: AtomicU64::new(0),
        }
    }
}

impl MorselHead {
    /// Bytes of a queue over `n_parts` parts.
    pub const fn size_for(n_parts: u32) -> usize {
        size_of::<Self>() + (n_parts as usize + 1) * size_of::<u32>()
    }

    #[inline]
    pub fn n_parts(&self) -> u32 {
        self.n_parts.load(Ordering::Relaxed)
    }
}

/// A queue of one process with room for `STARTS - 1` parts.
#[repr(C, align(256))]
#[derive(Debug)]
pub struct LocalMorselQueue<const STARTS: usize> {
    head: MorselHead,
    part_start: [AtomicU32; STARTS],
}

impl<const STARTS: usize> Default for LocalMorselQueue<STARTS> {
    fn default() -> Self {
        Self { head: MorselHead::default(), part_start: core::array::from_fn(|_| AtomicU32::new(0)) }
    }
}

impl<const STARTS: usize> LocalMorselQueue<STARTS> {
    pub fn queue(&self) -> MorselQueue<'_> {
        MorselQueue::new(&self.head, &self.part_start)
    }
}

/// Borrowed 32-lane guided work-stealing queue shared by all participants of a scan.
#[derive(Copy, Clone, Debug)]
pub struct MorselQueue<'a> {
    head: &'a MorselHead,
    part_start: &'a [AtomicU32],
}

impl<'a> MorselQueue<'a> {
    /// `part_start` holds one entry for each part and one for the total.
    pub fn new(head: &'a MorselHead, part_start: &'a [AtomicU32]) -> Self {
        Self { head, part_start }
    }

    #[inline]
    pub fn total(&self) -> u32 {
        self.head.total.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn n_lanes(&self) -> u32 {
        self.head.n_lanes.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn topn_theta(&self) -> &'a AtomicU64 {
        &self.head.topn_theta
    }

    #[inline]
    pub fn start_of(&self, part: u32) -> u32 {
        self.part_start[part as usize].load(Ordering::Relaxed)
    }

    /// Lay out the queue over `granules` (one count per part), its lanes balanced by `work` when
    /// given. Returns `false` when there is no participant, the parts do not fit the queue or the
    /// granules do not fit 32 bits.
    pub fn init(&self, granules: &[u32], work: Option<&[u64]>, n_participants: u32) -> bool {
        if n_participants == 0 || granules.len() >= self.part_start.len() {
            return false;
        }
        let (mut total, mut total_work) = (0u64, 0u64);
        for (p, &g) in granules.iter().enumerate() {
            self.part_start[p].store(total as u32, Ordering::Relaxed);
            total += u64::from(g);
            if total > u64::from(u32::MAX) {
                return false;
            }
            if let Some(w) = work.filter(|_| g > 0).map(|w| w[p]) {
                total_work = total_work.saturating_add(if w > 0 { w } else { u64::from(g) });
            }
        }
        self.part_start[granules.len()].store(total as u32, Ordering::Relaxed);
        let n_lanes = n_participants.min(MORSEL_LANES as u32);
        let head = self.head;
        head.total.store(total as u32, Ordering::Relaxed);
        head.n_parts.store(granules.len() as u32, Ordering::Relaxed);
        head.n_participants.store(n_participants, Ordering::Relaxed);
        head.n_lanes.store(n_lanes, Ordering::Relaxed);
        head.topn_theta.store(0, Ordering::Relaxed);
        let weighted = work.filter(|_| n_lanes > 1);
        let total_work = if weighted.is_some() { total_work } else { 0 };
        let mut plan = MorselLanePlan::new(n_lanes as usize, total as u32, total_work);
        for (&g, &w) in granules.iter().zip(weighted.unwrap_or(&[])) {
            plan.add(g, w);
        }
        self.set_lanes(plan.finish());
        true
    }

    /// Re-partition the lanes at the ascending offsets `lane_ends`; the last lane ends at the total.
    pub fn set_lanes(&self, lane_ends: &[u32]) {
        let (total, n_lanes) = (self.total(), self.lane_count());
        let (mut mask, mut lo) = (0u32, 0u32);
        for (l, (lane, &end)) in self.head.lanes[..n_lanes].iter().zip(lane_ends).enumerate() {
            let hi = if l + 1 == n_lanes { total } else { end.max(lo).min(total) };
            lane.cursor.store(lo, Ordering::Relaxed);
            lane.end.store(hi, Ordering::Relaxed);
            mask |= u32::from(lo < hi) << l;
            lo = hi;
        }
        self.head.active_mask.store(mask, Ordering::Release);
        self.head.steal_hint.store(0, Ordering::Release);
    }

    /// Serve the whole list from one lane, in order.
    pub fn set_ordered(&self) {
        self.head.n_lanes.store(1, Ordering::Relaxed);
        self.set_lanes(&[self.total()]);
    }

    #[inline]
    fn lane_count(&self) -> usize {
        (self.n_lanes() as usize).min(MORSEL_LANES)
    }

    fn part_of(&self, g: u32) -> u32 {
        let (mut lo, mut hi) = (0u32, self.head.n_parts());
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.start_of(mid) <= g {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn lane_claim(&self, lane: u32, sharers: u32, stolen: bool) -> Option<Morsel> {
        let lane = &self.head.lanes[lane as usize];
        let end = lane.end.load(Ordering::Relaxed);
        let mut cur = lane.cursor.load(Ordering::Acquire);
        while cur < end {
            let part = self.part_of(cur);
            let n = morsel_run(end - cur, sharers).min(self.start_of(part + 1) - cur);
            match lane.cursor.compare_exchange_weak(cur, cur + n, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let first = cur - self.start_of(part);
                    return Some(Morsel { part, first, n, stolen });
                }
                Err(actual) => cur = actual,
            }
        }
        None
    }

    #[inline]
    fn mark_lane_empty(&self, lane: u32) {
        let bit = 1u32 << lane;
        if (self.head.active_mask.load(Ordering::Acquire) & bit) != 0 {
            self.head.active_mask.fetch_and(!bit, Ordering::AcqRel);
        }
    }

    /// Claim the next guided morsel for `participant`: from its home lane, then from another
    /// active lane found through `active_mask` and `steal_hint`.
    pub fn claim(&self, participant: u32) -> Option<Morsel> {
        let (head, n_lanes) = (self.head, self.lane_count() as u32);
        if n_lanes == 0 || self.total() == 0 {
            return None;
        }
        let own = participant % n_lanes;
        let n_participants = head.n_participants.load(Ordering::Relaxed);
        if (head.active_mask.load(Ordering::Acquire) & (1u32 << own)) != 0 {
            let sharers = n_participants.div_ceil(n_lanes).max(1);
            if let Some(m) = self.lane_claim(own, sharers, false) {
                return Some(m);
            }
            self.mark_lane_empty(own);
        }
        loop {
            let mask = head.active_mask.load(Ordering::Acquire);
            if mask == 0 {
                return None;
            }
            let hint = head.steal_hint.load(Ordering::Relaxed) % n_lanes;
            let target = if (mask & (1u32 << hint)) != 0 {
                hint
            } else {
                let hi = mask & (!0u32 << hint);
                let chosen = (if hi != 0 { hi } else { mask }).trailing_zeros();
                head.steal_hint.store(chosen, Ordering::Relaxed);
                chosen
            };
            if let Some(m) = self.lane_claim(target, n_participants, true) {
                return Some(m);
            }
            self.mark_lane_empty(target);
            head.steal_hint.store((target + 1) % n_lanes, Ordering::Relaxed);
        }
    }

    /// Claim everything that is left and return the granule count.
    pub fn drain(&self) -> u32 {
        let mut drained = 0u32;
        for (l, lane) in self.head.lanes[..self.lane_count()].iter().enumerate() {
            drained = drained.saturating_add(drain_lane_atomic(&lane.cursor, lane.end.load(Ordering::Relaxed)));
            self.mark_lane_empty(l as u32);
        }
        drained
    }

    /// The unclaimed range of every lane that has one.
    pub fn unclaimed(&self) -> impl Iterator<Item = (u32, u32)> + 'a {
        self.head.lanes[..self.lane_count()].iter().filter_map(|lane| {
            let (lo, hi) = (lane.cursor.load(Ordering::Relaxed), lane.end.load(Ordering::Relaxed));
            (lo < hi).then_some((lo, hi))
        })
    }
}
