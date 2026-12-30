use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_shm::morsel::{MORSEL_LANES, MorselQueue, atomic_raise_u64, lanes};
pub use sift_shm::morsel::{
    Morsel as CMorsel, MorselLane as CMorselLane, MorselLanePlan as CMorselLanePlan,
};
/// Exact C-ABI layout matching `SiftMorselQueue` in `src/core/scan_types.h`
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
unsafe fn publish_lanes(q: *mut CMorselQueue, ends: &[u32]) {
    unsafe {
        let total = (&raw const (*q).total).read();
        let dst = (&raw mut (*q).lanes).cast::<CMorselLane>();
        let mut mask = 0;
        for (i, lane) in lanes(total, ends).enumerate() {
            let lo = lane.cursor.into_inner();
            if lo < lane.end {
                mask |= 1u32 << i;
            }
            let slot = dst.add(i);
            AtomicU32::from_ptr((&raw mut (*slot).cursor).cast()).store(lo, Ordering::Relaxed);
            (&raw mut (*slot).end).write(lane.end);
        }
        AtomicU32::from_ptr((&raw mut (*q).active_mask).cast()).store(mask, Ordering::Release);
        AtomicU32::from_ptr((&raw mut (*q).steal_hint).cast()).store(0, Ordering::Release);
    }
}
pub unsafe fn sift_morsel_set_lanes(q: *mut CMorselQueue, lane_ends: *const u32) {
    if q.is_null() || lane_ends.is_null() {
        return;
    }
    unsafe {
        let n = ((&raw const (*q).n_lanes).read() as usize).min(MORSEL_LANES);
        publish_lanes(q, sift_pg_base::guard::opt_slice(lane_ends, n));
    }
}
pub unsafe fn sift_morsel_lane_plan_init(
    p: *mut CMorselLanePlan,
    n_lanes: u32,
    total: u32,
    total_work: u64,
) {
    if !p.is_null() {
        unsafe { p.write(CMorselLanePlan::new(n_lanes, total, total_work)) };
    }
}
pub unsafe fn sift_morsel_lane_plan_add(p: *mut CMorselLanePlan, ngranules: u32, work: u64) {
    if let Some(plan) = unsafe { p.as_mut() } {
        plan.add(ngranules, work);
    }
}
pub unsafe fn sift_morsel_lane_plan_finish(p: *mut CMorselLanePlan, q: *mut CMorselQueue) {
    if !q.is_null()
        && let Some(plan) = unsafe { p.as_mut() }
    {
        unsafe { publish_lanes(q, plan.finish()) };
    }
}
pub unsafe fn sift_rs_morsel_init_weighted(
    q: *mut CMorselQueue,
    n_parts: u32,
    granules: *const u32,
    work: *const u64,
    n_participants: u32,
) -> bool {
    if q.is_null() || n_participants == 0 || (n_parts > 0 && granules.is_null()) {
        return false;
    }
    unsafe {
        let parts = sift_pg_base::guard::opt_slice(granules, n_parts as usize);
        let weights = sift_pg_base::guard::opt_slice(work, n_parts as usize);
        let starts =
            sift_pg_base::guard::opt_slice_mut((&raw mut (*q).part_start).cast(), parts.len() + 1);
        let Some(mut plan) = CMorselLanePlan::for_parts(n_participants, parts, weights, starts)
        else {
            return false;
        };
        (&raw mut (*q).total).write(plan.total);
        (&raw mut (*q).n_parts).write(n_parts);
        (&raw mut (*q).n_participants).write(n_participants);
        (&raw mut (*q).n_lanes).write(plan.n_lanes);
        AtomicU64::from_ptr((&raw mut (*q).topn_theta).cast()).store(0, Ordering::Relaxed);
        publish_lanes(q, plan.finish());
        true
    }
}
pub unsafe fn with_morsel_queue<T>(
    q: *mut CMorselQueue,
    f: impl FnOnce(MorselQueue<'_>) -> T,
) -> T {
    unsafe {
        let n_lanes = ((&raw const (*q).n_lanes).read() as usize).min(MORSEL_LANES);
        let n_parts = (&raw const (*q).n_parts).read() as usize;
        let queue = MorselQueue {
            n_participants: (&raw const (*q).n_participants).read(),
            active_mask: &*(&raw const (*q).active_mask),
            steal_hint: &*(&raw const (*q).steal_hint),
            lanes: sift_pg_base::guard::opt_slice((&raw const (*q).lanes).cast(), n_lanes),
            part_start: sift_pg_base::guard::opt_slice(
                (&raw const (*q).part_start).cast(),
                n_parts + 1,
            ),
        };
        f(queue)
    }
}
pub unsafe extern "C" fn sift_morsel_claim(
    q: *mut CMorselQueue,
    participant: u32,
    m: *mut CMorsel,
) -> bool {
    if q.is_null() || m.is_null() {
        return false;
    }
    unsafe {
        let Some(run) = with_morsel_queue(q, |queue| queue.claim(participant)) else {
            return false;
        };
        m.write(run);
        true
    }
}
pub unsafe fn sift_morsel_drain(q: *mut CMorselQueue) -> u32 {
    if q.is_null() {
        return 0;
    }
    unsafe { with_morsel_queue(q, |queue| queue.drain()) }
}
pub unsafe fn sift_morsel_theta_load(q: *mut CMorselQueue) -> u64 {
    if q.is_null() {
        return 0;
    }
    unsafe { (&*(&raw const (*q).topn_theta)).load(Ordering::Relaxed) }
}
pub unsafe fn sift_morsel_theta_raise(q: *mut CMorselQueue, bits: u64) {
    if !q.is_null() {
        unsafe { atomic_raise_u64(&*(&raw const (*q).topn_theta), bits) };
    }
}
