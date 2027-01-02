//! L0 WAL append, heap-reference cursor, and testing shard-wait/exit leaves
//! ported from `postgres/buf/wal/journal.c`.

use super::xlog::{page_set_lsn, rel_needs_wal};
use crate::f2::storage::l0::uniq::CItemPointerData;
use crate::storage::build::bl::sift_rs_l0_apply_page;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, run_ffi};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::externs::table_close;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg;

const BL_RMGR_ID: u8 = 142;
const BL_XLOG_L0_APPEND: u8 = 0x50;
const INDEX_MAX_KEYS: usize = 32;
const HEAP_XMIN_COMMITTED: u16 = 0x0100;
const HEAP_XMIN_INVALID: u16 = 0x0200;
const HEAP_XMIN_FROZEN: u16 = HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID;

#[repr(C)]
pub(crate) struct BlHrefCur {
    heap: pg::Relation,
    snap: pg::Snapshot,
    nonvac: pg::SnapshotData,
    fetch: *mut pg::IndexFetchTableData,
    slot: *mut pg::TupleTableSlot,
    iinfo: *mut pg::IndexInfo,
    estate: *mut pg::EState,
    values: *mut pg::Datum,
    isnull: *mut bool,
    is_heap: bool,
    pruned: bool,
    want_att: [bool; INDEX_MAX_KEYS],
    blks: *mut pg::BlockNumber,
    nblks: u32,
    bpos: u32,
    stream: *mut pg::ReadStream,
    held: pg::Buffer,
    htup: pg::HeapTupleData,
}

#[inline]
fn row_xmin_invalid(row: &pg::HeapTupleHeaderData) -> bool {
    (row.t_infomask & HEAP_XMIN_FROZEN) == HEAP_XMIN_INVALID
}

#[inline]
fn row_xmin_frozen(row: &pg::HeapTupleHeaderData) -> bool {
    (row.t_infomask & HEAP_XMIN_FROZEN) == HEAP_XMIN_FROZEN
}

#[inline]
fn row_raw_xmin(row: &pg::HeapTupleHeaderData) -> u32 {
    // SAFETY: callers only inspect live heap tuple headers.
    unsafe { row.t_choice.t_heap.t_xmin }
}

#[inline]
fn row_cmin(row: &pg::HeapTupleHeaderData) -> u32 {
    // SAFETY: callers only read `t_cid` for a current-transaction heap tuple.
    unsafe { row.t_choice.t_heap.t_field3.t_cid }
}

#[inline]
fn row_xmin(row: &pg::HeapTupleHeaderData) -> u32 {
    if row_xmin_frozen(row) { 2 } else { row_raw_xmin(row) }
}

#[inline]
fn row_info(row: &pg::HeapTupleHeaderData, frozen: &mut bool, cmin: &mut u32) {
    *frozen = row_xmin_frozen(row);
    *cmin = if pg::TransactionIdIsCurrentTransactionId(row_raw_xmin(row)) { row_cmin(row) } else { 0 };
}

