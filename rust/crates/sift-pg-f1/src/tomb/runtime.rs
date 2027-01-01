use crate::abi::bm::SiftMemTrackerC;
use crate::bm25::consts::SIFT_SEG_WBUF_OPEN;
use crate::common::corrupt_other_err;
use crate::common::pg_alloc_aligned;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::leaf::segment_callbacks::{pg_mem_assert_within, pg_mem_init_sub};
use crate::store::host::{InspectRuntime, StoreTomb, hash_destroy};
use crate::store::ops::CSiftDirSnapshot;
use crate::store::types::CSiftSegEntry;
pub use crate::tomb::abi::*;
use crate::tomb::ops::{f1lt_read_tomb_hdr_rs, f1lt_read_tomb_page_rs, f1lt_tomb_table_count_rs};
use crate::tomb::tomb::{CSiftTomb, TombEntry, as_tomb_slice, as_tomb_slice_mut, sift_tomb_is_seg};
use crate::tomb::write::CSiftTombChan;
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;
use sift_abi::HostRel;
use sift_abi::handles::SiftDirSnapshot;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_XID};
use sift_host::SiftError;
use sift_maint::tomb::{
    SIFT_TOMB_CAP, chain_step_is_cycle, compute_sync_budget, grow_cap, mark_hot_offsets, plan_tomb_merge,
    scan_tomb_batch, tomb_followed_dup,
};
use sift_maint::tomb_alg::{
    drop_spent_locks, find_tomb_run, merge_tombs_in_place, tomb_gallop, tomb_radix_sort, tomb_run_in_range,
};
use sift_pg_base::guard::free_opt;
use sift_pg_base::guard::write_slice;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx, PgVec, context, mcxt_current};
use sift_pg_base::pg_leaf;
pub(crate) fn tomb_corrupt(rel: &HostRel, detail: &str) -> SiftError {
    if let Err(e) = crate::tomb::ops::tomb_corrupt_rs(rel, detail) {
        return e;
    }
    corrupt_other_err(detail)
}
pub(crate) unsafe fn tomb_segment(dir: Option<&CSiftDirSnapshot>) -> Option<&CSiftSegEntry> {
    unsafe { dir?.segs_slice() }.iter().find(|seg| sift_tomb_is_seg(seg))
}
pub unsafe extern "C" fn sift_tomb_find_seg(dir: *const SiftDirSnapshot) -> *const CSiftSegEntry {
    unsafe { tomb_segment(dir.cast::<CSiftDirSnapshot>().as_ref()) }.map_or(ptr::null(), ptr::from_ref)
}
pub(crate) fn sift_tomb_empty(log: &CSiftTombLog) -> bool {
    log.ents.len.saturating_add(log.recent.len) == 0 && !log.has_spilled_entries()
}
pub(crate) fn tomb_unread_inner(t: &mut CSiftTombLog, generation: u64, hdr: u32) {
    t.generation = generation;
    t.hdr = hdr;
    t.dir_head = INVALID_BLOCK_NUMBER;
    t.dir_tail = INVALID_BLOCK_NUMBER;
    t.synced = 0;
    t.last = INVALID_BLOCK_NUMBER;
    t.lastcnt = 0;
    t.seqbase = 0;
    t.followed = false;
    t.chan = CSiftTombChan::default();
    t.keys = CSiftTombKeys::default();
    t.keys_cover = false;
    t.ents.len = 0;
    t.recent.len = 0;
    t.dvecs = 0;
    t.dv_oldest = INVALID_XID;
    if let Some(runs) = t.runs.get_mut() {
        runs.entries.clear();
        runs.links.clear();
    }
    if let Some(table) = t.hotm.take() {
        unsafe { hash_destroy(table.as_ptr()) };
    }
}
pub(crate) fn tomb_reset(log: &mut CSiftTombLog, entry: Option<&CSiftSegEntry>) {
    let (generation, hdr) = entry.map_or((0, INVALID_BLOCK_NUMBER), |seg| (seg.generation, seg.header_blk));
    tomb_unread_inner(log, generation, hdr);
    log.foldable = 0;
    log.foldable_dv = 0;
    log.fold_due = false;
}
pub unsafe extern "C" fn sift_tomb_forget(t: *mut CSiftTombLog) {
    if let Some(log) = unsafe { t.as_mut() } {
        tomb_reset(log, None);
    }
}
pub(crate) fn sift_tomb_xact_end(log: &mut CSiftTombLog) {
    log.written = 0;
    if log.has_spilled_entries() || log.has_spilled_links() {
        tomb_unread_inner(log, log.generation, log.hdr);
    }
}
#[repr(C)]
#[derive(Debug, Default)]
pub(super) struct TombArray {
    ptr: Option<ptr::NonNull<CSiftTomb>>,
    len: u32,
    cap: u32,
}
const _: () = assert!(size_of::<TombArray>() == 16);
impl TombArray {
    fn release(&mut self) {
        if let Some(buf) = core::mem::take(self).ptr {
            unsafe { free_opt(buf.as_ptr()) };
        }
    }

