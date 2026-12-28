use super::SiftSegEntry;
use crate::consts::SIFT_SEG_DIRTY;
use crate::guard::opt_slice;
use crate::guard::opt_slice_mut;
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::merge_policy::{
    MergePlanSeg, PickMergePlanArgs, merge_irreducible_count, merge_reducible_counts,
    merge_same_tier, pick_merge_plan,
};
/// C-ABI mirror of `SiftMergeQueue` in `src/bm25/merge/merge.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftMergeQueue {
    pub order: *mut *const SiftSegEntry,
    pub n: c_int,
    pub eligible: c_int,
    pub irreducible: c_int,
    pub count: c_int,
    pub first: c_int,
    pub cap: u64,
}
/// C-ABI mirror of `SiftMergePolicy` in `src/bm25/merge/merge.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMergePolicy {
    pub tier_base: u64,
    pub fanin: c_int,
    pub mostly_dead: Option<unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool>,
    pub dead_pct: c_int,
    pub max_merge_bytes: u64,
    pub subtier_ratio: bool,
    pub queue: *mut SiftMergeQueue,
}
pub unsafe extern "C" fn sift_merge_same_tier(
    pol: *const SiftMergePolicy,
    e: *const SiftSegEntry,
    n: c_int,
) -> bool {
    if n <= 1 || pol.is_null() || e.is_null() {
        return true;
    }
    let (pol, entries) = unsafe { (&*pol, slice::from_raw_parts(e, n as usize)) };
    let sizes: Vec<u64> = entries.iter().map(|s| s.bytes).collect();
    merge_same_tier(&sizes, pol.tier_base, pol.fanin)
}
#[inline]
unsafe fn candidate_cmp(
    a: *const SiftSegEntry,
    b: *const SiftSegEntry,
    comps: &mut i64,
) -> Ordering {
    *comps += 1;
    let (ba, bb) = unsafe { ((*a).bytes, (*b).bytes) };
    if ba == bb {
        (a as usize).cmp(&(b as usize))
    } else {
        ba.cmp(&bb)
    }
}
fn update_reducible(q: &mut SiftMergeQueue) {
    unsafe {
        let order = opt_slice(q.order, q.n.max(0) as usize);
        let sorted_bytes: Vec<u64> = order.iter().map(|&p| (*p).bytes).collect();
        let (eligible, irreducible) = merge_reducible_counts(&sorted_bytes, q.cap);
        q.eligible = eligible as i32;
        q.irreducible = irreducible as i32;
    }
}
pub fn sift_rs_merge_irreducible(segs: &[SiftSegEntry], max_merge_bytes: u64) -> c_int {
    let slice = segs;
    let mut sizes: Vec<u64> = slice
        .iter()
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
        .map(|e| e.bytes)
        .collect();
    merge_irreducible_count(&mut sizes, max_merge_bytes) as i32
}
pub unsafe fn sift_rs_merge_immutables(
    segs: &[SiftSegEntry],
    nsegs: c_int,
    max_merge_bytes: u64,
    qr: &mut SiftMergeQueue,
    comps_out: &mut i64,
) {
    unsafe {
        qr.cap = if max_merge_bytes != 0 {
            max_merge_bytes
        } else {
            u64::MAX
        };
        qr.count = nsegs;
        qr.n = 0;
        let n_u = nsegs.max(0) as usize;
        let (seg_slice, order_all) = (segs, opt_slice_mut(qr.order, n_u));
        let mut cnt = 0usize;
        for s in seg_slice {
            if s.kind == SIFT_SEG_IMMUTABLE {
                order_all[cnt] = s as *const SiftSegEntry;
                cnt += 1;
            }
        }
        qr.n = cnt as i32;
        let mut comps = 0i64;
        if cnt > 1 {
            sift_host::sort::sort_by(&mut order_all[..cnt], &mut |&a, &b| {
                candidate_cmp(a, b, &mut comps)
            });
        }
        update_reducible(qr);
        *comps_out = comps;
    }
}
pub unsafe fn sift_merge_exclude(qr: &mut SiftMergeQueue, i: c_int) {
    unsafe {
        let pos = (qr.first + i) as usize;
        let n_old = qr.n as usize;
        qr.n -= 1;
        let order = slice::from_raw_parts_mut(qr.order, n_old);
        order.copy_within((pos + 1)..n_old, pos);
        update_reducible(qr);
    }
}
pub unsafe fn sift_rs_merge_replace(
    qr: &mut SiftMergeQueue,
    segs: *mut SiftSegEntry,
    n: c_int,
    out: *const SiftSegEntry,
    comps_out: &mut i64,
) {
    unsafe {
        let (first_idx, n_u, mut comps) = (qr.first as usize, n as usize, 0i64);
        {
            let first = qr.order.add(first_idx);
            let mut slot = *first;
            for i in 1..n_u {
                let cand = *first.add(i);
                if (cand as usize) < (slot as usize) {
                    slot = cand;
                }
            }
            qr.count -= n;
            qr.n -= n;
            let rem = (qr.n - qr.first) as usize;
            if rem > 0 {
                ptr::copy(first.add(n_u), first, rem);
            }
            if !out.is_null() {
                let slot_idx = slot.offset_from(segs) as usize;
                *segs.add(slot_idx) = *out;
                let slot_ptr: *const SiftSegEntry = segs.add(slot_idx);
                let (mut lo, mut hi) = (0usize, qr.n as usize);
                while lo < hi {
                    let m = lo + (hi - lo) / 2;
                    if candidate_cmp(*qr.order.add(m), slot_ptr, &mut comps) == Ordering::Less {
                        lo = m + 1;
                    } else {
                        hi = m;
                    }
                }
                let shift = (qr.n as usize) - lo;
                if shift > 0 {
                    ptr::copy(qr.order.add(lo), qr.order.add(lo + 1), shift);
                }
                *qr.order.add(lo) = slot_ptr;
                qr.n += 1;
                qr.count += 1;
            }
            update_reducible(qr);
        }
        *comps_out = comps;
    }
}
pub unsafe fn sift_rs_merge_pick_plan(
    pol: *const SiftMergePolicy,
    q: &mut SiftMergeQueue,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    unsafe {
        let (pol, qr) = (&*pol, q);
        let order = opt_slice(qr.order, qr.n.max(0) as usize);
        let ordered: Vec<MergePlanSeg> = order
            .iter()
            .map(|&p| {
                let e = &*p;
                MergePlanSeg {
                    bytes: e.bytes,
                    ndocs: e.ndocs,
                    dirty: (e.flags & SIFT_SEG_DIRTY) != 0,
                }
            })
            .collect();
        let (first, picked) = pick_merge_plan(PickMergePlanArgs {
            ordered: &ordered,
            eligible: qr.eligible.max(0) as usize,
            total_count: qr.count,
            tier_base: pol.tier_base,
            fanin: pol.fanin,
            max_merge_bytes: pol.max_merge_bytes,
            cap: qr.cap,
            subtier_ratio: pol.subtier_ratio,
            force,
        });
        qr.first = first as i32;
        if picked > 0 && !sel.is_null() {
            let dst = slice::from_raw_parts_mut(sel, picked as usize);
            for (k, out_slot) in dst.iter_mut().enumerate() {
                *out_slot = *order[first + k];
            }
        }
        picked
    }
}
