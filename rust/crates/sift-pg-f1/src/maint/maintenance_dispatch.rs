use super::maintenance_hooks::*;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_palloc;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_log_maint, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_current,
    sift_cpg_xid_state,
};
use crate::dml::tomb_dv::{CSiftDvRec, sift_dv_rekey_slots};
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;

use crate::maint::MAINT_PART_KB;
use crate::maint::dv_net_orch::DvSettleRs;
use crate::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::maint::fold_hooks::xid_precedes;
use crate::maint::merge::driver::{sift_rs_maint_wbuf_read_due_idx, sift_rs_maint_wbuf_share_due_idx};
use crate::seg::core_exports::column_directory;
use crate::tomb::iter::TombWalk;
use crate::track::SiftTombC;
use crate::wbuf::pending::sift_rs_cwbuf_seal;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF1Log, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::maint::DvMove;
use sift_f1_col::maint_pick::dv_rekey_lookup;
use sift_host::SiftError;

use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::GetCurrentTimestamp;
use sift_pg_base::pg::externs::index_close;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::mcxt::host_mcxt_delete;
use sift_pg_base::pg::server::ExecDropSingleTupleTableSlot;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_base::pg::server::table_slot_create;
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
use sift_pg_sys::pg::LockPage;
use sift_pg_sys::pg::pfree;
use std::ffi::{c_char, c_int, c_void};
#[repr(C)]
struct HeapDeadRs {
    scan: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    nblocks: u32,
    _pad: u32,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    ord: *mut c_int,
    scx: *mut HostMemCtx,
}
pub(crate) struct AdoptPrepOut {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) guard: sift_pg_base::pg::PgMcxtGuard,
    pub(crate) scx: *mut HostMemCtx,
    pub(crate) ready: bool,
    pub(crate) segs: *mut SiftSegEntry,
    pub(crate) nsegs: c_int,
    pub(crate) snap: *mut c_void,
    pub(crate) oid: u32,
    pub(crate) ver: u64,
}
pub(crate) unsafe fn adopt_prep(relation: &HostRel, tried_idx: u32, tried_ver: u64) -> Result<AdoptPrepOut, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let cur = sift_cpg_mcxt_current();
        let cx = sift_pg_base::pg::mcxt::mcxt_create_small(cur, c"sift_col adopt partitions")?;
        let guard = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut out = AdoptPrepOut {
            cx,
            guard,
            scx: ptr::null_mut(),
            ready: false,
            segs: ptr::null_mut(),
            nsegs: 0,
            snap: ptr::null_mut(),
            oid: 0,
            ver: 0,
        };
        let q = crate::leaf::helpers::maintenance_index_info(relation);
        if q.8 && q.9 && pg::rows_test_no_track().3 {
            let dir = column_directory(&*index, false, false)?;
            let snap = dir.0;
            maint_use_partitions_rs(&*snap);
            let ver = dir.header().version;
            let myoid = (*index).oid();
            if MAINT_PART_KB.load(core::sync::atomic::Ordering::Relaxed) != 0
                && !(tried_idx == myoid && tried_ver == u64::from(ver))
                && pg::run(|eb| pg::raw::dir_parts_read(index.cast(), snap.cast(), eb))?.0 == 0
            {
                let cxc = pg::run(|eb| pg::raw::maint_segment_cx(eb))?;
                out.segs = snap.add(1).cast();
                out.scx = ptr::with_exposed_provenance_mut(cxc as usize);
                out.nsegs = dir.header().nsegs;
                out.snap = core::mem::ManuallyDrop::new(dir).0.cast();
                out.oid = myoid;
                out.ver = u64::from(ver);
                out.ready = true;
            }
        }
        Ok(out)
    }
}
pub(crate) unsafe fn adopt_commit(
    index: &HostRel,
    snap: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    parts: &[(usize, SiftBound)],
) -> Result<(), SiftError> {
    let snap = snap.as_ptr();
    unsafe {
        let segs = crate::store::ops::column_entries(&*snap.cast());
        let mut neu: Vec<SiftSegEntry> = parts.iter().map(|&(at, _)| segs[at]).collect();
        let mut gens: Vec<u64> = neu.iter().map(|e| e.seg_gen).collect();
        let mut lo_buf = vec![[0u8; 40]; parts.len()];
        let mut open_end = SiftBound::default();
        sift_bound_clear(&mut open_end);
        for (k, ((_, lo), packed)) in parts.iter().zip(&mut lo_buf).enumerate() {
            sift_bound_pack(if k == 0 { &open_end } else { lo }, packed.as_mut_ptr());
        }
        let mut a =
            Adopt { n: parts.len() as i32, gens: gens.as_mut_ptr(), neu: neu.as_mut_ptr(), lo: lo_buf.as_mut_ptr() };
        let mut ma = DirMutArg { kind: 0, data: (&raw mut a).cast() };
        host_result!(ma.apply(index))
    }
}
fn xid_state(xid: u32) -> c_int {
    unsafe { sift_cpg_xid_state(xid) }
}
pub(super) fn committed(xid: u32) -> bool {
    xid_state(xid) == SIFT_XID_COMMITTED as i32
}
pub(super) fn aborted(xid: u32) -> bool {
    xid >= 3 && xid_state(xid) == SIFT_XID_ABORTED as i32
}
impl DvWalkState<'_> {
    unsafe fn open(index: &HostRel, log: &HostF1Log, hz: u32) -> Result<Self, SiftError> {
        let (index_p, log_p) = (index.as_ptr(), log.as_ptr());
        unsafe {
            let st = dv_settle_begin_rs(index)?;
            match TombWalk::new(log_p.cast::<crate::tomb::abi::CSiftTombLog>().as_mut()) {
                Ok(walk) => Ok(Self { index: index_p, log: log_p, st, walk, cur: Vec::new(), hz }),
                Err(e) => {
                    let _ = dv_settle_end_rs(&*st);
                    Err(e)
                }
            }
        }
    }
    /// Takes the rows that committed transactions before `horizon` deleted out of the segments. `newest` is the newest of these transactions.
    ///
    /// # Safety
    /// `index` is an open Format 1 index that this session maintains, and `log` its log.
    pub(super) unsafe fn fold(index: &HostRel, log: &HostF1Log, horizon: u32, newest: u32) -> Result<u64, SiftError> {
        pg::run(|eb| unsafe { pg::raw::wal_snapshot_conflict(index.as_ptr().cast(), u64::from(newest), eb) })?;
        let mut walk = unsafe { Self::open(index, log, horizon) }?;
        let mut cleared = 0;
        let walked = walk.clear_settled(&mut cleared);
        walk.end();
        let changed = if cleared == 0 {
            Ok(())
        } else {
            pg::run(|eb| unsafe {
                pg::raw::directory_change(index.as_ptr().cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, false, eb)
            })
            .map(drop)
        };
        walked?;
        changed?;
        Ok(cleared)
    }
    /// Writes the records of the segments `old` again: for the unit of `moves` that has their rows, or as one mark for each live row.
    ///
    /// # Safety
    /// `index` is an open Format 1 index.
    pub(super) unsafe fn rekey(index: &HostRel, old: &[u64], moves: &[DvMove]) -> Result<(), SiftError> {
        let mut old = old.to_vec();
        old.sort_unstable();
        let log = unsafe {
            guard(|| LockPage(index.as_ptr().cast(), SIFT_TOMB_LOCK_BLKNO, EXCLUSIVE_LOCK))?;
            let log: *mut HostF1Log = crate::root::tomblog::col_log_impl(index, true)?.cast();
            let mut ch = crate::track::SiftTombChanC::default();
            if log.is_null() || pg::dvecs(log, (&raw mut ch).cast()).0 == 0 {
                return Ok(());
            }
            log
        };
        let mut walk = unsafe { Self::open(index, &*log, 0) }?;
        let walked = walk.write_again(&old, moves);
        walk.end();
        walked
    }
    fn end(self) {
        let _ = unsafe { dv_settle_end_rs(&*self.st) };
    }
    fn record(&mut self) -> (&mut DvSettleRs, &CSiftDvRec) {
        // SAFETY: `open` made `st`, and `end` takes this value.
        unsafe { &mut *self.st }.parts()
    }
    fn clear_settled(&mut self, cleared: &mut u64) -> Result<(), SiftError> {
        while self.advance(|xid, horizon| xid >= 3 && xid_precedes(xid, horizon) && committed(xid))? {
            let (segments, rec) = self.record();
            *cleared += segments.clear(rec)?;
        }
        Ok(())
    }
    fn write_again(&mut self, old: &[u64], moves: &[DvMove]) -> Result<(), SiftError> {
        let mut keys = Vec::new();
        while self.advance(|_, _| true)? {
            let (segments, rec) = self.record();
            if old.binary_search(&rec.generation).is_err() || aborted(rec.xid) || !segments.any_live(rec)? {
                continue;
            }
            if let Some((generation, unit)) = dv_rekey_lookup(moves, rec.generation, rec.desc.part) {
                self.append_moved(generation, unit)?;
            } else {
                keys.resize(rec.desc.count as usize, 0);
                let n = segments.live_keys(rec, &mut keys)?;
                self.append_deletes(&keys[..n])?;
            }
        }
        Ok(())
    }
    /// Goes to the next record whose transaction `take` accepts, given the horizon too. False at the end.
    fn advance(&mut self, take: impl Fn(u32, u32) -> bool) -> Result<bool, SiftError> {
        loop {
            let slots = self.walk.next_record()?;
            let Some(head) = slots.first() else { return Ok(false) };
            if slots.len() > 1 && take(head.xid, self.hz) {
                self.cur.clear();
                self.cur.extend_from_slice(slots);
                // SAFETY: as in `record`.
                unsafe { &mut *self.st }.decode(&self.cur);
                return Ok(true);
            }
        }
    }
    fn append_moved(&mut self, generation: u64, unit: u32) -> Result<(), SiftError> {
        sift_dv_rekey_slots(&mut self.cur, generation, unit);
        unsafe { pg::tomb_append_many(&*self.index, &*self.log, &self.cur) }
    }
    fn append_deletes(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        let (_, &CSiftDvRec { xid, cid, .. }) = self.record();
        let mark = |&key| SiftTombC { key, xid, cid, succ: 0, kind: SIFT_TOMB_DELETE as u16, flags: 0, seq: 0 };
        let marks: Vec<SiftTombC> = keys.iter().map(mark).collect();
        unsafe { pg::tomb_append_many(&*self.index, &*self.log, &marks) }
    }
}
pub(crate) unsafe fn net_refresh_begin(
    relation: &HostRel,
) -> Result<Option<(*mut HostMemCtx, *mut SiftSegEntry, c_int, *mut sift_abi::handles::SiftDirSnapshot)>, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        if pg::recovery_in_progress() != 0 || pg::relation_uses_local_buffers(&*index) || !pg::rows_test_no_track().4 {
            return Ok(None);
        }
        let CpgDirRead { snap, segs, nsegs, .. } = cpg_dir_read(relation)?;
        let cxc = pg::run(|eb| pg::raw::maint_segment_cx(eb))?;
        Ok(Some((cxc.cast(), segs, nsegs, snap)))
    }
}
pub(crate) unsafe fn reap_overflow_begin(
    relation: &HostRel,
    heap: &HostRel,
) -> Result<Option<(*mut HostMemCtx, *mut SiftSegEntry, *mut c_int, c_int, *mut c_void, *mut c_void)>, SiftError> {
    let (index, heap) = (relation.as_ptr(), heap.as_ptr());
    unsafe {
        if pg::run(|eb| pg::raw::col_leaf_stats(index.cast(), eb))? == 0 {
            return Ok(None);
        }
        let fc = pg::run(|eb| pg::raw::table_index_fetch_begin(heap.cast(), eb))?;
        let scan = ptr::with_exposed_provenance_mut(fc.0 as usize);
        let slot = guard(|| table_slot_create(heap, ptr::null_mut()))?;
        let nblocks = guard(|| RelationGetNumberOfBlocksInFork(heap, 0))?;
        let CpgDirRead { snap, segs, nsegs, .. } = cpg_dir_read(relation)?;
        let ord_p = sift_cpg_palloc(None, (nsegs.max(1) as usize) * size_of::<c_int>(), false)?;
        let scx = pg::run(|eb| pg::raw::maint_segment_cx(eb))? as *mut HostMemCtx;
        let h = Box::into_raw(Box::new(HeapDeadRs {
            scan,
            slot: slot.cast(),
            nblocks,
            _pad: 0,
            snap: snap.cast(),
            ord: ord_p.cast(),
            scx,
        }));
        let order = crate::table::col::live::dir_clear_order_rs(sift_pg_base::guard::opt_slice(
            segs.cast(),
            nsegs.max(0) as usize,
        ));
        let mut n = 0;
        for i in order {
            ord_p.cast::<c_int>().add(n).write(i);
            n += 1;
        }
        let n = n as c_int;
        Ok(Some((scx, segs, ord_p.cast(), n, fc.1, h.cast())))
    }
}
pub(crate) unsafe fn reap_overflow_end(state: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>) {
    let Some(state) = state else {
        return;
    };
    unsafe {
        let Some(h) = sift_pg_base::guard::take_raw_box(state.as_ptr().cast::<HeapDeadRs>()) else {
            return;
        };
        let _ = host_mcxt_delete(h.scx);
        if !h.slot.is_null() {
            ExecDropSingleTupleTableSlot(h.slot);
        }
        let _ = pg::run(|eb| pg::raw::table_index_fetch_end(h.scan.cast(), eb));
        pfree(h.ord.cast());
        sift_cpg_dir_free(h.snap.cast());
    }
}
pub(crate) unsafe fn roots_check_commit(
    index: &HostRel,
    heap: &HostRel,
    gens: &mut [u64],
    nd: u64,
) -> Result<(), SiftError> {
    let (index, heap) = (index.as_ptr(), heap.as_ptr());
    unsafe {
        let st_ts = GetCurrentTimestamp();
        let found = pg::maint_atttypid(index.cast()) != 0
            && pg::run(|eb| pg::raw::run_in_subxact(index.cast(), heap.cast(), eb))? != 0;
        if !found {
            let mut rg = RootsG { gens: gens.as_mut_ptr(), n: gens.len() as c_int };
            let mut ma = DirMutArg { kind: 3, data: (&raw mut rg).cast() };
            host_result!(ma.apply(&*index))?;
            host_result!(sift_cpg_log_maint(&*index, c"flagged the string roots of".as_ptr(), st_ts, nd as i64, 0,))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn run_worker_body_rs(
    arg: Option<&mut WorkerStepArg>,
    cx: &sift_abi::HostMemCtx,
    name_slot: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    indexoid: u32,
    mode: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let name = name_slot.as_ptr().cast::<*const c_char>();
        let open_rx = || -> Result<*mut c_void, SiftError> {
            pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
            Ok(pg::run(|eb| pg::raw::try_open_index(u64::from(indexoid), i64::from(ROW_EXCLUSIVE_LOCK), eb))?.cast())
        };
        if mode == 2 || mode == 0 || mode == 1 {
            if rebaseline_step_rs(indexoid, cx, name_slot)? {
                let _ = rebaseline_step_rs(indexoid, cx, name_slot)?;
            }
            if mode == 2 {
                return Ok(());
            }
            let start_pass = if mode == 1 { 0 } else { 1 };
            for pass in start_pass..2 {
                let idx = open_rx()?;
                if !idx.is_null() {
                    let qc = pg::index_state(idx.cast());
                    let mut eb = SiftErrBuf::default();
                    let (_, dup) = sift_pg_base::pg::pg_try_eb_or(&mut eb, core::ptr::null_mut(), || {
                        sift_pg_base::pg::externs::MemoryContextStrdup(cx.as_ptr().cast(), qc.3)
                    });
                    *name = dup as *const c_char;
                    if qc.1 {
                        if pass == 0 {
                            let mut sd = false;
                            let rd = sift_rs_maint_wbuf_read_due_idx(&*idx.cast()).unwrap_or(false);
                            if !rd {
                                let _ = sift_rs_maint_wbuf_share_due_idx(&*idx.cast::<sift_abi::HostRel>(), &mut sd);
                            }
                            if rd || sd {
                                let _ = sift_rs_cwbuf_seal(&*idx.cast(), true);
                            }
                        } else {
                            if sift_rs_col_fold_due(&*idx.cast()).unwrap_or(false) {
                                let fs = GetCurrentTimestamp();
                                let rem = match sift_rs_col_fold_marks(&*idx.cast()) {
                                    Ok(rem) => rem,
                                    Err(e) => {
                                        index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
                                        return Err(e);
                                    }
                                };
                                if rem > 0 {
                                    let _ = sift_cpg_log_maint(
                                        &*idx.cast(),
                                        c"folded the marks of the log into".as_ptr(),
                                        fs,
                                        rem as i64,
                                        -1,
                                        &mut eb,
                                    );
                                    pg::raw::worker_ok(idx.cast(), 3, fs, &mut eb);
                                }
                            }
                        }
                    }
                    index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
                }
                pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
            }
            return Ok(());
        }
        let ws = arg.ok_or_else(|| SiftError::invariant("missing worker step"))?;
        let idx = open_rx()?;
        if !idx.is_null() {
            let qc = pg::index_state(idx.cast());
            let mut eb = SiftErrBuf::default();
            if qc.1 {
                let began = GetCurrentTimestamp();
                let (_, dup) = sift_pg_base::pg::pg_try_eb_or(&mut eb, core::ptr::null_mut(), || {
                    sift_pg_base::pg::externs::MemoryContextStrdup(cx.as_ptr().cast(), qc.3)
                });
                *name = dup as *const c_char;
                let pc = match pg::run(|eb| pg::raw::mops_promote(idx.cast(), eb)) {
                    Ok(v) => v,
                    Err(e) => {
                        index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
                        return Err(e);
                    }
                };
                if (pc as i64) > 0 {
                    ws.res = 1;
                    pg::raw::worker_ok(idx.cast(), sift_abi::engine::JOB_PROMOTE.into(), began, &mut eb);
                } else {
                    let mc = match pg::run(|eb| pg::raw::mops_merge_step(idx.cast(), eb)) {
                        Ok(v) => v,
                        Err(e) => {
                            index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
                            return Err(e);
                        }
                    };
                    if mc != 0 {
                        ws.res = 1;
                        pg::raw::worker_ok(idx.cast(), sift_abi::engine::JOB_MERGE.into(), began, &mut eb);
                    } else {
                        let mut got = false;
                        let st_lk = sift_cpg_maint_lock(&*idx.cast(), false, &mut got, &mut eb);
                        if st_lk != SiftStatus::Ok || !got {
                            ws.res = 3;
                        } else {
                            let _ = sift_cpg_maint_unlock(&*idx.cast(), &mut eb);
                            if ws.last && ws.worked {
                                pg::raw::mops_cut_free_end(idx.cast(), &mut eb);
                            }
                        }
                    }
                }
            }
            index_close(idx.cast(), ROW_EXCLUSIVE_LOCK);
        }
        pg::run(|eb| pg::raw::commit_transaction_command(eb))
    }
}
