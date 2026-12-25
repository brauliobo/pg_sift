//! C-ABI FFI exports for guided 32-lane work-stealing `SiftMorselQueue`
//! (`src/core/par/morsel.h` -> `sift-shm::morsel`).

use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_shm::morsel::{MORSEL_LANES, atomic_raise_u64, drain_lane_atomic, morsel_run};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMorsel {
    pub part: u32,
    pub first: u32,
    pub n: u32,
    pub stolen: bool,
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CMorselLane {
    pub cursor: AtomicU32,
    pub end: u32,
}

/// Exact C-ABI layout matching `SiftMorselQueue` in `src/core/par/morsel.h`
/// (`PG_CACHE_LINE_SIZE == 128`):
/// - `lanes` at offset 128 (32 * 128 = 4096 bytes -> ends at 4224)
/// - `topn_theta` at offset 4352 (256-byte aligned, 8 bytes -> ends at 4360)
/// - `part_start[]` flexible array immediately at offset 4360.
#[repr(C, align(256))]
#[derive(Debug)]
pub struct CMorselQueue {
    pub total: u32,
    pub n_parts: u32,
    pub n_participants: u32,
    pub n_lanes: u32,
    pub active_mask: AtomicU32,
    pub steal_hint: AtomicU32,
    _pad0: [u8; 104],
    pub lanes: [CMorselLane; MORSEL_LANES],
    _pad1: [u8; 128],
    pub topn_theta: AtomicU64,
    pub part_start: [u32; 0],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMorselLanePlan {
    pub n_lanes: u32,
    pub total: u32,
    pub total_work: u64,
    pub cum_g: u32,
    pub cum_w: u64,
    pub next_lane: u32,
    pub ends: [u32; MORSEL_LANES],
}

#[inline]
unsafe fn morsel_part_start(q: *const CMorselQueue, idx: u32) -> u32 {
    // SAFETY: `q.part_start` has `n_parts + 1` trailing elements; raw `addr_of!` avoids zero-sized retag.
    unsafe {
        *core::ptr::addr_of!((*q).part_start)
            .cast::<u32>()
            .add(idx as usize)
    }
}

#[inline]
unsafe fn morsel_part_of(q: *const CMorselQueue, g: u32) -> u32 {
    let mut lo = 0u32;
    // SAFETY: `q` is valid and `part_start[0..=n_parts]` is non-decreasing.
    let mut hi = unsafe { (*q).n_parts };
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: `mid < hi <= n_parts`.
        if unsafe { morsel_part_start(q, mid) } <= g {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// # Safety
/// `q` must be valid; `lane_ends` must hold `q.n_lanes` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_set_lanes(q: *mut CMorselQueue, lane_ends: *const u32) {
    if q.is_null() || lane_ends.is_null() {
        return;
    }
    // SAFETY: caller guarantees `q` and `lane_ends[..n_lanes]` are valid.
    unsafe {
        let n_lanes = ((*q).n_lanes as usize).min(MORSEL_LANES);
        let total = (*q).total;
        let ends = slice::from_raw_parts(lane_ends, n_lanes);
        let mut mask = 0u32;
        let mut lo = 0u32;
        for (l, &raw_end) in ends.iter().enumerate() {
            let hi = if l + 1 == n_lanes {
                total
            } else {
                raw_end.max(lo).min(total)
            };
            (*q).lanes[l].cursor.store(lo, Ordering::Relaxed);
            (*q).lanes[l].end = hi;
            if lo < hi {
                mask |= 1u32 << l;
            }
            lo = hi;
        }
        (*q).active_mask.store(mask, Ordering::Release);
        (*q).steal_hint.store(0, Ordering::Release);
    }
}

/// # Safety
/// `p` must be a valid writable `SiftMorselLanePlan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_lane_plan_init(
    p: *mut CMorselLanePlan,
    n_lanes: u32,
    total: u32,
    total_work: u64,
) {
    if p.is_null() {
        return;
    }
    // SAFETY: caller guarantees `p` is valid.
    unsafe {
        *p = CMorselLanePlan {
            n_lanes: n_lanes.clamp(1, MORSEL_LANES as u32),
            total,
            total_work,
            cum_g: 0,
            cum_w: 0,
            next_lane: 1,
            ends: [0; MORSEL_LANES],
        };
    }
}

/// # Safety
/// `p` must be initialized by `sift_morsel_lane_plan_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_lane_plan_add(
    p: *mut CMorselLanePlan,
    ngranules: u32,
    work: u64,
) {
    if p.is_null() || ngranules == 0 {
        return;
    }
    // SAFETY: caller guarantees `p` is valid.
    let plan = unsafe { &mut *p };
    if plan.total_work == 0 {
        return;
    }
    let w = if work > 0 { work } else { u64::from(ngranules) };
    while plan.next_lane < plan.n_lanes {
        let target =
            ((plan.total_work as f64) * f64::from(plan.next_lane) / f64::from(plan.n_lanes)) as u64;
        if plan.cum_w.saturating_add(w) < target {
            break;
        }
        let rem = target.saturating_sub(plan.cum_w);
        let off = ((rem as f64) / (w as f64) * f64::from(ngranules) + 0.5) as u32;
        let prev = if plan.next_lane > 1 {
            plan.ends[(plan.next_lane - 2) as usize]
        } else {
            0
        };
        let pos = plan
            .cum_g
            .saturating_add(off.min(ngranules))
            .max(prev)
            .min(plan.total);
        plan.ends[(plan.next_lane - 1) as usize] = pos;
        plan.next_lane += 1;
    }
    plan.cum_g = plan.cum_g.saturating_add(ngranules);
    plan.cum_w = plan.cum_w.saturating_add(w);
}

/// # Safety
/// `p` and `q` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_lane_plan_finish(
    p: *mut CMorselLanePlan,
    q: *mut CMorselQueue,
) {
    if p.is_null() || q.is_null() {
        return;
    }
    // SAFETY: caller guarantees `p` and `q` are valid.
    let plan = unsafe { &mut *p };
    let n_lanes = (plan.n_lanes as usize).clamp(1, MORSEL_LANES);
    if plan.total_work == 0 {
        for l in 0..n_lanes {
            plan.ends[l] = (u64::from(plan.total) * ((l + 1) as u64) / (n_lanes as u64)) as u32;
        }
    } else {
        while (plan.next_lane as usize) < n_lanes {
            plan.ends[(plan.next_lane - 1) as usize] = plan.total;
            plan.next_lane += 1;
        }
        plan.ends[n_lanes - 1] = plan.total;
    }
    // SAFETY: `plan.ends` holds at least `q.n_lanes` elements.
    unsafe { sift_morsel_set_lanes(q, plan.ends.as_ptr()) };
}

