use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftMemTrackerC};
use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_buffile_close, sift_cpg_buffile_create, sift_cpg_buffile_read_exact, sift_cpg_buffile_seek,
    sift_cpg_dir_free, sift_cpg_dir_read, sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_create,
    sift_cpg_mcxt_current, sift_cpg_mem_budget, sift_cpg_rel_indrelid, sift_cpg_rel_nblocks, sift_cpg_table_close,
    sift_cpg_table_open, sift_host_buffile_write,
};
use crate::common::host_out;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub};
use crate::maint::maintenance_dispatch::{aborted, committed};
use crate::maint::maintenance_hooks::{DvSettleC, dv_settle_begin_rs, dv_settle_end_rs};
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::{sift_rs_col_dir_read, sift_rs_cseg_close, sift_rs_cseg_open};
use crate::seg::maint_exports::clear_keys;
use crate::seg::segment::Segment;
use crate::table::col::gorder::StringInfoDataC;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::{TombEach, TombWalk};
use crate::track::SiftTombC;
use crate::wbuf::lookup::sift_rs_cwbuf_bulkdelete;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::{FoldHost, LogMark, LogMarks, MarkSource};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
const B2_SEG_TOMB: u8 = 4;
/// The keys that a pass over the segments takes out, as its callbacks get them.
pub(crate) struct DeadKeys {
    keys: *const u64,
    n: usize,
}
/// Folds the marks of the log of an index into its segments. It holds the maintenance lock.
pub(super) struct Fold<'a> {
    walk: Option<TombWalk<'a>>,
    cxt: *mut HostMemCtx,
    index: *mut HostRel,
    heap: *mut HostRel,
    log: *mut sift_abi::HostF1Log,
    /// The keys of a batch, in `cxt`, which the budget counts.
    keys: *mut u64,
    space: u32,
    spill: *mut c_void,
    nblocks: u32,
    buf: i64,
    stats: [u64; 8], // IndexBulkDeleteResult
    removed: u64,
    budget: SiftMemTrackerC,
}
/// What the log says about a fold before its marks are read.
pub(super) enum FoldDue {
    No,
    Yes,
    /// The marks counted so far, the rows of the index and the work that already went into reading marks.
    Maybe {
        log: *mut sift_abi::HostF1Log,
        foldable: u64,
        foldable_dv: u64,
        rows: u64,
        paid: u64,
    },
}
pub(crate) use crate::common::xid_precedes;
/// # Safety
/// `arg` is the argument that a pass of `Fold` gives to its callbacks.
pub(crate) unsafe fn fold_dead_cb_rs(tid: &CItemPointerData, dead: &DeadKeys) -> bool {
    let dead = unsafe { opt_slice(dead.keys, dead.n) };
    dead.binary_search(&crate::common::tid_to_key(tid)).is_ok()
}
fn oldest_visible_xid() -> Result<u32, SiftError> {
    Ok(pg::run(|eb| unsafe { pg::raw::get_oldest_non_removable_transaction_id(eb) })? as u32)
}
/// The marks of a log that has row vectors, or none.
///
/// # Safety
/// `log` is the live log of an open index.
pub(super) unsafe fn dv_marks(log: &sift_abi::HostF1Log) -> Result<Option<LogMarks<TombEach<'_>>>, SiftError> {
    let mut ch = crate::track::SiftTombChanC::default();
    if unsafe { pg::dvecs(log.as_ptr(), (&raw mut ch).cast()).0 == 0 || pg::recovery_in_progress() != 0 } {
        return Ok(None);
    }
    // SAFETY: the fold changes the log only after it has read the marks.
    Ok(Some(LogMarks::new(unsafe { TombEach::new(log.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>().as_ref()) }?)))
}
impl<'a> Fold<'a> {
    /// A fold of `index` with the oldest transaction that may still see a row and the most keys of a batch. None when there is nothing to fold or another session maintains the index.
    ///
    /// # Safety
    /// `index` is an open Format 1 index.
    pub(super) unsafe fn begin(relation: &'a HostRel) -> Result<Option<(Box<Self>, u32, u32)>, SiftError> {
        let index = relation.as_ptr();
        unsafe {
            if pg::recovery_in_progress() != 0 || !host_out(false, |o, eb| sift_cpg_maint_lock(index, false, o, eb))? {
                return Ok(None);
            }
            let log = match crate::root::tomblog::col_log_impl(relation, true) {
                Ok(lc) => lc.cast::<sift_abi::HostF1Log>(),
                Err(e) => {
                    let _ = host_result!(sift_cpg_maint_unlock(index));
                    return Err(e);
                }
            };
            if log.is_null() {
                host_result!(sift_cpg_maint_unlock(index))?;
                return Ok(None);
            }
            let cur = sift_cpg_mcxt_current();
            let cxt =
                host_out(ptr::null_mut(), |o, eb| sift_cpg_mcxt_create(cur, c"sift fold keys".as_ptr(), false, o, eb))?;
            pg::run(|eb| pg::raw::tomb_sync_all(index.cast(), log, eb))?;
            let horizon = oldest_visible_xid()?;
            let budget = sift_cpg_mem_budget(2, 1, 1);
            let most = ((budget as u64 / 2 / 8).min(i32::MAX as u64)) as u32;
            let space = most.min(1024);
            let mut eb = SiftErrBuf::default();
            let keys = sift_pg_agg_exec::sift_host_alloc_huge(cxt, space as usize * 8, 8, false, &mut eb);
            if keys.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let heap = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_table_open(sift_cpg_rel_indrelid(index), ACCESS_SHARE_LOCK, o, eb)
            })?;
            let nblocks = host_out(0u32, |o, eb| sift_cpg_rel_nblocks(heap, o, eb))?;
            let mut fold = Box::new(Self {
                walk: None,
                cxt,
                index,
                heap,
                log,
                keys: keys.cast(),
                space,
                spill: ptr::null_mut(),
                nblocks,
                buf: 0,
                stats: [0; 8],
                removed: 0,
                budget: SiftMemTrackerC::default(),
            });
            host_result!(sift_r3_mem_init_sub(
                &raw mut fold.budget,
                c"col_fold_keys".as_ptr(),
                sift_pg_base::pg::context(cxt),
                budget
            ))?;
            fold.walk = Some(TombWalk::new(log.cast::<CSiftTombLog>().as_mut())?);
            Ok(Some((fold, horizon, most)))
        }
    }
    /// Ends the reading of marks. `newest` is the newest transaction whose rows go, 0 for none.
    pub(super) fn end_walk(&mut self, newest: u32) -> Result<(), SiftError> {
        self.walk = None;
        unsafe {
            if self.buf != 0 {
                let _ = pg::run(|eb| pg::raw::maint_release_buffer(self.buf, eb));
                self.buf = 0;
            }
            sift_cpg_table_close(self.heap, ACCESS_SHARE_LOCK);
            if newest != 0 {
                pg::run(|eb| pg::raw::wal_snapshot_conflict(self.index.cast(), u64::from(newest), eb))?;
            }
        }
        Ok(())
    }
    /// Takes the first `n` keys of the batch out of all segments.
    pub(super) fn clear(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe {
            host_result!(sift_r3_mem_assert_within(&mut self.budget))?;
            let CpgDirRead { snap, segs, nsegs, .. } = cpg_dir_read(&*self.index)?;
            let mut order = vec![0; nsegs.max(1) as usize];
            let listed = crate::table::col::live::sift_rs_dir_clear_order(segs.cast(), nsegs, order.as_mut_ptr());
            order.truncate(listed.max(0) as usize);
            let scx = match pg::run(|eb| pg::raw::maint_segment_cx(eb)) {
                Ok(cxc) => cxc as *mut HostMemCtx,
                Err(e) => {
                    sift_cpg_dir_free(snap);
                    return Err(e);
                }
            };
            let segments = opt_slice(segs, nsegs.max(0) as usize);
            let mut dead = DeadKeys { keys: self.keys, n: n as usize };
            let cleared = (|| {
                for &at in &order {
                    self.clear_segment(&segments[at as usize], &mut dead, &*scx)?;
                    let _ = pg::run(|eb| pg::raw::clear_point(eb));
                }
                self.clear_tombs(segments, Some(&mut dead))
            })();
            let _ = host_mcxt_delete(scx);
            sift_cpg_dir_free(snap);
            cleared
        }
    }
    fn clear_segment(&mut self, e: &SiftSegEntry, dead: &mut DeadKeys, scx: &HostMemCtx) -> Result<(), SiftError> {
        let scx = scx.as_ptr();
        let mut removed = 0i64;
        unsafe {
            if e.kind == SIFT_SEG_IMMUTABLE {
                let seg = host_out(ptr::null_mut(), |o, eb| sift_rs_cseg_open(self.index, e, scx, o, eb))?;
                let cleared = clear_keys(Segment::from_raw(seg), opt_slice(dead.keys, dead.n as usize));
                let _ = host_result!(sift_rs_cseg_close(seg));
                self.removed += cleared? as u64;
                let _ = host_mcxt_reset(scx);
            } else if !pg::test_mutant() {
                let is_dead = crate::leaf::maintenance_callbacks::sift_rs_b2_fold_dead_cb;
                let (entry, stats) = (ptr::from_ref(e).cast(), self.stats.as_mut_ptr().cast());
                let arg = ptr::from_mut(dead).cast();
                host_result!(sift_rs_cwbuf_bulkdelete(self.index, entry, is_dead, arg, stats, &mut removed))?;
            }
        }
        Ok(())
    }
    /// Takes the keys of `dead`, or with none the settled marks, out of the tombstone segments.
    fn clear_tombs(&mut self, segments: &[SiftSegEntry], mut dead: Option<&mut DeadKeys>) -> Result<(), SiftError> {
        let dead_p = dead.as_deref_mut().map_or(ptr::null_mut(), |d| ptr::from_mut(d).cast());
        for e in segments.iter().filter(|e| e.kind == B2_SEG_TOMB) {
            let entry = ptr::from_ref(e).cast::<sift_abi::handles::SiftSegEntry>().cast_mut();
            let stats = self.stats.as_mut_ptr().cast();
            pg::run(|eb| unsafe { pg::raw::maint_bulkdelete_tomb(self.index.cast(), entry, dead_p, stats, eb) })?;
        }
        Ok(())
    }
    /// The number of rows that the fold took out. `cleared` says that `clear` ran.
    pub(super) fn end(mut self: Box<Self>, cleared: bool) -> Result<u64, SiftError> {
        let index = self.index;
        unsafe {
            let mut ch = crate::track::SiftTombChanC::default();
            if !cleared && pg::dvecs(self.log, (&raw mut ch).cast()).0 > 0 {
                let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                    (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
                host_result!(sift_cpg_dir_read(index, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta))?;
                let settled = self.clear_tombs(opt_slice(segs, nsegs.max(0) as usize), None);
                sift_cpg_dir_free(snap);
                settled?;
            }
            let total = self.removed + (f64::from_bits(self.stats[2]) as u64);
            if total > 0 {
                pg::run(|eb| {
                    pg::raw::directory_change(index.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, false, eb)
                })?;
            }
            if !self.spill.is_null() {
                host_result!(sift_cpg_buffile_close(self.spill.cast()))?;
            }
            host_mcxt_delete(self.cxt)?;
            host_result!(sift_cpg_maint_unlock(index))?;
            Ok(total)
        }
    }
}
impl MarkSource for Fold<'_> {
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError> {
        let Some(walk) = &mut self.walk else { return Ok(0) };
        for (n, slot) in out.iter_mut().enumerate() {
            let Some(t) = walk.next_entry()? else { return Ok(n) };
            *slot = LogMark { key: t.key, xid: t.xid, rows: 0, kind: t.kind };
        }
        Ok(out.len())
    }
}
impl FoldHost for Fold<'_> {
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError> {
        let (block, offset) = (key >> 16, key & 0xFFFF);
        if block >= u64::from(self.nblocks) {
            return Ok(true);
        }
        let c = pg::run(|eb| unsafe {
            let (st, c) = pg::raw::buffer_get_block_number(self.buf, block, offset, self.heap.cast(), eb);
            self.buf = c.1;
            (st, c)
        })?;
        Ok(c.0 != 0)
    }
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        Ok(committed(xid))
    }
    fn keys(&mut self) -> &mut [u64] {
        unsafe { opt_slice_mut(self.keys, self.space as usize) }
    }
    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        let keys = unsafe { sift_pg_agg_exec::sift_host_realloc_huge(self.keys.cast(), space as usize * 8, &mut eb) };
        if keys.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        (self.keys, self.space) = (keys.cast(), space);
        Ok(())
    }
    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe {
            if self.spill.is_null() {
                let _in_cx = sift_pg_base::pg::PgMcxtGuard::switch(self.cxt);
                host_result!(sift_cpg_buffile_create(false, (&raw mut self.spill).cast()))?;
            }
            host_result!(sift_host_buffile_write(self.spill.cast(), self.keys.cast(), n as usize * 8))
        }
    }
    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        let mut rc = 0;
        unsafe { host_result!(sift_cpg_buffile_seek(self.spill.cast(), 0, 0, 0, &mut rc)) }
    }
    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        if n == 0 {
            return self.rewind_spill();
        }
        unsafe { host_result!(sift_cpg_buffile_read_exact(self.spill.cast(), self.keys.cast(), n as usize * 8)) }
    }
}
/// # Safety
/// `index` is an open Format 1 index.
pub(super) unsafe fn fold_due_probe(relation: &HostRel) -> Result<FoldDue, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let log = crate::root::tomblog::col_log_impl(relation, true)?.cast::<sift_abi::HostF1Log>();
        if log.is_null() {
            return Ok(FoldDue::No);
        }
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log, (&raw mut ch).cast());
        if q.5 {
            return Ok(FoldDue::Yes);
        }
        let snap = host_out(ptr::null_mut(), |o, eb| sift_rs_col_dir_read(&*index, 0, false, ptr::null(), o, eb))?;
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        let segments = opt_slice(segs, nsegs.max(0) as usize);
        let rows = segments.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| e.ndocs).sum();
        let paid = pg::run(|eb| pg::raw::col_marks_paid(index.cast(), snap.cast(), q.2, eb));
        sift_cpg_dir_free(snap.cast());
        Ok(FoldDue::Maybe { log, foldable: q.3, foldable_dv: q.4, rows, paid: paid? })
    }
}
/// # Safety
/// `log` is the live log of an open index.
pub(super) unsafe fn due_marks(log: &sift_abi::HostF1Log) -> Result<(LogMarks<TombEach<'_>>, u32), SiftError> {
    let horizon = oldest_visible_xid()?;
    Ok((
        LogMarks::new(unsafe { TombEach::new(log.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>().as_ref()) }?),
        horizon,
    ))
}
pub unsafe extern "C" fn sift_col_dv_settle_begin(index: *mut HostRel) -> *mut DvSettleC {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, ptr::null_mut(), |out| {
            *out = dv_settle_begin_rs(&*index)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_dv_settle_end(st: *mut DvSettleC) {
    unsafe {
        let idx = (&*st).index;
        pg_result(idx, || dv_settle_end_rs(&*st));
    }
}
pub unsafe extern "C" fn sift_col_dv_settled(st: *mut DvSettleC, slots: *const SiftTombC, n: u32) -> bool {
    let (settle, slots) = unsafe { (&mut *st, opt_slice(slots.cast(), n as usize)) };
    let index = settle.index;
    settle.decode(slots);
    let (segments, rec) = settle.parts();
    aborted(rec.xid)
        || !unsafe {
            sift_pg_base::pg::frame::pg_result_out(index, false, |live| {
                *live = segments.any_live(rec)?;
                Ok(())
            })
        }
}
pub unsafe extern "C" fn sift_col_dv_record_keys(
    st: *mut DvSettleC,
    slots: *const SiftTombC,
    n: u32,
    keys: *mut *mut u64,
) -> u32 {
    let (settle, slots) = unsafe { (&mut *st, opt_slice(slots.cast(), n as usize)) };
    let index = settle.index;
    settle.decode(slots);
    let (segments, rec) = settle.parts();
    let count = rec.desc.count as usize;
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(index, 0u32, |written| {
            *keys = crate::common::pg_alloc_aligned(ptr::null_mut(), count.max(1) * 8, 8, true)?.cast();
            *written = segments.keys(rec, opt_slice_mut(*keys, count))? as u32;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_col_net_write(
    wt: *mut c_void,
    seg: *mut SiftColSegmentC,
    entry: *const SiftSegEntry,
    net: *mut StringInfoDataC,
    nextents: *mut c_int,
) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |out| {
            let wt = sift_pg_base::pg::borrow::PgRef::from_raw(wt)
                .ok_or_else(|| SiftError::invariant("missing write transaction"))?;
            *out = crate::maint::maintenance_hooks::col_net_write_rs(
                wt,
                Segment::from_raw(seg),
                &*entry,
                &mut *net,
                &mut *nextents,
            )?;
            Ok(())
        })
    }
}