unsafe extern "C-unwind" fn bl_next_blk(
    _s: *mut pg::ReadStream,
    arg: *mut c_void,
    _pb: *mut c_void,
) -> pg::BlockNumber {
    // SAFETY: `arg` points to the live `BlHrefCur` passed to `read_stream_begin_relation`.
    let c = unsafe { &mut *arg.cast::<BlHrefCur>() };
    let Some(&b) = unsafe { opt_slice(c.blks, c.nblks as usize) }.get(c.bpos as usize) else {
        return pg::InvalidBlockNumber;
    };
    c.bpos += 1;
    b
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_l0_log_append(
    rel: *mut HostRel,
    buf: c_int,
    rec: *const c_void,
    rec_len: u32,
    is_new: bool,
    batch: *const c_char,
    batch_len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let page_ptr = pg::BufferGetPage(buf);
                let page = &mut *page_ptr.cast::<[u8; BLCKSZ]>();
                pg::CritSectionCount = pg::CritSectionCount.wrapping_add(1);
                sift_rs_l0_apply_page(page_ptr, rec, batch);
                pg::MarkBufferDirty(buf);
                if rel_needs_wal(&*rel) {
                    pg::XLogBeginInsert();
                    pg::XLogRegisterData(rec.cast_mut() as _, rec_len);
                    pg::XLogRegisterBuffer(0, buf, if is_new { 0x06 } else { 0x08 });
                    pg::XLogRegisterBufData(0, batch.cast_mut() as _, batch_len);
                    page_set_lsn(page, pg::XLogInsert(BL_RMGR_ID, BL_XLOG_L0_APPEND));
                }
                pg::CritSectionCount = pg::CritSectionCount.wrapping_sub(1);
            })?;
            Ok(())
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_href_open(
    index: *mut HostRel,
    snap: *mut HostSnap,
    any: bool,
    want_att: *const bool,
    blks: *mut u32,
    nblks: u32,
    values: &mut *mut pg::Datum,
    isnull: &mut *mut bool,
    out: &mut *mut BlHrefCur,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let cur = guard(|| {
                let c = pg::palloc0(size_of::<BlHrefCur>()).cast::<BlHrefCur>();
                let idx = index.cast::<pg::RelationData>();
                let ind = &*(*idx).rd_index;
                let natts = ind.indnatts as usize;
                (*c).heap = pg::table_open(ind.indrelid, ACCESS_SHARE_LOCK);
                (*c).iinfo = pg::BuildIndexInfo(idx);
                (*c).estate = pg::CreateExecutorState();
                (*c).values = pg::palloc(natts * size_of::<pg::Datum>()).cast();
                (*c).isnull = pg::palloc(natts * size_of::<bool>()).cast();
                *values = (*c).values;
                *isnull = (*c).isnull;
                (*c).held = 0;
                (*c).pruned = !want_att.is_null();
                if (*c).pruned {
                    ptr::copy_nonoverlapping(want_att, (*c).want_att.as_mut_ptr(), INDEX_MAX_KEYS);
                }
                if !any && snap.is_null() {
                    (*c).nonvac.snapshot_type = pg::SnapshotType::SNAPSHOT_NON_VACUUMABLE;
                    (*c).nonvac.vistest = pg::GlobalVisTestFor((*c).heap);
                }
                (*c).snap = if any {
                    &raw mut pg::SnapshotAnyData
                } else if !snap.is_null() {
                    snap.cast()
                } else {
                    &raw mut (*c).nonvac
                };
                (*c).slot = pg::table_slot_create((*c).heap, ptr::null_mut());
                (*c).is_heap = (*(*(*c).heap).rd_rel).relam == pg::HEAP_TABLE_AM_OID;
                if !blks.is_null() && (*c).is_heap {
                    (*c).blks = blks;
                    (*c).nblks = nblks;
                    if nblks >= 4 {
                        (*c).stream = pg::read_stream_begin_relation(
                            0,
                            ptr::null_mut(),
                            (*c).heap,
                            pg::ForkNumber::MAIN_FORKNUM,
                            Some(bl_next_blk),
                            c.cast(),
                            0,
                        );
                    }
                } else if !blks.is_null() {
                    (*c).fetch = pg::table_index_fetch_begin((*c).heap);
                }
                c
            })?;
            *out = cur;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_href_close(cur: *mut BlHrefCur, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let c = &mut *cur;
                pg::ExecDropSingleTupleTableSlot(c.slot);
                if c.held != 0 {
                    pg::ReleaseBuffer(c.held);
                }
                if !c.stream.is_null() {
                    pg::read_stream_end(c.stream);
                }
                if !c.fetch.is_null() {
                    pg::table_index_fetch_end(c.fetch);
                }
                pg::FreeExecutorState(c.estate);
                table_close(c.heap.cast(), ACCESS_SHARE_LOCK);
                pg::pfree(cur.cast());
            })?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_href_fetch_own(
    cur: *mut BlHrefCur,
    ctid: *const CItemPointerData,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let own = guard(|| {
                let c = &mut *cur;
                let mut tid: pg::ItemPointerData = ptr::read(ctid.cast());
                if !pg::table_tuple_fetch_row_version(c.heap, &raw mut tid, &raw mut pg::SnapshotAnyData, c.slot) {
                    return false;
                }
                let mut should_free = false;
                let t = pg::ExecFetchSlotHeapTuple(c.slot, false, &raw mut should_free);
                let is_own = !row_xmin_invalid(&*(*t).t_data)
                    && pg::TransactionIdIsCurrentTransactionId(row_raw_xmin(&*(*t).t_data));
                if should_free {
                    pg::heap_freetuple(t);
                }
                is_own
            })?;
            *out = own;
            Ok(())
        })
    }
}

