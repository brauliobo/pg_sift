use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftMemTrackerC};
use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_maint_lock, sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mem_budget,
};
use crate::common::host_out;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{pg_mem_assert_within, pg_mem_init_sub};
use crate::maint::maintenance_dispatch::{aborted, committed};
use crate::maint::maintenance_hooks::{DvSettleC, dv_settle_begin_rs, dv_settle_end_rs};
use crate::maint::merge::dispatch::segment_context;
use crate::seg::SiftColSegmentC;
use crate::seg::core_exports::column_directory;
use crate::seg::maint_exports::clear_keys;
use crate::seg::segment::Segment;
use crate::store::ops::Directory;
use crate::table::col::gorder::StringInfoDataC;
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::iter::{TombEach, TombWalk};
use crate::track::SiftTombC;
use crate::wbuf::lookup::sift_rs_cwbuf_bulkdelete;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f1_col::fold_marks::{FoldHost, LogMark, LogMarks, MarkSource};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::externs::BufFileClose;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::guard;
use sift_pg_base::pg::server::BufFileCreateTemp;
use sift_pg_base::pg::server::BufFileReadExact;
use sift_pg_base::pg::server::BufFileSeek;
use sift_pg_base::pg::server::RelationGetNumberOfBlocksInFork;
use sift_pg_base::pg::server::table_open;
const B2_SEG_TOMB: u8 = 4;
/// The keys that a pass over the segments takes out, as its callbacks get them.
pub(crate) struct DeadKeys<'a> {
    keys: &'a [u64],
}
/// Folds the marks of the log of an index into its segments. It holds the maintenance lock.
pub(super) struct Fold<'a> {
    walk: Option<TombWalk<'a>>,
    cxt: PgMemCtx<'a>,
    index: &'a HostRel,
    heap: ptr::NonNull<HostRel>,
    log: ptr::NonNull<sift_abi::HostF1Log>,
    /// The keys of a batch, in `cxt`, which the budget counts.
    keys: ptr::NonNull<[u64]>,
    spill: Option<ptr::NonNull<sift_abi::HostBufFile>>,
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
        log: ptr::NonNull<sift_abi::HostF1Log>,
        foldable: u64,
        foldable_dv: u64,
        rows: u64,
        paid: u64,
    },
}
pub(crate) use crate::common::xid_precedes;
pub(crate) fn fold_dead_cb_rs(tid: &CItemPointerData, dead: &DeadKeys<'_>) -> bool {
    let dead = dead.keys;
    dead.binary_search(&crate::common::tid_to_key(tid)).is_ok()
}
fn oldest_visible_xid() -> Result<u32, SiftError> {
    Ok(unsafe { pg::get_oldest_non_removable_transaction_id() }? as u32)
}
/// The marks of a log that has row vectors, or none.
pub(super) fn dv_marks(log: &sift_abi::HostF1Log) -> Result<Option<LogMarks<TombEach<'_>>>, SiftError> {
    let mut ch = crate::track::SiftTombChanC::default();
    unsafe {
        if pg::dvecs(log.as_ptr(), (&raw mut ch).cast()).0 == 0 || pg::recovery_in_progress() != 0 {
            return Ok(None);
        }
        // SAFETY: the fold changes the log only after it has read the marks.
        Ok(Some(LogMarks::new(TombEach::new(log.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>().as_ref())?)))
    }
}
impl<'a> Fold<'a> {
    /// A fold of `index` with the oldest transaction that may still see a row and the most keys of a batch. None when there is nothing to fold or another session maintains the index.
    pub(super) fn begin(relation: &'a HostRel) -> Result<Option<(Box<Self>, u32, u32)>, SiftError> {
        let index = relation.as_ptr();
        unsafe {
            if pg::recovery_in_progress() != 0 || !host_out(false, |o, eb| sift_cpg_maint_lock(&*index, false, o, eb))?
            {
                return Ok(None);
            }
            let log = match crate::root::tomblog::col_log_impl(relation, true) {
                Ok(lc) => lc,
                Err(e) => {
                    let un = host_result!(sift_cpg_maint_unlock(&*index));
                    return Err::<Option<(Box<Self>, u32, u32)>, _>(e).and(un.map(|()| None));
                }
            };
            let Some(log) = log else {
                host_result!(sift_cpg_maint_unlock(&*index))?;
                return Ok(None);
            };
            let cur = sift_cpg_mcxt_current();
            let cxt = host_out(ptr::null_mut(), |o, eb| {
                sift_cpg_mcxt_create(cur.as_ref(), c"sift fold keys".as_ptr(), false, o, eb)
            })?;
            sift_pg_base::pg::pg_try_call(|| {
                crate::tomb::entry::sift_tomb_sync_all(relation, &mut *log.as_ptr().cast())
            })?;
            let horizon = oldest_visible_xid()?;
            let budget = sift_cpg_mem_budget(2, 1, 1);
            let most = ((budget as u64 / 2 / 8).min(i32::MAX as u64)) as u32;
            let space = most.min(1024);
            let mut eb = SiftErrBuf::default();
            let keys = sift_pg_agg_exec::sift_host_alloc_huge(cxt, space as usize * 8, 8, true, &mut eb);
            if keys.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            let heap = guard(|| table_open((*index).indexed_table().unwrap_or_default(), ACCESS_SHARE_LOCK))?;
            let nblocks = guard(|| RelationGetNumberOfBlocksInFork(heap, 0))?;
            let mut fold = Box::new(Self {
                walk: None,
                cxt: PgMemCtx::from_owned(cxt).ok_or_else(|| SiftError::invariant("missing fold context"))?,
                index: relation,
                heap: ptr::NonNull::new_unchecked(heap),
                log: ptr::NonNull::from(log),
                keys: ptr::NonNull::slice_from_raw_parts(ptr::NonNull::new_unchecked(keys.cast()), space as usize),
                spill: None,
                nblocks,
                buf: 0,
                stats: [0; 8],
                removed: 0,
                budget: SiftMemTrackerC::default(),
            });
            pg_mem_init_sub(&mut fold.budget, c"col_fold_keys", sift_pg_base::pg::context(cxt), budget)?;
            fold.walk = Some(TombWalk::new(Some(&mut *log.as_ptr().cast::<CSiftTombLog>()))?);
            Ok(Some((fold, horizon, most)))
        }
    }
    /// Ends the reading of marks. `newest` is the newest transaction whose rows go, 0 for none.
    pub(super) fn end_walk(&mut self, newest: u32) -> Result<(), SiftError> {
        self.walk = None;
        unsafe {
            if self.buf != 0 {
                let _ = pg::maint_release_buffer(self.buf);
                self.buf = 0;
            }
            table_close(self.heap.as_ptr(), ACCESS_SHARE_LOCK);
            if newest != 0 {
                pg::wal_snapshot_conflict(self.index.as_ptr().cast(), u64::from(newest))?;
            }
        }
        Ok(())
    }
    /// Takes the first `n` keys of the batch out of all segments.
    pub(super) fn clear(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe {
            pg_mem_assert_within(&mut self.budget)?;
            let dir = Directory::read(&*self.index)?;
            let segments = dir.columns();
            let order =
                crate::table::col::live::dir_clear_order_rs(opt_slice(segments.as_ptr().cast(), segments.len()));
            let mut scx = segment_context()?;
            let mut dead = DeadKeys { keys: &self.keys.as_ref()[..n as usize] };
            for at in order {
                self.clear_segment(&segments[at as usize], &mut dead, &mut scx)?;
                let _ = pg::clear_point();
            }
            self.clear_tombs(segments, Some(&mut dead))
        }
    }
    fn clear_segment(
        &mut self,
        e: &SiftSegEntry,
        dead: &mut DeadKeys<'_>,
        scx: &mut PgMemCtx<'_>,
    ) -> Result<(), SiftError> {
        let cx = scx.mcxt().as_ptr();
        unsafe {
            if e.kind == SIFT_SEG_IMMUTABLE {
                self.removed +=
                    crate::seg::core::with_segment(&*self.index, e, &*cx, |seg| clear_keys(seg, dead.keys))? as u64;
                scx.reset()?;
            } else if !pg::test_mutant() {
                let is_dead = crate::leaf::maintenance_callbacks::sift_rs_b2_fold_dead_cb;
                let (entry, stats) =
                    (ptr::from_ref(e).cast(), self.stats.as_mut_ptr().cast::<sift_abi::handles::SiftAggScanStats>());
                let arg = ptr::from_mut(dead).cast();
                sift_rs_cwbuf_bulkdelete(
                    &*self.index,
                    &*entry,
                    crate::bm25::bm25::DeadRows(is_dead, arg),
                    stats.as_ref(),
                )?;
            }
        }
        Ok(())
    }
    /// Takes the keys of `dead`, or with none the settled marks, out of the tombstone segments.
    fn clear_tombs(&mut self, segments: &[SiftSegEntry], mut dead: Option<&mut DeadKeys<'_>>) -> Result<(), SiftError> {
        let dead_p = dead.as_deref_mut().map_or(ptr::null_mut(), |d| ptr::from_mut(d).cast());
        for e in segments.iter().filter(|e| e.kind == B2_SEG_TOMB) {
            let entry = ptr::from_ref(e).cast::<sift_abi::handles::SiftSegEntry>().cast_mut();
            let stats = self.stats.as_mut_ptr().cast();
            unsafe { pg::maint_bulkdelete_tomb(self.index.as_ptr().cast(), entry, dead_p, stats) }?;
        }
        Ok(())
    }
    /// The number of rows that the fold took out. `cleared` says that `clear` ran.
    pub(super) fn end(mut self: Box<Self>, cleared: bool) -> Result<u64, SiftError> {
        let index = self.index.as_ptr();
        unsafe {
            let mut ch = crate::track::SiftTombChanC::default();
            if !cleared && pg::dvecs(self.log.as_ptr(), (&raw mut ch).cast()).0 > 0 {
                let dir = Directory::read(&*index)?;
                self.clear_tombs(dir.columns(), None)?;
            }
            let total = self.removed + (f64::from_bits(self.stats[2]) as u64);
            if total > 0 {
                pg::run(|eb| {
                    pg::raw::directory_change(index.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, false, eb)
                })?;
            }
            if let Some(spill) = self.spill.take() {
                guard(|| BufFileClose(spill.as_ptr().cast()))?;
            }
            host_result!(sift_cpg_maint_unlock(&*index))?;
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
            let (st, c) = pg::raw::buffer_get_block_number(self.buf, block, offset, self.heap.as_ptr().cast(), eb);
            self.buf = c.1;
            (st, c)
        })?;
        Ok(c.0 != 0)
    }
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        Ok(committed(xid))
    }
    fn keys(&mut self) -> &mut [u64] {
        unsafe { self.keys.as_mut() }
    }
    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::default();
        unsafe {
            let keys = sift_pg_agg_exec::sift_host_realloc_huge(self.keys.cast().as_ptr(), space as usize * 8, &mut eb);
            if keys.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            keys.cast::<u64>().add(self.keys.len()).write_bytes(0, space as usize - self.keys.len());
            self.keys = ptr::NonNull::slice_from_raw_parts(ptr::NonNull::new_unchecked(keys.cast()), space as usize);
        }
        Ok(())
    }
    fn spill(&mut self, n: u32) -> Result<(), SiftError> {
        unsafe {
            if self.spill.is_none() {
                let _in_cx = sift_pg_base::pg::PgMcxtGuard::switch(self.cxt.mcxt().as_ptr());
                self.spill = ptr::NonNull::new(guard(|| BufFileCreateTemp(false))?.cast());
            }
            let spill = self.spill.ok_or_else(|| SiftError::invariant("missing fold spill"))?;
            sift_pg_base::c::buffile_write_bytes(
                spill.cast(),
                sift_pg_base::guard::opt_slice(self.keys.cast().as_ptr(), n as usize * 8),
            )
        }
    }
    fn rewind_spill(&mut self) -> Result<(), SiftError> {
        let mut rc = 0;
        let spill = self.spill.ok_or_else(|| SiftError::invariant("missing fold spill"))?;
        Ok(unsafe { guard(|| rc = BufFileSeek(spill.as_ptr().cast(), 0, 0, 0)) }?)
    }
    fn unspill(&mut self, n: u32) -> Result<(), SiftError> {
        if n == 0 {
            return self.rewind_spill();
        }
        let spill = self.spill.ok_or_else(|| SiftError::invariant("missing fold spill"))?;
        Ok(unsafe { guard(|| BufFileReadExact(spill.as_ptr().cast(), self.keys.cast().as_ptr(), n as usize * 8)) }?)
    }
}
pub(super) fn fold_due_probe(relation: &HostRel) -> Result<FoldDue, SiftError> {
    let index = relation.as_ptr();
    unsafe {
        let log = crate::root::tomblog::col_log_impl(relation, true)?;
        let Some(log) = log else {
            return Ok(FoldDue::No);
        };
        let mut ch = crate::track::SiftTombChanC::default();
        let q = pg::dvecs(log.as_ptr(), (&raw mut ch).cast());
        if q.5 {
            return Ok(FoldDue::Yes);
        }
        let mut snap = column_directory(relation, false, false)?;
        let segments = snap.columns();
        let rows = segments.iter().filter(|e| e.kind == SIFT_SEG_IMMUTABLE).map(|e| e.ndocs).sum();
        let paid = pg::col_marks_paid(index.cast(), core::ptr::from_mut(snap.header_mut()).cast(), q.2);

        Ok(FoldDue::Maybe { log: ptr::NonNull::from(log), foldable: q.3, foldable_dv: q.4, rows, paid: paid? })
    }
}
pub(super) fn due_marks(log: &sift_abi::HostF1Log) -> Result<(LogMarks<TombEach<'_>>, u32), SiftError> {
    let horizon = oldest_visible_xid()?;
    Ok((
        LogMarks::new(unsafe { TombEach::new(log.as_ptr().cast::<crate::tomb::abi::CSiftTombLog>().as_ref()) }?),
        horizon,
    ))
}
pub extern "C" fn sift_col_dv_settle_begin<'a>(index: &'a HostRel) -> *mut DvSettleC<'a> {
    crate::common::rel_result_out(Some(index), ptr::null_mut(), |out| {
        *out = Box::into_raw(dv_settle_begin_rs(index)?);
        Ok(())
    })
}
pub extern "C" fn sift_col_dv_settle_end(st: Option<sift_pg_base::pg::borrow::PgRef<'_, DvSettleC<'_>>>) {
    unsafe {
        let Some(state) =
            sift_pg_base::guard::take_raw_box(st.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr))
        else {
            return;
        };
        pg_result(state.rs.segments.index.as_ptr(), || dv_settle_end_rs(state));
    }
}
fn decode_dv<'a, 'b>(
    settle: &'a mut DvSettleC<'b>,
    slots: &[crate::tomb::tomb::CSiftTomb],
) -> (&'b sift_abi::HostRel, &'a mut crate::maint::dv_net_orch::DvSettleRs<'b>, &'a crate::dml::tomb_dv::CSiftDvRec) {
    let index = settle.rs.segments.index;
    settle.decode(slots);
    let (segments, rec) = settle.parts();
    (index, segments, rec)
}
pub extern "C" fn sift_col_dv_settled(
    st: &mut DvSettleC<'_>,
    slots: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftTombC>>,
    n: u32,
) -> bool {
    let slots_ptr = slots.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast();
    let (index, segments, rec) = decode_dv(st, unsafe { opt_slice(slots_ptr, n as usize) });
    aborted(rec.xid)
        || !crate::common::rel_result_out(Some(index), false, |live| {
            *live = segments.any_live(rec)?;
            Ok(())
        })
}
pub extern "C" fn sift_col_dv_record_keys(
    st: &mut DvSettleC<'_>,
    slots: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftTombC>>,
    n: u32,
    keys: &mut *mut u64,
) -> u32 {
    let slots_ptr = slots.map_or(ptr::null_mut(), sift_pg_base::pg::borrow::PgRef::as_ptr).cast();
    unsafe {
        let (index, segments, rec) = decode_dv(st, opt_slice(slots_ptr, n as usize));
        let count = rec.desc.count as usize;
        sift_pg_base::pg::frame::pg_result_out(index.as_ptr(), 0u32, |written| {
            *keys = crate::common::pg_alloc_aligned(None, count.max(1) * 8, 8, true)?.as_mut_ptr().cast();
            *written = segments.keys(rec, opt_slice_mut(*keys, count))? as u32;
            Ok(())
        })
    }
}
pub extern "C" fn sift_col_net_write(
    wt: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    seg: &SiftColSegmentC,
    entry: &SiftSegEntry,
    net: &mut StringInfoDataC,
    nextents: &mut c_int,
) -> u64 {
    crate::common::global_result_out(0u64, |out| {
        let wt = wt.ok_or_else(|| SiftError::invariant("missing write transaction"))?;
        *out = crate::maint::maintenance_hooks::col_net_write_rs(
            wt,
            unsafe { Segment::from_ref(seg) },
            entry,
            net,
            nextents,
        )?;
        Ok(())
    })
}
