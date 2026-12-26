//! Thin C-ABI FFI shims for `src/bm25/merge/merge.c` (tiered merge policy),
//! delegating policy math and planning to `#![forbid(unsafe_code)]` `sift_bm25::merge_policy`.

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_SEG_IMMUTABLE;

use sift_bm25::merge_policy::{
    MergePlanSeg, merge_irreducible_count, merge_reducible_counts, merge_same_tier, pick_merge_plan,
};

use super::SiftSegEntry;

use crate::bm25::consts::SIFT_SEG_DIRTY;

/// C-ABI mirror of `SiftMergeQueue` in `src/bm25/merge/merge.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

/// Returns true iff all `n` entries in `e[..n]` fall in the same merge tier.
///
/// # Safety
/// `pol` must be valid; `e` must point to `n` readable `SiftSegEntry` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_same_tier(
    pol: *const SiftMergePolicy,
    e: *const SiftSegEntry,
    n: c_int,
) -> bool {
    if n <= 1 || pol.is_null() || e.is_null() {
        return true;
    }
    // SAFETY: `pol` and `e[..n]` are valid.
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
    // SAFETY: `a` and `b` are valid `SiftSegEntry` pointers within the snapshot array.
    let (ba, bb) = unsafe { ((*a).bytes, (*b).bytes) };
    if ba == bb {
        (a as usize).cmp(&(b as usize))
    } else {
        ba.cmp(&bb)
    }
}

unsafe fn update_reducible(q: &mut SiftMergeQueue) {
    // SAFETY: `q.order[..q.n]` holds valid `SiftSegEntry` pointers when `q.n > 0`.
    let order = unsafe { crate::guard::opt_slice(q.order, q.n.max(0) as usize) };
    let sorted_bytes: Vec<u64> = order
        .iter()
        // SAFETY: each pointer in `order` points to a valid `SiftSegEntry`.
        .map(|&p| unsafe { (*p).bytes })
        .collect();
    let (eligible, irreducible) = merge_reducible_counts(&sorted_bytes, q.cap);
    q.eligible = eligible as c_int;
    q.irreducible = irreducible as c_int;
}

/// Counts immutable segments that cannot pair with any other immutable segment within `max_merge_bytes`.
///
/// # Safety
/// `segs` must point to `nsegs` readable `SiftSegEntry` elements.
pub unsafe extern "C" fn sift_rs_merge_irreducible(
    segs: *const SiftSegEntry,
    nsegs: c_int,
    max_merge_bytes: u64,
) -> c_int {
    // SAFETY: `segs[..nsegs]` is valid when non-null and positive.
    let slice = unsafe { crate::guard::opt_slice(segs, nsegs.max(0) as usize) };
    let mut sizes: Vec<u64> = slice
        .iter()
        .filter(|e| e.kind == SIFT_SEG_IMMUTABLE)
        .map(|e| e.bytes)
        .collect();
    merge_irreducible_count(&mut sizes, max_merge_bytes) as c_int
}

/// Populates and sorts `q->order` with all immutable entries from `segs[..nsegs]`.
///
/// # Safety
/// `q` and `q.order` (capacity `max(nsegs, 1)`) must be valid; `segs[..nsegs]` readable; `comps_out` writable.
pub unsafe extern "C" fn sift_rs_merge_immutables(
    segs: *const SiftSegEntry,
    nsegs: c_int,
    max_merge_bytes: u64,
    q: *mut SiftMergeQueue,
    comps_out: *mut i64,
) {
    // SAFETY: `q` is valid.
    let qr = unsafe { &mut *q };
    qr.cap = if max_merge_bytes != 0 {
        max_merge_bytes
    } else {
        u64::MAX
    };
    qr.count = nsegs;
    qr.n = 0;
    let n_u = nsegs.max(0) as usize;
    // SAFETY: `segs[..n_u]` and `qr.order[..n_u]` are valid.
    let (seg_slice, order_all) = unsafe {
        (
            crate::guard::opt_slice(segs, n_u),
            crate::guard::opt_slice_mut(qr.order, n_u),
        )
    };
    let mut cnt = 0usize;
    for s in seg_slice {
        if s.kind == SIFT_SEG_IMMUTABLE {
            order_all[cnt] = s as *const SiftSegEntry;
            cnt += 1;
        }
    }
    qr.n = cnt as c_int;
    let mut comps = 0i64;
    if cnt > 1 {
        order_all[..cnt].sort_by(|&a, &b| {
            // SAFETY: elements are valid pointers into `segs`.
            unsafe { candidate_cmp(a, b, &mut comps) }
        });
    }
    // SAFETY: `qr.order[..qr.n]` is sorted and valid.
    unsafe { update_reducible(qr) };
    if !comps_out.is_null() {
        // SAFETY: `comps_out` is writable.
        unsafe { *comps_out = comps };
    }
}