/// Initializes a `SiftMorselQueue` without calling PG `ereport`.
/// Returns `false` iff total granules exceed `u32::MAX`.
///
/// # Safety
/// `q` must have room for `n_parts + 1` trailing `part_start` entries; `granules` has `n_parts` entries;
/// `work` is null or has `n_parts` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_morsel_init_weighted(
    q: *mut CMorselQueue,
    n_parts: u32,
    granules: *const u32,
    work: *const u64,
    n_participants: u32,
) -> bool {
    if q.is_null() || n_participants == 0 {
        return false;
    }
    // SAFETY: caller guarantees `q.part_start` has `n_parts + 1` writable u32s and `granules`/`work` valid.
    unsafe {
        let mut total = 0u64;
        let mut total_work = 0u64;
        let ps = core::ptr::addr_of_mut!((*q).part_start).cast::<u32>();
        for p in 0..(n_parts as usize) {
            *ps.add(p) = total as u32;
            let g = *granules.add(p);
            total += u64::from(g);
            if total > u64::from(u32::MAX) {
                return false;
            }
            if !work.is_null() && g > 0 {
                let w = *work.add(p);
                total_work = total_work.saturating_add(if w > 0 { w } else { u64::from(g) });
            }
        }
        *ps.add(n_parts as usize) = total as u32;
        (*q).total = total as u32;
        (*q).n_parts = n_parts;
        (*q).n_participants = n_participants;
        let n_lanes = n_participants.min(MORSEL_LANES as u32);
        (*q).n_lanes = n_lanes;
        (*q).topn_theta.store(0, Ordering::Relaxed);

        if !work.is_null() && total_work > 0 && n_lanes > 1 {
            let mut plan = CMorselLanePlan {
                n_lanes: 0,
                total: 0,
                total_work: 0,
                cum_g: 0,
                cum_w: 0,
                next_lane: 1,
                ends: [0; MORSEL_LANES],
            };
            sift_morsel_lane_plan_init(&mut plan, n_lanes, total as u32, total_work);
            for p in 0..(n_parts as usize) {
                sift_morsel_lane_plan_add(&mut plan, *granules.add(p), *work.add(p));
            }
            sift_morsel_lane_plan_finish(&mut plan, q);
        } else {
            let mut ends = [0u32; MORSEL_LANES];
            for (l, dst) in ends.iter_mut().enumerate().take(n_lanes as usize) {
                *dst = (total * ((l + 1) as u64) / u64::from(n_lanes)) as u32;
            }
            sift_morsel_set_lanes(q, ends.as_ptr());
        }
        true
    }
}

