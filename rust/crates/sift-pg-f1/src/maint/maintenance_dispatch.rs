use super::maintenance_hooks::*;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_log_maint, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_xid_state};
use crate::dml::tomb_dv::{CSiftDvRec, sift_dv_rekey_slots};
use crate::leaf::pg;

use crate::maint::MAINT_PART_KB;
use crate::maint::dv_net_orch::DvSettleRs;
use crate::maint::fold::{sift_rs_col_fold_due, sift_rs_col_fold_marks};
use crate::maint::fold_hooks::xid_precedes;
use crate::maint::merge::dispatch::segment_context;
use crate::maint::merge::driver::{sift_rs_maint_wbuf_read_due_idx, sift_rs_maint_wbuf_share_due_idx};
use crate::seg::core_exports::column_directory;
use crate::tomb::iter::TombWalk;
use crate::track::SiftTombC;
use crate::wbuf::pending::sift_rs_cwbuf_seal;
use core::ptr;
use sift_abi::{HostF1Log, HostRel};
use sift_f1_col::maint::DvMove;
use sift_f1_col::maint_pick::dv_rekey_lookup;
use sift_host::SiftError;

use crate::store::ops::Directory;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::ExecDropSingleTupleTableSlot;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_base::pg::server::table_slot_create;
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_core::sys::root::range::{SiftBound, sift_bound_clear, sift_bound_pack};
use sift_pg_sys::pg::GetCurrentTimestamp;
use sift_pg_sys::pg::LockPage;
use std::ffi::{c_char, c_int, c_void};
#[repr(C)]
pub(super) struct HeapDeadRs<'a> {
    scan: PgRef<'a, c_void>,
    slot: PgRef<'a, sift_abi::HostSlot>,
    nblocks: u32,
    snap: &'a sift_pg_base::abi::engine::CSiftDirSnapshot,
    ord: Option<&'a c_int>,
    scx: &'a sift_abi::HostMemCtx,
}
impl HeapDeadRs<'_> {
    pub(super) fn is_dead(&self, key: u64) -> Result<bool, SiftError> {
        let blk = (key >> 16) as u32;
        if blk >= self.nblocks {
            return Ok(true);
        }
        let mut tid = sift_pg_sys::pg::ItemPointerData {
            ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: (blk >> 16) as u16, bi_lo: blk as u16 },
            ip_posid: (key & 0xFFFF) as u16,
        };
        let mut ag = false;
        let mut ad = false;
        sift_pg_base::pg::pg_try_call(|| unsafe {
            let scan = self.scan.as_ptr().cast::<sift_pg_sys::pg::IndexFetchTableData>();
            let tam = (*(*scan).rel).rd_tableam;
            if let Some(f) = (*tam).index_fetch_tuple {
                let _ = f(
                    scan,
                    &raw mut tid,
                    &raw mut sift_pg_sys::pg::SnapshotAnyData,
                    self.slot.as_ptr().cast(),
                    &raw mut ag,
                    &raw mut ad,
                );
            }
            ad
        })
    }
}
pub(crate) fn adopt_prep(relation: &HostRel, tried_idx: u32, tried_ver: u64) -> Result<Option<Directory>, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let q = crate::leaf::helpers::maintenance_index_info(relation);
        if q.8 && q.9 && pg::rows_test_no_track().3 {
            let dir = column_directory(&*relation, false, false)?;
            let snap = core::ptr::from_ref(dir.header()).cast_mut();
            maint_use_partitions_rs(dir.header());
            let ver = dir.header().version;
            let myoid = (*index).oid();
            if MAINT_PART_KB.load(core::sync::atomic::Ordering::Relaxed) != 0
                && !(tried_idx == myoid && tried_ver == u64::from(ver))
                && pg::dir_parts_read(index.cast(), snap.cast())?.0 == 0
            {
                return Ok(Some(dir));
            }
        }
        Ok(None)
    }
}
pub(crate) fn adopt_commit(
    index: &HostRel,
    segs: &[SiftSegEntry],
    parts: &[(usize, SiftBound)],
) -> Result<(), SiftError> {
    unsafe {
        let neu: Vec<SiftSegEntry> = parts.iter().map(|&(at, _)| segs[at]).collect();
        let gens: Vec<u64> = neu.iter().map(|e| e.seg_gen).collect();
        let mut lo_buf = vec![[0u8; 40]; parts.len()];
        let mut open_end = SiftBound::default();
        sift_bound_clear(&mut open_end);
        for (k, ((_, lo), packed)) in parts.iter().zip(&mut lo_buf).enumerate() {
            sift_bound_pack(if k == 0 { &open_end } else { lo }, packed.as_mut_ptr());
        }
        let mut ma = DirMutArg::Adopt(Adopt { gens: &gens, neu: &neu, lo: &lo_buf });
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
impl<'a> DvWalkState<'a> {
    fn open(index: &'a HostRel, log: &'a HostF1Log, hz: u32) -> Result<Self, SiftError> {
        let log_p = log.as_ptr();
        unsafe {
            let st = dv_settle_begin_rs(index)?;
            match TombWalk::new(log_p.cast::<crate::tomb::abi::CSiftTombLog>().as_mut()) {
                Ok(walk) => Ok(Self { index, log, st, walk, cur: Vec::new(), hz }),
                Err(e) => {
                    let end_r = dv_settle_end_rs(st);
                    match end_r {
                        Ok(()) | Err(_) => Err(e),
                    }
                }
            }
        }
    }
    /// Takes the rows that committed transactions before `horizon` deleted out of the segments. `newest` is the newest of these transactions.
    pub(super) fn fold(index: &'a HostRel, log: &'a HostF1Log, horizon: u32, newest: u32) -> Result<u64, SiftError> {
        unsafe {
            pg::wal_snapshot_conflict(index, u64::from(newest))?;
            let mut walk = Self::open(index, log, horizon)?;
            let mut cleared = 0;
            let (walked, closed) = (walk.clear_settled(&mut cleared), walk.end());
            let changed = if cleared == 0 {
                Ok(())
            } else {
                pg::directory_change(index, ptr::null_mut(), ptr::null_mut(), 0, 0, false)
            };
            walked.and(closed).and(changed).map(|()| cleared)
        }
    }
    /// Writes the records of the segments `old` again: for the unit of `moves` that has their rows, or as one mark for each live row.
    pub(super) fn rekey(index: &'a HostRel, old: &[u64], moves: &[DvMove]) -> Result<(), SiftError> {
        let mut old = old.to_vec();
        old.sort_unstable();
        let log = unsafe {
            guard(|| LockPage(index.as_ptr().cast(), SIFT_TOMB_LOCK_BLKNO, EXCLUSIVE_LOCK))?;
            let Some(log) = crate::root::tomblog::col_log_impl(index, true)? else { return Ok(()) };
            let mut ch = crate::track::SiftTombChanC::default();
            if pg::dvecs(log, &mut ch).0 == 0 {
                return Ok(());
            }
            log
        };
        let mut walk = Self::open(index, log, 0)?;
        let walked = walk.write_again(&old, moves);
        walked.and(walk.end())
    }
    fn end(self) -> Result<(), SiftError> {
        dv_settle_end_rs(self.st)
    }
    fn record(&mut self) -> (&mut DvSettleRs<'a>, &CSiftDvRec) {
        // SAFETY: `open` made `st`, and `end` takes this value.
        self.st.parts()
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
                self.st.decode(&self.cur);
                return Ok(true);
            }
        }
    }
    fn append_moved(&mut self, generation: u64, unit: u32) -> Result<(), SiftError> {
        sift_dv_rekey_slots(&mut self.cur, generation, unit);
        pg::tomb_append_many(self.index, self.log, &self.cur)
    }
    fn append_deletes(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        let (_, &CSiftDvRec { xid, cid, .. }) = self.record();
        let mark = |&key| SiftTombC { key, xid, cid, succ: 0, kind: SIFT_TOMB_DELETE as u16, flags: 0, seq: 0 };
        let marks: Vec<SiftTombC> = keys.iter().map(mark).collect();
        pg::tomb_append_many(self.index, self.log, &marks)
    }
}
pub fn sift_rs_maint_net_refresh(index: &HostRel) -> Result<(), SiftError> {
    if pg::recovery_in_progress() != 0 || pg::relation_uses_local_buffers(index) || !pg::rows_test_no_track().4 {
        return Ok(());
    }
    super::dv_net_orch::sift_rs_maint_net_refresh_scan(
        index,
        &mut segment_context()?,
        Directory::read(index)?.columns(),
    )
}
pub fn sift_rs_maint_reap_overflow(index: &HostRel, heap: &HostRel) -> Result<(), SiftError> {
    unsafe {
        if pg::col_leaf_stats(index)? == 0 {
            return Ok(());
        }
        let dir = Directory::read(index)?;
        let order: Vec<_> = crate::table::col::live::dir_clear_order_rs(sift_pg_base::guard::opt_slice(
            dir.columns().as_ptr().cast(),
            dir.columns().len(),
        ))
        .collect();
        let mut scx = segment_context()?;
        let heap = heap.as_ptr();
        let nblocks = guard(|| RelationGetNumberOfBlocksInFork(heap, 0))?;
        let fc = pg::table_index_fetch_begin(&*heap.cast())?;
        let scan = PgRef::from_raw(ptr::with_exposed_provenance_mut(fc.0 as usize))
            .ok_or_else(|| SiftError::invariant("missing heap scan"))?;
        let result = (|| {
            let callback = PgRef::from_raw(fc.1).ok_or_else(|| SiftError::invariant("missing heap callback"))?;
            let slot = PgRef::from_raw(guard(|| table_slot_create(heap, ptr::null_mut()))?.cast())
                .ok_or_else(|| SiftError::invariant("missing heap slot"))?;
            let mut state =
                HeapDeadRs { scan, slot, nblocks, snap: dir.header(), ord: order.first(), scx: &*scx.mcxt().as_ptr() };

            let res = super::inspect_orch::sift_rs_maint_reap_overflow_scan(
                index,
                &mut scx,
                dir.columns(),
                &order,
                callback,
                &mut state,
            );
            ExecDropSingleTupleTableSlot(slot.as_ptr());
            res
        })();
        let end = pg::table_index_fetch_end(&mut *scan.as_ptr().cast());
        result.and(end.map(|_| ()))
    }
}
pub(crate) fn roots_check_commit(index: &HostRel, heap: &HostRel, gens: &mut [u64], nd: u64) -> Result<(), SiftError> {
    let (index, heap) = (index.as_ptr(), heap.as_ptr());
    unsafe {
        let st_ts = GetCurrentTimestamp();
        let found = pg::maint_atttypid(&*index.cast()) != 0 && pg::run_in_subxact(&*index.cast(), &*heap.cast())? != 0;
        if !found {
            let mut ma = DirMutArg::Roots(&gens);
            host_result!(ma.apply(&*index))?;
            host_result!(sift_cpg_log_maint(&*index, c"flagged the string roots of".as_ptr(), st_ts, nd as i64, 0,))?;
        }
        Ok(())
    }
}
pub(crate) fn run_worker_body_rs(
    arg: Option<&mut WorkerStepArg>,
    cx: &sift_abi::HostMemCtx,
    name_slot: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    indexoid: u32,
    mode: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let name = name_slot.as_ptr().cast::<*const c_char>();
        let open_rx = || -> Result<Option<OpenRel>, SiftError> {
            pg::set_current_statement_start_timestamp()?;
            let rel = pg::try_open_index(u64::from(indexoid), i64::from(ROW_EXCLUSIVE_LOCK))?;
            Ok(OpenRel::from_raw(rel.cast(), LockMode::ROW_EXCLUSIVE))
        };
        let save_name = |src| -> Result<(), SiftError> {
            *name = guard(|| sift_pg_base::pg::externs::MemoryContextStrdup(cx.as_ptr().cast(), src))?;
            Ok(())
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
                if let Some(idx) = open_rx()? {
                    let qc = pg::index_state(&idx);
                    save_name(qc.3)?;
                    if qc.1 && pass == 0 {
                        let mut due = sift_rs_maint_wbuf_read_due_idx(&idx)?;
                        if !due {
                            sift_rs_maint_wbuf_share_due_idx(&idx, &mut due)?;
                        }
                        if due {
                            sift_rs_cwbuf_seal(&idx, true)?;
                        }
                    } else if qc.1 && sift_rs_col_fold_due(&idx)? {
                        let fs = GetCurrentTimestamp();
                        let rem = sift_rs_col_fold_marks(&idx)?;
                        if rem > 0 {
                            host_result!(sift_cpg_log_maint(
                                &idx,
                                c"folded the marks of the log into".as_ptr(),
                                fs,
                                rem as i64,
                                -1
                            ))?;
                            pg::worker_ok(&idx, 3, fs)?;
                        }
                    }
                }
                pg::commit_transaction_command()?;
            }
            return Ok(());
        }
        let ws = arg.ok_or_else(|| SiftError::invariant("missing worker step"))?;
        if let Some(idx) = open_rx()? {
            let qc = pg::index_state(&idx);
            if qc.1 {
                let began = GetCurrentTimestamp();
                save_name(qc.3)?;
                let job = if (pg::mops_promote(&idx)? as i64) > 0 {
                    Some(sift_abi::engine::JOB_PROMOTE)
                } else if pg::mops_merge_step(&idx)? != 0 {
                    Some(sift_abi::engine::JOB_MERGE)
                } else {
                    None
                };
                if let Some(job) = job {
                    pg::worker_ok(&idx, job.into(), began)?;
                    ws.res = 1;
                } else {
                    let mut got = false;
                    host_result!(sift_cpg_maint_lock(&idx, false, &mut got))?;
                    if got {
                        host_result!(sift_cpg_maint_unlock(&idx))?;
                        if ws.last && ws.worked {
                            pg::run(|eb| pg::raw::mops_cut_free_end(idx.as_ptr(), eb))?;
                        }
                    } else {
                        ws.res = 3;
                    }
                }
            }
        }
        pg::commit_transaction_command()
    }
}