/// Removes entry `q->first + i` from the merge queue and recomputes reducibility.
///
/// # Safety
/// `q` must be valid with `0 <= q.first + i < q.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_exclude(q: *mut SiftMergeQueue, i: c_int) {
    // SAFETY: `q` is valid.
    let qr = unsafe { &mut *q };
    let pos = (qr.first + i) as usize;
    let n_old = qr.n as usize;
    qr.n -= 1;
    // SAFETY: shifting within `qr.order[..n_old]`.
    let order = unsafe { slice::from_raw_parts_mut(qr.order, n_old) };
    order.copy_within((pos + 1)..n_old, pos);
    // SAFETY: `qr.order[..qr.n]` is valid.
    unsafe { update_reducible(qr) };
}

/// Applies a published merge replacement to `q` and `segs`, returning comparison delta.
///
/// # Safety
/// `q` and `segs` must be valid; `out` is null or points to a valid `SiftSegEntry`.
pub unsafe extern "C" fn sift_rs_merge_replace(
    q: *mut SiftMergeQueue,
    segs: *mut SiftSegEntry,
    n: c_int,
    out: *const SiftSegEntry,
    comps_out: *mut i64,
) {
    // SAFETY: `q` is valid.
    let qr = unsafe { &mut *q };
    let first_idx = qr.first as usize;
    let n_u = n as usize;
    let mut comps = 0i64;
    // SAFETY: `qr.order[first_idx..first_idx + n_u]` are valid pointers into `segs`.
    unsafe {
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
            let mut lo = 0usize;
            let mut hi = qr.n as usize;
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
    if !comps_out.is_null() {
        // SAFETY: `comps_out` is writable.
        unsafe { *comps_out = comps };
    }
}

/// Selects non-dead merge inputs into `sel`, returning `>= 0` if decided or `-1` if caller should try `pick_dead`.
///
/// # Safety
/// `pol`, `q` (already populated with immutables), and `sel` must be valid.
pub unsafe extern "C" fn sift_rs_merge_pick_plan(
    pol: *const SiftMergePolicy,
    q: *mut SiftMergeQueue,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    // SAFETY: `pol` and `q` are valid.
    let (pol, qr) = unsafe { (&*pol, &mut *q) };
    // SAFETY: `qr.order[..qr.n]` holds valid `SiftSegEntry` pointers.
    let order = unsafe { crate::guard::opt_slice(qr.order, qr.n.max(0) as usize) };
    let ordered: Vec<MergePlanSeg> = order
        .iter()
        // SAFETY: each pointer in `order` points to a valid `SiftSegEntry`.
        .map(|&p| unsafe {
            let e = &*p;
            MergePlanSeg {
                bytes: e.bytes,
                ndocs: e.ndocs,
                dirty: (e.flags & SIFT_SEG_DIRTY) != 0,
            }
        })
        .collect();
    let (first, picked) = pick_merge_plan(
        &ordered,
        qr.eligible.max(0) as usize,
        qr.count,
        pol.tier_base,
        pol.fanin,
        pol.max_merge_bytes,
        qr.cap,
        pol.subtier_ratio,
        force,
    );
    qr.first = first as c_int;
    if picked > 0 && !sel.is_null() {
        // SAFETY: `sel` has space for `picked` entries and `first + picked <= order.len()`.
        let dst = unsafe { slice::from_raw_parts_mut(sel, picked as usize) };
        for (k, out_slot) in dst.iter_mut().enumerate() {
            // SAFETY: `order[first + k]` is a valid `SiftSegEntry` pointer.
            *out_slot = unsafe { *order[first + k] };
        }
    }
    picked
}