unsafe fn morsel_lane_claim(
    q: *mut CMorselQueue,
    lane_idx: usize,
    sharers: u32,
    m: *mut CMorsel,
) -> bool {
    // SAFETY: `q` is valid and `lane_idx < MORSEL_LANES`.
    unsafe {
        let lane = &(*q).lanes[lane_idx];
        let end = lane.end;
        let mut cur = lane.cursor.load(Ordering::Acquire);
        while cur < end {
            let part = morsel_part_of(q, cur);
            let part_end = morsel_part_start(q, part + 1);
            let run = morsel_run(end - cur, sharers).min(part_end - cur);
            match lane.cursor.compare_exchange_weak(
                cur,
                cur + run,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    (*m).part = part;
                    (*m).first = cur - morsel_part_start(q, part);
                    (*m).n = run;
                    return true;
                }
                Err(actual) => cur = actual,
            }
        }
        false
    }
}

#[inline]
unsafe fn morsel_mark_empty(q: *mut CMorselQueue, l: u32) {
    let bit = 1u32 << l;
    // SAFETY: `q` is valid.
    unsafe {
        if ((*q).active_mask.load(Ordering::Acquire) & bit) != 0 {
            (*q).active_mask.fetch_and(!bit, Ordering::AcqRel);
        }
    }
}

/// # Safety
/// `q` must be initialized; `m` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_claim(
    q: *mut CMorselQueue,
    participant: u32,
    m: *mut CMorsel,
) -> bool {
    if q.is_null() || m.is_null() {
        return false;
    }
    // SAFETY: `q` and `m` are valid per contract.
    unsafe {
        let n_lanes = (*q).n_lanes;
        if n_lanes == 0 || (*q).total == 0 {
            return false;
        }
        let own = participant % n_lanes;
        let sharers = (*q).n_participants.div_ceil(n_lanes).max(1);
        if ((*q).active_mask.load(Ordering::Acquire) & (1u32 << own)) != 0 {
            if morsel_lane_claim(q, own as usize, sharers, m) {
                (*m).stolen = false;
                return true;
            }
            morsel_mark_empty(q, own);
        }
        loop {
            let mask = (*q).active_mask.load(Ordering::Acquire);
            if mask == 0 {
                return false;
            }
            let hint = (*q).steal_hint.load(Ordering::Relaxed) % n_lanes;
            let target = if (mask & (1u32 << hint)) != 0 {
                hint
            } else {
                let hi = mask & (!0u32 << hint);
                let chosen = (if hi != 0 { hi } else { mask }).trailing_zeros();
                (*q).steal_hint.store(chosen, Ordering::Relaxed);
                chosen
            };
            if morsel_lane_claim(q, target as usize, (*q).n_participants, m) {
                (*m).stolen = true;
                return true;
            }
            morsel_mark_empty(q, target);
            (*q).steal_hint
                .store((target + 1) % n_lanes, Ordering::Relaxed);
        }
    }
}

/// # Safety
/// `q` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_drain(q: *mut CMorselQueue) -> u32 {
    if q.is_null() {
        return 0;
    }
    // SAFETY: `q` is valid and `n_lanes <= MORSEL_LANES`.
    unsafe {
        let n_lanes = ((*q).n_lanes as usize).min(MORSEL_LANES);
        let mut drained = 0u32;
        for l in 0..n_lanes {
            let lane = &(*q).lanes[l];
            drained = drained.saturating_add(drain_lane_atomic(&lane.cursor, lane.end));
            morsel_mark_empty(q, l as u32);
        }
        drained
    }
}

/// # Safety
/// `q` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_theta_load(q: *mut CMorselQueue) -> u64 {
    if q.is_null() {
        return 0;
    }
    // SAFETY: `q` is valid.
    unsafe { (*q).topn_theta.load(Ordering::Relaxed) }
}

/// # Safety
/// `q` must be initialized.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_morsel_theta_raise(q: *mut CMorselQueue, bits: u64) {
    if q.is_null() {
        return;
    }
    // SAFETY: `q` is valid.
    let atom = unsafe { &(*q).topn_theta };
    let _ = atomic_raise_u64(atom, bits);
}
