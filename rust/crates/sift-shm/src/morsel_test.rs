#![forbid(unsafe_code)]

//! Pure-Rust test helpers for `src/core/par/morsel_test.c`: Zipf part sizing,
//! lane run bounds, claim protocol validation, lane work sums, and standalone
//! lane-run self-check on [`crate::morsel::MorselQueue`].

use crate::morsel::{MORSEL_LANES, Morsel, MorselLanePlan, MorselQueue, lanes, morsel_run};

/// Computes skewed Zipf part sizes rotated by `seed` (every 5th part empty).
pub fn fill_zipf_part_sizes(sizes: &mut [u32], granules: u32, seed: u64) {
    let parts = sizes.len();
    if parts == 0 {
        return;
    }
    let mut left = granules;
    for k in 0..parts {
        let g = if k % 5 == 3 {
            0
        } else if k == parts - 1 {
            left
        } else {
            left / 2
        };
        let slot = ((k as u64).wrapping_add(seed) % (parts as u64)) as usize;
        sizes[slot] = g;
        left -= g;
    }
}

#[inline]
pub fn flat_start(sizes: &[u32], part: u32) -> u32 {
    sizes.iter().take(part as usize).copied().sum()
}

#[inline]
pub(crate) const fn lanes_of(participants: u32) -> u32 {
    if participants < MORSEL_LANES as u32 {
        participants
    } else {
        MORSEL_LANES as u32
    }
}

#[inline]
pub(crate) const fn sharers_of(participants: u32) -> u32 {
    let l = lanes_of(participants);
    if l == 0 {
        1
    } else {
        let q = participants.div_ceil(l);
        if q < 1 { 1 } else { q }
    }
}

/// Remaining granules from `flat` to the end of its lane.
#[inline]
pub const fn lane_left(total: u32, participants: u32, flat: u32) -> u32 {
    let lanes = lanes_of(participants) as u64;
    if lanes == 0 {
        return 0;
    }
    let mut l = 0u64;
    while l + 1 < lanes && (total as u64) * (l + 1) / lanes <= flat as u64 {
        l += 1;
    }
    (((total as u64) * (l + 1) / lanes) as u32).saturating_sub(flat)
}

#[derive(Debug)]
pub struct ClaimOkArgs<'a0> {
    pub sizes: &'a0 [u32],
    pub total: u32,
    pub participants: u32,
    pub weighted: bool,
    pub part: u32,
    pub first: u32,
    pub n: u32,
    pub flat: u32,
}
/// Validates whether a claimed morsel satisfies part bounds and guided run protocol.
#[inline]
pub fn claim_ok(
    ClaimOkArgs {
        sizes,
        total,
        participants,
        weighted,
        part,
        first,
        n,
        flat,
    }: ClaimOkArgs<'_>,
) -> bool {
    let Some(&part_sz) = sizes.get(part as usize) else {
        return false;
    };
    if n < 1 || first.saturating_add(n) > part_sz {
        return false;
    }
    if weighted {
        return true;
    }
    n <= morsel_run(
        lane_left(total, participants, flat),
        sharers_of(participants),
    )
}

/// Verifies lane-run guidance on a 244-granule, 8-participant queue.
/// Returns `Ok(())` or `Err((first_run, last_run))`.
pub fn check_lane_runs() -> Result<(), (u32, u32)> {
    const GRANULES: u32 = 244;
    const PARTICIPANTS: u32 = 8;
    let mut plan = MorselLanePlan::new(PARTICIPANTS, GRANULES, 0);
    let lanes: Vec<_> = lanes(GRANULES, plan.finish()).collect();
    let q = MorselQueue {
        n_participants: PARTICIPANTS,
        active_mask: &core::sync::atomic::AtomicU32::new((1 << PARTICIPANTS) - 1),
        steal_hint: &core::sync::atomic::AtomicU32::new(0),
        lanes: &lanes,
        part_start: &[0, GRANULES],
    };
    let mut first_run = 0u32;
    let mut last_run = 0u32;
    let mut claims = 0u32;
    while let Some(Morsel { n, .. }) = q.claim(0) {
        if claims == 0 {
            first_run = n;
        }
        last_run = n;
        claims += 1;
    }
    if first_run < 4 || last_run != 1 {
        return Err((first_run, last_run));
    }
    Ok(())
}

/// Computes weighted work sum across `[lo, hi)` given part starts, sizes, and weights.
pub fn lane_work_sum(part_starts: &[u32], sizes: &[u32], weights: &[u64], lo: u32, hi: u32) -> u64 {
    let mut sum = 0u64;
    let n = part_starts.len().min(sizes.len()).min(weights.len());
    for p in 0..n {
        let ps = part_starts[p];
        let sz = sizes[p];
        let pe = ps.saturating_add(sz);
        let ov_lo = lo.max(ps);
        let ov_hi = hi.min(pe);
        if ov_lo < ov_hi && sz > 0 {
            let pw = if weights[p] > 0 {
                weights[p]
            } else {
                u64::from(sz)
            };
            sum = sum.wrapping_add(
                ((pw as f64) * (f64::from(ov_hi - ov_lo)) / (f64::from(sz)) + 0.5) as u64,
            );
        }
    }
    sum
}
