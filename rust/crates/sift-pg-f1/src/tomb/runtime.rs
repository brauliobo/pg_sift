use crate::bm25::consts::SIFT_SEG_WBUF_OPEN;
use crate::common::host_out;
use crate::common::pg_alloc_u8 as pg_alloc;
use crate::common::{corrupt_other_err, invariant_err, pg_free};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::store::types::CSiftSegEntry;
pub use crate::tomb::abi::*;
use crate::tomb::tomb::{CSiftTomb, TombEntry, as_tomb_slice, as_tomb_slice_mut, sift_tomb_is_seg};
use crate::tomb::write::CSiftTombChan;
use core::ffi::{c_int, c_void};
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
pub(crate) fn tomb_corrupt(rel: *mut HostRel, detail: &str) -> SiftError {
    if let Err(e) = crate::tomb::ops::tomb_corrupt_rs(rel, detail) {
        return e;
    }
    let mut name_buf = [0u8; 128];
    if !rel.is_null() {
        sift_f1c_rel_name(rel, name_buf.as_mut_ptr(), name_buf.len());
    }
    corrupt_other_err(detail)
}
pub unsafe extern "C" fn sift_tomb_find_seg(dir: *const SiftDirSnapshot) -> *const CSiftSegEntry {
    unsafe {
        if dir.is_null() {
            return ptr::null();
        }
        let mut segs = ptr::null();
        let n = sift_f1lt_dir_segs(dir.cast(), &mut segs);
        if n <= 0 || segs.is_null() {
            return ptr::null();
        }
        let sl = opt_slice(segs, n.max(0) as usize);
        for (i, s) in sl.iter().enumerate() {
            if sift_tomb_is_seg(s) {
                return segs.add(i);
            }
        }
        ptr::null()
    }
}
pub unsafe fn sift_tomb_empty(t: *const CSiftTombLog) -> bool {
    unsafe { t.as_ref() }.is_none_or(|log| log.nents.saturating_add(log.nrecent) == 0 && log.spilled.nruns == 0)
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
    t.nents = 0;
    t.nrecent = 0;
    t.dvecs = 0;
    t.dv_oldest = INVALID_XID;
    unsafe {
        sift_srun_reset(&mut t.spilled);
        sift_srun_reset(&mut t.hotspilled);
        if !t.hotm.is_null() {
            sift_f1lt_hotm_destroy(t.hotm);
            t.hotm = ptr::null_mut();
        }
    }
}
pub unsafe fn tomb_reset(t: *mut CSiftTombLog, e: *const CSiftSegEntry) {
    unsafe {
        let Some(log) = t.as_mut() else {
            return;
        };
        let (generation, hdr) = e.as_ref().map_or((0, INVALID_BLOCK_NUMBER), |seg| (seg.generation, seg.header_blk));
        tomb_unread_inner(log, generation, hdr);
        log.foldable = 0;
        log.foldable_dv = 0;
        log.fold_due = false;
    }
}
pub unsafe extern "C" fn sift_tomb_forget(t: *mut CSiftTombLog) {
    unsafe { tomb_reset(t, ptr::null()) };
}
pub unsafe fn sift_tomb_xact_end(t: *mut CSiftTombLog) {
    unsafe {
        let Some(log) = t.as_mut() else {
            return;
        };
        log.written = 0;
        let active = sift_f1lt_srun_active(&log.spilled) || sift_f1lt_srun_active(&log.hotspilled);
        if active {
            let (g, h) = (log.generation, log.hdr);
            tomb_unread_inner(log, g, h);
        }
    }
}
unsafe fn merge_into_arr(
    cxt: *mut sift_abi::HostMemCtx,
    arr: &mut *mut CSiftTomb,
    na: &mut u32,
    cap: &mut u32,
    b: &[CSiftTomb],
) -> Result<(), SiftError> {
    unsafe {
        let k = na.saturating_add(b.len() as u32);
        if k > *cap {
            let new_cap = grow_cap(*cap, k, 64);
            let mut p = (*arr).cast();
            sift_f1lt_regrow_huge_try(cxt, &mut p, (new_cap as usize) * size_of::<CSiftTomb>())?;
            *arr = p.cast::<CSiftTomb>();
            *cap = new_cap;
        }
        if !b.is_empty() && !(*arr).is_null() {
            let dst = opt_slice_mut(*arr, k as usize);
            merge_tombs_in_place(as_tomb_slice_mut(dst), *na as usize, as_tomb_slice(b));
        }
        *na = k;
        Ok(())
    }
}
pub(crate) fn tomb_flatten_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    unsafe {
        if t.nrecent == 0 {
            return Ok(());
        }
        let rec = opt_slice(t.recent, t.nrecent as usize);
        let (mut ents, mut nents, mut capents) = (t.ents, t.nents, t.capents);
        merge_into_arr(t.cxt, &mut ents, &mut nents, &mut capents, rec)?;
        t.ents = ents;
        t.nents = nents;
        t.capents = capents;
        t.nrecent = 0;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_tomb_flatten(t: *mut CSiftTombLog) -> Result<(), SiftError> {
    let log = unsafe { t.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
    tomb_flatten_inner(log)
}
fn tomb_spill_inner(t: &mut CSiftTombLog) -> Result<(), SiftError> {
    unsafe {
        tomb_flatten_inner(t)?;
        sift_pg_base::host_result!(sift_f1lt_srun_add_try(&mut t.spilled, t.ents.cast(), u64::from(t.nents)))?;
        pg_free(t.ents);
        t.ents = ptr::null_mut();
        t.nents = 0;
        t.capents = 0;
        if !t.hotm.is_null() {
            sift_f1lt_hotm_spill_try(&mut t.hotm, &mut t.hotspilled)?;
        }
        Ok(())
    }
}
fn tomb_add_inner(t: &mut CSiftTombLog, batch: &mut [CSiftTomb], limit: u64) -> Result<(), SiftError> {
    unsafe {
        let mut hot_err: Option<SiftError> = None;
        let (dvecs, dv_oldest) = scan_tomb_batch(as_tomb_slice(batch), t.dv_oldest, |succ, pred| {
            if hot_err.is_none()
                && let Err(e) = sift_f1lt_hotm_enter_try(&mut t.hotm, t.cxt, succ, pred)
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
        let plan = plan_tomb_merge(t.nents, t.nrecent, n as u32, t.spill, limit);
        if plan.into_main {
            let (mut ents, mut nents, mut capents) = (t.ents, t.nents, t.capents);
            merge_into_arr(t.cxt, &mut ents, &mut nents, &mut capents, kept)?;
            t.ents = ents;
            t.nents = nents;
            t.capents = capents;
        } else {
            let (mut rec, mut nrec, mut caprec) = (t.recent, t.nrecent, t.caprecent);
            merge_into_arr(t.cxt, &mut rec, &mut nrec, &mut caprec, kept)?;
            t.recent = rec;
            t.nrecent = nrec;
            t.caprecent = caprec;
            if plan.flatten_after {
                tomb_flatten_inner(t)?;
            }
        }
        if plan.spill_after {
            tomb_spill_inner(t)?;
        }
        Ok(())
    }
}
unsafe fn tomb_sync_hdr_inner(
    rel: *mut HostRel,
    t: &mut CSiftTombLog,
    dir: *const c_void,
) -> Result<Option<(*const CSiftSegEntry, u64, u32, bool)>, SiftError> {
    unsafe {
        let e_ptr = sift_tomb_find_seg(dir.cast());
        let Some(e) = e_ptr.as_ref() else {
            tomb_reset(t, ptr::null());
            return Ok(None);
        };
        if e.generation != t.generation {
            if t.generation == 0 {
                tomb_reset(t, e_ptr);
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
        } else if let Some(n) = sift_f1lt_tomb_table_count_try(rel, e_ptr, t)? {
            return Ok(Some((e_ptr, n, t.last, true)));
        }
        let info = sift_f1lt_read_tomb_hdr_try(rel, e_ptr)?;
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
        Ok(Some((e_ptr, info.nentries, start_blk, false)))
    }
}
pub(crate) fn spilled_range_inner(
    t: &mut CSiftTombLog,
    lo: u64,
    hi: u64,
) -> Result<(*const CSiftTomb, u32), SiftError> {
    unsafe {
        t.nfound = 0;
        if t.spilled.nruns > 0 {
            t.found = host_out(t.found, |output, eb| {
                sift_f1lt_srun_range_try(&t.spilled, lo, hi, output, &mut t.nfound, &mut t.capfound, eb)
            })?;
        }
        if t.nfound > 1 && !t.found.is_null() {
            tomb_radix_sort(as_tomb_slice_mut(opt_slice_mut(t.found, t.nfound as usize)));
        }
        Ok((t.found, t.nfound))
    }
}
fn tomb_find_inner(t: &mut CSiftTombLog, key: u64) -> Result<(*const CSiftTomb, c_int), SiftError> {
    unsafe {
        let (m_sl, r_sl) = (opt_slice(t.ents, t.nents as usize), opt_slice(t.recent, t.nrecent as usize));
        let (m_lo, nm) = find_tomb_run(as_tomb_slice(m_sl), key);
        let (r_lo, nr) = find_tomb_run(as_tomb_slice(r_sl), key);
        if t.spilled.nruns > 0 {
            let (_, ns) = spilled_range_inner(t, key, key)?;
            let total = (ns as usize) + nm + nr;
            if (total as u32) > t.capfound {
                let new_cap = grow_cap(0, (total as u32).saturating_mul(2), 16);
                let mut fp = t.found.cast();
                sift_f1lt_regrow_huge_try(t.cxt, &mut fp, (new_cap as usize) * size_of::<CSiftTomb>())?;
                t.found = fp.cast::<CSiftTomb>();
                t.capfound = new_cap;
            }
            if total > 0 && !t.found.is_null() {
                let dst = opt_slice_mut(t.found, total);
                let ns_u = ns as usize;
                if nm > 0 {
                    dst[ns_u..ns_u + nm].copy_from_slice(&m_sl[m_lo..m_lo + nm]);
                }
                if nr > 0 {
                    dst[ns_u + nm..ns_u + nm + nr].copy_from_slice(&r_sl[r_lo..r_lo + nr]);
                }
            }
            return Ok((if total > 0 { t.found } else { ptr::null() }, total as i32));
        }
        let total = nm + nr;
        if nr == 0 {
            let ptr_m = if nm > 0 { t.ents.add(m_lo) } else { ptr::null() };
            return Ok((ptr_m, total as i32));
        }
        if nm == 0 {
            return Ok((t.recent.add(r_lo), total as i32));
        }
        if (total as u32) > t.caprun {
            let new_cap = grow_cap(0, (total as u32).saturating_mul(2), 8);
            let nb = pg_alloc(t.cxt, (new_cap as usize) * size_of::<CSiftTomb>(), false)?.cast::<CSiftTomb>();
            pg_free(t.run);
            t.run = nb;
            t.caprun = new_cap;
        }
        let dst = opt_slice_mut(t.run, total);
        dst[..nm].copy_from_slice(&m_sl[m_lo..m_lo + nm]);
        dst[nm..total].copy_from_slice(&r_sl[r_lo..r_lo + nr]);
        Ok((t.run, total as i32))
    }
}
pub(crate) unsafe fn sift_rs_f1_tomb_sync_hdr(
    rel: *mut HostRel,
    t: *mut CSiftTombLog,
    dir: *const c_void,
) -> Result<(), SiftError> {
    unsafe {
        let log = t.as_mut().ok_or_else(|| invariant_err("null tomb log"))?;
        let _ = tomb_sync_hdr_inner(rel, log, dir)?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_tomb_sync(
    rel: *mut HostRel,
    t: *mut CSiftTombLog,
    dir: *const c_void,
    maint: bool,
) -> Result<(), SiftError> {
    unsafe {
        let log = t.as_mut().ok_or_else(|| invariant_err("null tomb log"))?;
        let (mut cache_lim, mut work_kb, mut maint_kb) = (0u64, 0u64, 0u64);
        sift_f1lt_sync_mem_params(&mut cache_lim, &mut work_kb, &mut maint_kb);
        let budget = compute_sync_budget(cache_lim, work_kb, maint_kb, log.written, maint, log.spill);
        let Some((e_ptr, n, mut blk, pub_mode)) = tomb_sync_hdr_inner(rel, log, dir)? else {
            return Ok(());
        };
        let seg = *e_ptr;
        if log.spill && u64::from(log.nents) + u64::from(log.nrecent) > budget.limit {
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
        struct SyncBatchGuard(*mut c_void);
        impl Drop for SyncBatchGuard {
            fn drop(&mut self) {
                sift_f1lt_sync_batch_end(self.0);
            }
        }
        let mut cap = ((n - log.synced).min(budget.chunk) as u32 + SIFT_TOMB_CAP as u32).max(64);
        let mut scope_ptr = ptr::null_mut();
        let mut batch_ptr: *mut CSiftTomb = sift_pg_base::guard::result_out(ptr::null_mut(), |output| {
            sift_f1lt_sync_batch_begin_try(budget.batch_budget, cap, &mut scope_ptr, output)
        })?;
        let _batch_guard = SyncBatchGuard(scope_ptr);
        let (mut nb, mut synced, mut last, mut lc) = (0u32, log.synced, log.last, log.lastcnt);
        let mut vis = 0u32;
        let mut rd =
            CSiftTombPageRead { next: INVALID_BLOCK_NUMBER, nent: 0, entries: [CSiftTomb::default(); SIFT_TOMB_CAP] };
        while blk != INVALID_BLOCK_NUMBER {
            let from = if blk == last { lc } else { 0 };
            sift_f1lt_read_tomb_page_try(rel, seg.generation, blk, from, pub_mode && !maint, n - synced, &mut rd)?;
            vis = vis.saturating_add(1);
            if vis > 4096 {
                let nblks = host_out(0u32, |output, err| sift_f1lt_rel_nblocks_try(rel, output, err))?;
                if chain_step_is_cycle(vis, nblks, 4096) {
                    return Err(tomb_corrupt(rel, "The tombstone pages form a loop."));
                }
            }
            let count = rd.nent.saturating_sub(from);
            if nb.saturating_add(count) > cap {
                cap = cap.saturating_mul(2).max(nb.saturating_add(rd.nent)).max(64);
                sift_f1lt_sync_batch_grow_try(scope_ptr, &mut batch_ptr, cap)?;
            }
            for i in 0..count as usize {
                let mut ent = rd.entries[i];
                ent.seq = log.seqbase.wrapping_add(synced as u32);
                synced += 1;
                if log.followed {
                    let (h_ptr, hn) = tomb_find_inner(log, ent.key)?;
                    let existing = opt_slice(h_ptr, hn.max(0) as usize);
                    if tomb_followed_dup(as_tomb_slice(existing), &TombEntry(ent)) {
                        continue;
                    }
                }
                batch_ptr.add(nb as usize).write(ent);
                nb += 1;
            }
            last = blk;
            lc = rd.nent;
            blk = rd.next;
            if u64::from(nb) >= budget.chunk {
                sift_f1lt_sync_batch_assert_try(scope_ptr)?;
                let batch_slice = opt_slice_mut(batch_ptr, nb as usize);
                tomb_add_inner(log, batch_slice, budget.limit)?;
                nb = 0;
                log.synced = synced;
                log.last = last;
                log.lastcnt = lc;
            }
        }
        if nb > 0 {
            sift_f1lt_sync_batch_assert_try(scope_ptr)?;
            let batch_slice = opt_slice_mut(batch_ptr, nb as usize);
            tomb_add_inner(log, batch_slice, budget.limit)?;
        }
        log.synced = synced;
        log.last = last;
        log.lastcnt = lc;
        if seg.kind == SIFT_SEG_WBUF_OPEN && log.append_gen == seg.generation {
            log.append_tail = last;
        }
        Ok(())
    }
}
impl CSiftTombLog {
    /// The tombstones of a row, oldest first.
    pub(crate) fn find(&mut self, key: u64) -> Result<&[CSiftTomb], SiftError> {
        let (found, n) = tomb_find_inner(self, key)?;
        // SAFETY: the log holds this many entries there until it changes.
        Ok(unsafe { opt_slice(found, n.max(0) as usize) })
    }
    fn arrays(&self) -> [&[CSiftTomb]; 2] {
        // SAFETY: the log owns both arrays with their counts.
        unsafe { [opt_slice(self.ents, self.nents as usize), opt_slice(self.recent, self.nrecent as usize)] }
    }
    /// Whether some row of the range has a tombstone.
    pub(crate) fn any(&mut self, lo: u64, hi: u64) -> Result<bool, SiftError> {
        if self.arrays().iter().any(|ents| tomb_run_in_range(as_tomb_slice(ents), lo, hi)) {
            return Ok(true);
        }
        let (spilled, n) = spilled_range_inner(self, lo, hi)?;
        // SAFETY: the lookup left this many entries there.
        Ok(tomb_run_in_range(as_tomb_slice(unsafe { opt_slice(spilled, n as usize) }), lo, hi))
    }
    /// Whether some rows were replaced by a version that the indexes do not name.
    pub(crate) fn has_hot(&self) -> bool {
        !self.hotm.is_null() || self.hotspilled.nruns > 0
    }
    /// The row that `key` replaced without index entries of its own.
    pub(crate) fn hot_pred(&self, key: u64) -> Result<Option<u64>, SiftError> {
        let mut pred = 0;
        // SAFETY: the log owns the table of links and the spilled runs.
        unsafe {
            if !self.hotm.is_null() && sift_f1lt_hotm_find(self.hotm, key, &mut pred) {
                return Ok(Some(pred));
            }
            if self.hotspilled.nruns == 0 {
                return Ok(None);
            }
            let (older, n, _cap) = host_out((ptr::null_mut::<CHotLink>(), 0u32, 0u32), |(older, n, cap), eb| {
                sift_f1lt_srun_range_try(&self.hotspilled, key, key, older, n, cap, eb)
            })?;
            let last = opt_slice(older, n as usize).last().map(|link| link.pred);
            pg_free(older);
            Ok(last)
        }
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
                tomb_corrupt(ptr::from_ref(rel).cast_mut(), &detail)
            })
        };
        let (spilled, n) = spilled_range_inner(self, lo, hi)?;
        // SAFETY: the lookup left this many entries there.
        let spilled = unsafe { opt_slice(spilled, n as usize) };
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