fn href_hold_block(c: &mut BlHrefCur, blk: u32) -> Result<(), SiftError> {
    // SAFETY: `c` owns a live heap relation, optional read stream, and held buffer pin.
    unsafe {
        if c.held != 0 && pg::BufferGetBlockNumber(c.held) == blk {
            return Ok(());
        }
        if c.stream.is_null() {
            c.held = pg::ReleaseAndReadBuffer(c.held, c.heap, blk);
            return Ok(());
        }
        while c.held == 0 || pg::BufferGetBlockNumber(c.held) != blk {
            if c.held != 0 {
                pg::ReleaseBuffer(c.held);
            }
            c.held = pg::read_stream_next_buffer(c.stream, ptr::null_mut());
            if c.held == 0 {
                return Err(SiftError::invariant("the read stream of the heap blocks ended before the references did"));
            }
        }
        Ok(())
    }
}

pub(crate) unsafe fn sift_href_fetch(
    cur: *mut BlHrefCur,
    ctid: *const CItemPointerData,
    frozen: &mut bool,
    cmin: &mut u32,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let c = &mut *cur;
            let mut tid: pg::ItemPointerData = ptr::read(ctid.cast());
            if !c.is_heap {
                let found = guard(|| {
                    let (mut again, mut all_dead, mut should_free) = (false, false, false);
                    if !pg::table_index_fetch_tuple(
                        c.fetch,
                        &raw mut tid,
                        c.snap,
                        c.slot,
                        &raw mut again,
                        &raw mut all_dead,
                    ) {
                        return false;
                    }
                    let t = pg::ExecFetchSlotHeapTuple(c.slot, false, &raw mut should_free);
                    row_info(&*(*t).t_data, frozen, cmin);
                    if should_free {
                        pg::heap_freetuple(t);
                    }
                    true
                })?;
                *out = found;
                return Ok(());
            }
            let blk = (u32::from(tid.ip_blkid.bi_hi) << 16) | u32::from(tid.ip_blkid.bi_lo);
            guard(|| href_hold_block(c, blk))??;
            guard(|| pg::LockBuffer(c.held, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE)))?;
            let holdoff = pg::InterruptHoldoffCount;
            let mut all_dead = false;
            let search = guard(|| {
                let found = pg::heap_hot_search_buffer(
                    &raw mut tid,
                    c.heap,
                    c.held,
                    c.snap,
                    &raw mut c.htup,
                    &raw mut all_dead,
                    true,
                );
                if found {
                    row_info(&*c.htup.t_data, frozen, cmin);
                    Some(row_xmin(&*c.htup.t_data))
                } else {
                    None
                }
            });
            let xmin = match search {
                Ok(v) => {
                    guard(|| pg::LockBuffer(c.held, pg::BufferLockMode(pg::BUFFER_LOCK_UNLOCK)))?;
                    v
                }
                Err(e) => {
                    (&raw mut pg::InterruptHoldoffCount).write(holdoff);
                    let _ = guard(|| pg::LockBuffer(c.held, pg::BufferLockMode(pg::BUFFER_LOCK_UNLOCK)));
                    return Err(e.into());
                }
            };
            let Some(xmin) = xmin else {
                *out = false;
                return Ok(());
            };
            guard(|| {
                if (*c.snap).snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC {
                    pg::PredicateLockTID(c.heap, &raw mut c.htup.t_self, c.snap, xmin);
                }
                let _ = pg::ExecStoreBufferHeapTuple(&raw mut c.htup, c.slot, c.held);
            })?;
            *out = true;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_href_project(cur: *mut BlHrefCur, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let c = &mut *cur;
                let ec = pg::GetPerTupleExprContext(c.estate);
                let ii = &mut *c.iinfo;
                (*ec).ecxt_scantuple = c.slot;
                if !c.pruned {
                    pg::FormIndexDatum(ii, c.slot, c.estate, c.values, c.isnull);
                    return;
                }
                if !ii.ii_Expressions.is_null() && ii.ii_ExpressionsState.is_null() {
                    ii.ii_ExpressionsState = pg::ExecPrepareExprList(ii.ii_Expressions, c.estate);
                }
                let exprs = PgListRef::<pg::ExprState>::from_raw(ii.ii_ExpressionsState);
                let n = (ii.ii_NumIndexAttrs.max(0) as usize).min(INDEX_MAX_KEYS);
                let (values, isnull) = (opt_slice_mut(c.values, n), opt_slice_mut(c.isnull, n));
                let mut expr_idx = 0usize;
                for i in 0..n {
                    let attno = i32::from(ii.ii_IndexAttrNumbers[i]);
                    let es = if attno == 0 && !ii.ii_ExpressionsState.is_null() {
                        let e = exprs.get(expr_idx);
                        expr_idx += 1;
                        e
                    } else {
                        None
                    };
                    isnull[i] = true;
                    values[i] = 0;
                    if c.want_att[i] {
                        values[i] = match es {
                            Some(es) => pg::ExecEvalExpr(es.as_ptr(), ec, &mut isnull[i]),
                            None => pg::slot_getattr(c.slot, attno, &mut isnull[i]),
                        };
                    }
                }
            })?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_href_reset(cur: *mut BlHrefCur, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| pg::ResetExprContext(pg::GetPerTupleExprContext((*cur).estate)))?;
            Ok(())
        })
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_test_shard_wait(
    rel: *mut HostRel,
    part_id: u64,
    shard: u32,
    second: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const SIFT_COMB_QUEUE_WAIT_HEAD_OFF: usize = 20;
    const SIFT_COMB_QUEUE_TEST_GATHERING_OFF: usize = 32;
    const SIFT_L0_GC_SHARD_MASK: u32 = 0x00FF;
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let pg_rel = rel.cast::<pg::RelationData>();
                let loc = (&raw const (*pg_rel).rd_locator).cast::<sift_abi::ffi::CRelFileLocator>();
                let crt = &crate::host::bindings().crt;
                let stripe = (crt.sift_part_shard_stripe)(loc, part_id, shard & SIFT_L0_GC_SHARD_MASK) as usize;
                let q_words = crate::f2::manifest::core_f2_dsm_rt::SIFT_COMB_QUEUE_SIZE / size_of::<AtomicU32>();
                let q = &opt_slice((crt.sift_part_stripes)().cast::<AtomicU32>(), (stripe + 1) * q_words)
                    [stripe * q_words..];
                let gathering = &q[SIFT_COMB_QUEUE_TEST_GATHERING_OFF / size_of::<AtomicU32>()];
                let wait_head = &q[SIFT_COMB_QUEUE_WAIT_HEAD_OFF / size_of::<AtomicU32>()];
                for _ in 0..5000 {
                    if gathering.load(Ordering::Relaxed) != 0
                        && (!second || wait_head.load(Ordering::Relaxed) != u32::MAX)
                    {
                        break;
                    }
                    if pg::InterruptPending != 0 {
                        pg::ProcessInterrupts();
                    }
                    pg::pg_usleep(1000);
                }
            })?;
            Ok(())
        })
    }
}

#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_test_hot_exit(part_id: u64, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let mut msg = [0u8; 128];
                let s = format!("sift: the backend exits holding the entry of partition {part_id} (test)");
                let n = s.len().min(msg.len() - 1);
                msg[..n].copy_from_slice(&s.as_bytes()[..n]);
                if pg::errstart(pg::FATAL, ptr::null()) {
                    pg::errcode(pg::ERRCODE_ADMIN_SHUTDOWN);
                    pg::errmsg(c"%s".as_ptr(), msg.as_ptr().cast::<c_char>());
                    pg::errfinish(c"href.rs".as_ptr(), 0, c"sift_test_hot_exit".as_ptr());
                }
            })?;
            Ok(())
        })
    }
}