    pub(super) fn entries(&self) -> &[CSiftTomb] {
        // SAFETY: only the initialized prefix is counted.
        self.ptr.map_or(&[], |buf| unsafe { opt_slice(buf.as_ptr(), self.len as usize) })
    }

    fn merge(&mut self, cx: McxtRef<'_>, batch: &[CSiftTomb]) -> Result<(), SiftError> {
        let total =
            u32::try_from(self.len as usize + batch.len()).map_err(|_| SiftError::invariant("too many tombstones"))?;
        unsafe {
            if total > self.cap {
                let cap = grow_cap(self.cap, total, 64);
                let bytes = cap as usize * size_of::<CSiftTomb>();
                let grown = pg_leaf!(StoreTomb; n0: 2, p0: cx.as_ptr(), p1: self.ptr.map_or(ptr::null_mut(), ptr::NonNull::as_ptr), u0: bytes as u64).try_run()?;
                self.ptr = ptr::NonNull::new(grown.p1.cast());
                self.cap = cap;
            }
            if !batch.is_empty() {
                let buf = self.ptr.ok_or_else(|| SiftError::invariant("missing tombstone array"))?.as_ptr();
                write_slice(buf.add(self.len as usize), batch);
                let dst = opt_slice_mut(buf, total as usize);
                merge_tombs_in_place(as_tomb_slice_mut(dst), self.len as usize, as_tomb_slice(batch));
                self.len = total;
            }
        }
        Ok(())
    }
}
pub(crate) fn tomb_flatten_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    if t.recent.len != 0 {
        t.ents.merge(unsafe { McxtRef::from_raw(t.context()?.as_ptr()) }, t.recent.entries())?;
        t.recent.len = 0;
    }
    Ok(())
}
fn tomb_spill_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    tomb_flatten_inner(t)?;
    // SAFETY: the runs stay in the context of the log.
    let cx = unsafe { McxtRef::from_raw(t.context()?.as_ptr()) };
    let runs = unsafe { t.runs.make(cx) }?;
    runs.entries.add(t.ents.entries())?;
    t.ents.release();
    if t.hotm.is_some() {
        // SAFETY: the table of the log is live.
        let links = t.take_hot_links()?;
        unsafe { t.runs.make(cx) }?.links.add(&links)?;
    }
    Ok(())
}
fn tomb_add_inner(t: &mut CSiftTombLog, batch: &mut [CSiftTomb], limit: u64) -> Result<(), SiftError> {
    unsafe {
        let mut hot_err: Option<SiftError> = None;
        let (dvecs, dv_oldest) = scan_tomb_batch(as_tomb_slice(batch), t.dv_oldest, |succ, pred| {
            if hot_err.is_none()
                && let Err(e) = t.enter_hot(succ, pred)
            {
                hot_err = Some(e);
            }
        });
        if let Some(e) = hot_err {
            return Err(e);
        }
        t.dvecs = t.dvecs.saturating_add(dvecs);
        t.dv_oldest = dv_oldest;
        tomb_radix_sort(as_tomb_slice_mut(batch));
        let n = drop_spent_locks(as_tomb_slice_mut(batch));
        let kept = &batch[..n];
        let plan = plan_tomb_merge(t.ents.len, t.recent.len, n as u32, t.spill, limit);
        let cx = McxtRef::from_raw(t.context()?.as_ptr());
        let target = if plan.into_main { &mut t.ents } else { &mut t.recent };
        target.merge(cx, kept)?;
        if plan.flatten_after {
            tomb_flatten_inner(t)?;
        }
        if plan.spill_after {
            tomb_spill_inner(t)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn tomb_sync_hdr_inner<'a>(
    rel: &HostRel,
    t: &mut CSiftTombLog,
    dir: Option<&'a CSiftDirSnapshot>,
) -> Result<Option<(&'a CSiftSegEntry, u64, u32, bool)>, SiftError> {
    unsafe {
        let Some(e) = tomb_segment(dir) else {
            tomb_reset(t, None);
            return Ok(None);
        };
        if e.generation != t.generation {
            if t.generation == 0 {
                tomb_reset(t, Some(e));
            } else {
                t.seqbase = t.seqbase.wrapping_add(t.synced as u32);
                t.generation = e.generation;
                t.hdr = e.header_blk;
                t.dir_head = INVALID_BLOCK_NUMBER;
                t.dir_tail = INVALID_BLOCK_NUMBER;
                t.synced = 0;
                t.last = INVALID_BLOCK_NUMBER;
                t.lastcnt = 0;
                t.followed = true;
            }
        } else if let Some(n) = f1lt_tomb_table_count_rs(rel, e, t)? {
            return Ok(Some((e, n, t.last, true)));
        }
        let info = f1lt_read_tomb_hdr_rs(rel, e)?;
        t.published = info.nentries;
        t.head = info.head;
        t.dir_head = info.dir_head;
        t.dir_tail = info.dir_tail;
        t.chan = if info.has_chan { info.chan } else { CSiftTombChan::default() };
        t.keys_cover = info.keys_cover;
        t.keys = if info.keys_cover { info.keys } else { CSiftTombKeys::default() };
        t.append_gen = e.generation;
        t.append_tail = info.tail;
        let start_blk = if t.last != INVALID_BLOCK_NUMBER { t.last } else { info.head };
        Ok(Some((e, info.nentries, start_blk, false)))
    }
}
struct SyncBatch<'a> {
    tracker: SiftMemTrackerC,
    entries: PgVec<'a, CSiftTomb>,
}
impl<'a> SyncBatch<'a> {
    fn new(cx: McxtRef<'a>, budget: u64, cap: u32) -> Result<Self, SiftError> {
        let mut tracker = SiftMemTrackerC::default();
        pg_mem_init_sub(&mut tracker, c"tomb_sync_batch", cx, budget as usize + 16 * 1024)?;
        Ok(Self { tracker, entries: PgVec::with_capacity_in(cx, cap as usize)? })
    }
    fn flush(&mut self, log: &mut CSiftTombLog, limit: u64) -> Result<(), SiftError> {
        pg_mem_assert_within(&mut self.tracker)?;
        tomb_add_inner(log, &mut self.entries, limit)?;
        self.entries.clear();
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_tomb_sync(
    rel: &HostRel,
    log: &mut CSiftTombLog,
    dir: Option<&CSiftDirSnapshot>,
    maint: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (cache_lim, work_kb, maint_kb) = super::shims::sync_mem_params();
        let budget = compute_sync_budget(cache_lim, work_kb, maint_kb, log.written, maint, log.spill);
        let Some((&seg, n, mut blk, pub_mode)) = tomb_sync_hdr_inner(rel, log, dir)? else {
            return Ok(());
        };
        if log.spill && u64::from(log.ents.len) + u64::from(log.recent.len) > budget.limit {
            tomb_spill_inner(log)?;
        }
        if n < log.synced {
            return Err(tomb_corrupt(
                rel,
                &format!("The tombstone log header counts {} entries, {} were read before.", n, log.synced),
            ));
        }
        if n == log.synced {
            return Ok(());
        }
        let cap = ((n - log.synced).min(budget.chunk) as u32 + SIFT_TOMB_CAP as u32).max(64);
        let cx = PgMemCtx::small(context(mcxt_current()), c"sift tomb sync batch")?;
        let result = (|| {
            let mut batch = SyncBatch::new(cx.mcxt(), budget.batch_budget, cap)?;
            let (mut synced, mut last, mut lc) = (log.synced, log.last, log.lastcnt);
            let mut vis = 0u32;
            let mut rd = CSiftTombPageRead {
                next: INVALID_BLOCK_NUMBER,
                nent: 0,
                entries: [CSiftTomb::default(); SIFT_TOMB_CAP],
            };
            while blk != INVALID_BLOCK_NUMBER && synced < n {
                let from = if blk == last { lc } else { 0 };
                f1lt_read_tomb_page_rs(rel, seg.generation, blk, from, pub_mode && !maint, n - synced, &mut rd)?;
                vis = vis.saturating_add(1);
                if vis > 4096 {
                    let nblks = crate::store::host::try_rel_nblocks(rel)?;
                    if chain_step_is_cycle(vis, nblks, 4096) {
                        return Err(tomb_corrupt(rel, "The tombstone pages form a loop."));
                    }
                }
                let count = rd.nent.saturating_sub(from);
                batch.entries.reserve(count as usize)?;
                for mut ent in rd.entries[..count as usize].iter().copied() {
                    ent.seq = log.seqbase.wrapping_add(synced as u32);
                    synced += 1;
                    if log.followed {
                        let existing = log.find(ent.key)?;
                        if tomb_followed_dup(as_tomb_slice(existing), &TombEntry(ent)) {
                            continue;
                        }
                    }
                    batch.entries.push(ent)?;
                }
                last = blk;
                lc = rd.nent;
                blk = rd.next;
                if batch.entries.len() as u64 >= budget.chunk {
                    batch.flush(log, budget.limit)?;
                    log.synced = synced;
                    log.last = last;
                    log.lastcnt = lc;
                }
            }
            if !batch.entries.is_empty() {
                batch.flush(log, budget.limit)?;
            }
            log.synced = synced;
            log.last = last;
            log.lastcnt = lc;
            if seg.kind == SIFT_SEG_WBUF_OPEN && log.append_gen == seg.generation {
                log.append_tail = last;
            }
            Ok(())
        })();
        pg_leaf!(InspectRuntime; n0: 10, p0: cx.into_raw()).read();
        result
    }
}
impl super::runs::TombRuns {
    fn lookup(&mut self, lo: u64, hi: u64) -> Result<&mut Vec<CSiftTomb>, SiftError> {
        self.found.clear();
        self.entries.range(lo, hi, &mut self.found)?;
        tomb_radix_sort(as_tomb_slice_mut(&mut self.found));
        Ok(&mut self.found)
    }
}
impl super::runs::RunSlot {
    pub(super) fn spilled_range(&mut self, lo: u64, hi: u64) -> Result<&[CSiftTomb], SiftError> {
        let Some(runs) = self.get_mut().filter(|runs| !runs.entries.is_empty()) else {
            return Ok(&[]);
        };
        Ok(runs.lookup(lo, hi)?)
    }
}
impl CSiftTombLog {
    /// The tombstones of a row, oldest first.
    pub(crate) fn find(&mut self, key: u64) -> Result<&[CSiftTomb], SiftError> {
        let [main, recent] = [self.ents.entries(), self.recent.entries()].map(|entries| {
            let (start, count) = find_tomb_run(as_tomb_slice(entries), key);
            &entries[start..start + count]
        });
        if let Some(runs) = self.runs.get_mut().filter(|runs| !runs.entries.is_empty()) {
            let found = runs.lookup(key, key)?;
            found.extend_from_slice(main);
            found.extend_from_slice(recent);
            return Ok(found);
        }
        if recent.is_empty() {
            return Ok(main);
        }
        if main.is_empty() {
            return Ok(recent);
        }
        let total = main.len() + recent.len();
        unsafe {
            if total > self.caprun as usize {
                let count = u32::try_from(total).map_err(|_| SiftError::invariant("too many tombstones"))?;
                let cap = grow_cap(0, count.saturating_mul(2), 8);
                let buf =
                    pg_alloc_aligned(self.cxt.map(|cx| cx.as_ref()), cap as usize * size_of::<CSiftTomb>(), 8, false)?
                        .as_mut_ptr()
                        .cast::<u8>();
                if let Some(old) = self.run {
                    free_opt(old.as_ptr());
                }
                self.run = ptr::NonNull::new(buf.cast());
                self.caprun = cap;
            }
            let run = self.run.ok_or_else(|| SiftError::invariant("missing tombstone scratch"))?.as_ptr();
            write_slice(run, main);
            write_slice(run.add(main.len()), recent);
            Ok(opt_slice(run, total))
        }
    }
    /// The entries in memory: the main array and the recent one, each sorted.
    pub(crate) fn arrays(&self) -> [&[CSiftTomb]; 2] {
        [self.ents.entries(), self.recent.entries()]
    }
    /// Whether some row of the range has a tombstone.
    pub(crate) fn any(&mut self, lo: u64, hi: u64) -> Result<bool, SiftError> {
        if self.arrays().iter().any(|ents| tomb_run_in_range(as_tomb_slice(ents), lo, hi)) {
            return Ok(true);
        }
        Ok(tomb_run_in_range(as_tomb_slice(self.runs.spilled_range(lo, hi)?), lo, hi))
    }
    /// Whether some rows were replaced by a version that the indexes do not name.
    pub(crate) fn has_hot(&self) -> bool {
        self.hotm.is_some() || self.has_spilled_links()
    }
    /// The row that `key` replaced without index entries of its own.
    pub(crate) fn hot_pred(&self, key: u64) -> Result<Option<u64>, SiftError> {
        if let Some(table) = self.hotm {
            let mut a = pg_leaf!(InspectRuntime; n0: 9, p0: table.as_ptr(), u0: key);
            unsafe { a.read() };
            if a.b0 {
                return Ok(Some(a.u1));
            }
        }
        let mut older = Vec::new();
        if let Some(runs) = self.runs.get() {
            runs.links.range(key, key, &mut older)?;
        }
        Ok(older.last().map(|link| link.pred))
    }
    /// The first row of the chain that `key` belongs to.
    pub(crate) fn hot_root(&self, mut key: u64) -> Result<u64, SiftError> {
        while let Some(pred) = self.hot_pred(key)? {
            key = pred;
        }
        Ok(key)
    }
    /// Marks the rows of a block that a version without index entries replaced. `pos` keeps the place in both
    /// arrays for a caller that goes through the blocks in order.
    pub(crate) fn hot_offsets(
        &mut self,
        rel: &HostRel,
        block: u32,
        mut pos: Option<&mut [u32; 2]>,
        mask: &mut [u64],
    ) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        if pos.is_none() {
            crate::tomb::tomb::sift_tomb_hot_probes.fetch_add(1, Ordering::Relaxed);
        }
        let lo = u64::from(block) << 16;
        let hi = lo | 0xFFFF;
        let mut mark = |ents: &[CSiftTomb], from: usize| {
            mark_hot_offsets(as_tomb_slice(ents), from, hi, mask).map_err(|(off, blk)| {
                let detail = format!("The log names the heap offset {off} of block {blk}.");
                tomb_corrupt(rel, &detail)
            })
        };
        let spilled = self.runs.spilled_range(lo, hi)?;
        mark(spilled, find_tomb_run(as_tomb_slice(spilled), lo).0)?;
        for (i, ents) in self.arrays().into_iter().enumerate().filter(|(_, ents)| !ents.is_empty()) {
            let from = match pos.as_deref_mut() {
                Some(pos) => {
                    let from = tomb_gallop(as_tomb_slice(ents), pos[i] as usize, lo);
                    pos[i] = from as u32;
                    from
                }
                None => find_tomb_run(as_tomb_slice(ents), lo).0,
            };
            mark(ents, from)?;
        }
        Ok(())
    }
}
