use super::SiftSegEntry;
use crate::consts::SIFT_SEG_DIRTY;
use crate::dispatch::io::{pg_call_mostly_dead_try, pg_dir_segs, pg_merge_phase};
#[cfg(all(feature = "testing", feature = "host-pg"))]
use crate::dispatch::stats::update_merge_work;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::{mcxt_create, pg_mcxt_current, pg_mcxt_delete, unwrap_or_raise};
use crate::liveness::sift_rs_r3_seg_live_docs;
use crate::segment::{sift_rs_r3_seg_open, sift_seg_close};
use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_bm25::merge_policy::{
    MergePlanSeg, merge_irreducible_count, merge_reducible_counts, merge_same_tier, pick_merge_plan,
};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftDirSnapshot;
use sift_pg_base::host_result;
const DEAD_PCT: c_int = 25;
/// When segments are merged.
#[derive(Copy, Clone, Debug)]
pub struct MergeRules {
    /// Segments below `tier_base * fanin` bytes are tier 0, then every fanin-fold of size is a tier.
    pub tier_base: u64,
    pub fanin: c_int,
    /// 0: no limit.
    pub max_bytes: u64,
    /// Keeps merges of tier 0 within one fanin-fold ratio in bytes and documents.
    pub subtier_ratio: bool,
}
/// `SiftMergePolicy` of `bm25/runs.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftMergePolicy {
    pub tier_base: u64,
    pub fanin: c_int,
    pub mostly_dead: Option<unsafe extern "C" fn(*mut c_void, *const SiftSegEntry) -> bool>,
    pub dead_pct: c_int,
    pub max_merge_bytes: u64,
    pub subtier_ratio: bool,
}
impl SiftMergePolicy {
    const fn rules(&self) -> MergeRules {
        MergeRules {
            tier_base: self.tier_base,
            fanin: self.fanin,
            max_bytes: self.max_merge_bytes,
            subtier_ratio: self.subtier_ratio,
        }
    }
}
/// The immutable segments of a directory from the smallest to the largest, as positions in it.
#[derive(Debug)]
pub struct MergeQueue {
    order: Vec<usize>,
    eligible: usize,
    irreducible: usize,
    count: i32,
    first: usize,
    cap: u64,
}
fn by_size(segs: &[SiftSegEntry], a: usize, b: usize, comparisons: &mut i64) -> Ordering {
    *comparisons += 1;
    segs[a].bytes.cmp(&segs[b].bytes).then(a.cmp(&b))
}
impl MergeQueue {
    pub fn new(segs: &[SiftSegEntry], max_bytes: u64) -> Self {
        pg_merge_phase(0);
        let mut order: Vec<_> = (0..segs.len()).filter(|&at| segs[at].kind == SIFT_SEG_IMMUTABLE).collect();
        let mut comparisons = 0;
        sift_host::sort::sort_by(&mut order, &mut |&a, &b| by_size(segs, a, b, &mut comparisons));
        #[cfg(all(feature = "testing", feature = "host-pg"))]
        update_merge_work(|m| {
            m.visits += segs.len() as i64;
            m.additions += order.len() as i64;
            m.orderings += 1;
            m.comparisons += comparisons;
        });
        let cap = if max_bytes == 0 { u64::MAX } else { max_bytes };
        let mut queue = Self { order, eligible: 0, irreducible: 0, count: segs.len() as i32, first: 0, cap };
        queue.count_reducible(segs);
        queue
    }
    /// Segments that no other one fits together with below the size limit.
    pub const fn irreducible(&self) -> usize {
        self.irreducible
    }
    pub const fn bytes(&self) -> usize {
        self.order.capacity() * size_of::<usize>()
    }
    fn count_reducible(&mut self, segs: &[SiftSegEntry]) {
        let sizes: Vec<_> = self.order.iter().map(|&at| segs[at].bytes).collect();
        (self.eligible, self.irreducible) = merge_reducible_counts(&sizes, self.cap);
    }
    /// The segments to merge now. A segment that is mostly dead is rewritten alone when no merge is due.
    pub fn pick(
        &mut self,
        segs: &[SiftSegEntry],
        rules: &MergeRules,
        force: bool,
        mostly_dead: impl FnMut(&SiftSegEntry) -> Result<bool, SiftError>,
    ) -> Result<Vec<SiftSegEntry>, SiftError> {
        pg_merge_phase(2);
        let sizes: Vec<_> = self.order.iter().map(|&at| &segs[at]).map(plan_size).collect();
        let (first, picked) = pick_merge_plan(
            &sizes,
            self.eligible,
            self.count,
            rules.tier_base,
            rules.fanin,
            rules.max_bytes,
            self.cap,
            rules.subtier_ratio,
            force,
        );
        self.first = first;
        match usize::try_from(picked) {
            Ok(picked) => Ok(self.order[first..][..picked].iter().map(|&at| segs[at]).collect()),
            Err(_) => Ok(self.pick_dead(segs, mostly_dead)?.into_iter().collect()),
        }
    }
    /// The smallest segment that is mostly dead.
    pub fn pick_dead(
        &mut self,
        segs: &[SiftSegEntry],
        mut mostly_dead: impl FnMut(&SiftSegEntry) -> Result<bool, SiftError>,
    ) -> Result<Option<SiftSegEntry>, SiftError> {
        for (place, &at) in self.order.iter().enumerate() {
            if mostly_dead(&segs[at])? {
                self.first = place;
                return Ok(Some(segs[at]));
            }
        }
        Ok(None)
    }
    /// Leaves out segment `i` of the last pick.
    pub fn exclude(&mut self, segs: &[SiftSegEntry], i: usize) {
        self.order.remove(self.first + i);
        self.count_reducible(segs);
    }
    /// Puts `merged` in the place of the first `n` segments of the last pick.
    pub fn replace(&mut self, segs: &mut [SiftSegEntry], n: usize, merged: Option<SiftSegEntry>) {
        pg_merge_phase(1);
        let place = self.order.drain(self.first..self.first + n).min();
        self.count -= n as i32;
        let mut comparisons = 0;
        if let (Some(at), Some(merged)) = (place, merged) {
            segs[at] = merged;
            let to = sift_host::sort::partition_point_usize(0, self.order.len(), |i| {
                by_size(segs, self.order[i], at, &mut comparisons) == Ordering::Less
            });
            self.order.insert(to, at);
            self.count += 1;
        }
        self.count_reducible(segs);
        #[cfg(all(feature = "testing", feature = "host-pg"))]
        update_merge_work(|m| {
            m.removals += n as i64;
            m.comparisons += comparisons;
            m.additions += i64::from(merged.is_some());
        });
    }
}
const fn plan_size(entry: &SiftSegEntry) -> MergePlanSeg {
    MergePlanSeg { bytes: entry.bytes, ndocs: entry.ndocs, dirty: (entry.flags & SIFT_SEG_DIRTY) != 0 }
}
pub fn sift_merge_same_tier(pol: &SiftMergePolicy, entries: &[SiftSegEntry]) -> bool {
    let sizes: Vec<u64> = entries.iter().map(|s| s.bytes).collect();
    merge_same_tier(&sizes, pol.tier_base, pol.fanin)
}
/// Segments of a directory that no other one fits together with below the size limit.
pub fn irreducible_segments(segs: &[SiftSegEntry], max_bytes: u64) -> usize {
    let mut sizes: Vec<u64> = segs.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| e.bytes).collect();
    merge_irreducible_count(&mut sizes, max_bytes)
}
/// Whether `pct` percent of the documents of a segment are dead; 0 stands for the default.
pub fn segment_mostly_dead(index: &HostRel, entry: &SiftSegEntry, pct: c_int) -> Result<bool, SiftError> {
    if (entry.flags & SIFT_SEG_DIRTY) == 0 {
        return Ok(false);
    }
    let pct = if pct == 0 { DEAD_PCT } else { pct };
    // SAFETY: the segment is closed and its context deleted before this returns.
    unsafe {
        let segcx = mcxt_create(pg_mcxt_current().as_ref(), c"sift merge dead check", true)?;
        let live = (|| {
            let (mut seg, mut live) = (ptr::null_mut(), 0u64);
            host_result!(sift_rs_r3_seg_open(ptr::from_ref(index).cast_mut(), entry, segcx.as_ref(), false, &mut seg))?;
            let counted = host_result!(sift_rs_r3_seg_live_docs(seg, &mut live));
            sift_seg_close(seg);
            counted.map(|()| live)
        })();
        pg_mcxt_delete(segcx);
        Ok(live? * 100 <= entry.ndocs * ((100 - pct) as u64))
    }
}
/// # Safety
/// `snap` must be a directory snapshot, and `sel` have room for all its segments.
unsafe fn pick_into(
    index: &HostRel,
    pol: &SiftMergePolicy,
    snap: *const CSiftDirSnapshot,
    sel: *mut SiftSegEntry,
    pick: impl FnOnce(
        &mut MergeQueue,
        &[SiftSegEntry],
        &mut dyn FnMut(&SiftSegEntry) -> Result<bool, SiftError>,
    ) -> Result<Vec<SiftSegEntry>, SiftError>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut nsegs = 0;
        let segs = pg_dir_segs(snap, &mut nsegs);
        let segs = opt_slice(segs, nsegs.max(0) as usize);
        let picked = pick(&mut MergeQueue::new(segs, pol.max_merge_bytes), segs, &mut |entry| match pol.mostly_dead {
            Some(test) => pg_call_mostly_dead_try(
                test,
                sift_pg_base::pg::held(ptr::from_ref(index).cast::<sift_abi::HostRel>()),
                entry,
            ),
            None => segment_mostly_dead(index, entry, pol.dead_pct),
        })?;
        opt_slice_mut(sel, picked.len()).copy_from_slice(&picked);
        Ok(picked.len() as c_int)
    }
}
pub unsafe extern "C" fn sift_merge_pick_dead(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const CSiftDirSnapshot,
    sel: *mut SiftSegEntry,
) -> c_int {
    unsafe {
        unwrap_or_raise(pick_into(&*index, &*pol, snap, sel, |queue, segs, dead| {
            Ok(queue.pick_dead(segs, dead)?.into_iter().collect())
        }))
    }
}
pub unsafe extern "C" fn sift_merge_pick(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const CSiftDirSnapshot,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    unsafe {
        let pol = &*pol;
        unwrap_or_raise(pick_into(&*index, pol, snap, sel, |queue, segs, dead| {
            queue.pick(segs, &pol.rules(), force, dead)
        }))
    }
}
