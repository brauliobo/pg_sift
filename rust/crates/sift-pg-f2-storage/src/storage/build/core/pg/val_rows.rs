//! The rows of a concurrent validation: the scan that finds the candidates, and their insertion into the index.

use crate::f2::storage::abi::consts::VALIDATE_QUEUE_BYTES;
use crate::f2::storage::build::bl::sift_bl_log_debug1;
use crate::f2::storage::build::core::par::CParLeader;
use crate::f2::storage::build::core::validate::{CCandidateRows, CValidateIndexState};
use crate::f2::storage::col_delta::validate::{
    sift_cdi_validation_begin, sift_cdi_validation_end, sift_cdi_validation_holds,
};
use crate::f2::storage::common::corrupt_data_err;
use crate::guard::call_host;
use crate::storage::build::core::pg::par::sift_r3_par_pcxt_nworkers;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::{RelFields as _, check_interrupts, guard};
use sift_pg_sys::pg;

#[derive(Debug)]
pub struct ValidationScan {
    slot: *mut pg::TupleTableSlot,
    moves: *mut crate::storage::col_delta::validate::SiftCdiValidation,
    scan: pg::TableScanDesc,
    pub scanned: u64,
}
impl ValidationScan {
    pub fn begin(heap: &HostRel, snap: &sift_abi::HostSnap) -> Result<Self, SiftError> {
        Ok(guard(|| unsafe {
            let slot = pg::table_slot_create(heap.as_ptr().cast(), ptr::null_mut());
            Self { slot, moves: sift_cdi_validation_begin(snap.as_ptr()), scan: ptr::null_mut(), scanned: 0 }
        })?)
    }
    pub fn end(self) -> Result<u64, SiftError> {
        guard(|| unsafe {
            if !self.moves.is_null() {
                sift_cdi_validation_end(self.moves);
            }
            pg::ExecDropSingleTupleTableSlot(self.slot);
            if !self.scan.is_null() {
                pg::table_endscan(self.scan);
            }
        })?;
        Ok(self.scanned)
    }
}

/// `MaxOffsetNumber` of PostgreSQL: the line pointers that a page has room for.
const MAX_OFFSET_NUMBER: u16 = (sift_abi::pg::BLCKSZ / size_of::<pg::ItemIdData>()) as u16;

/// A row that the scan of the candidate blocks found, by the address that the index has for it.
struct ScannedRow {
    root: u64,
    /// Whether the build did not see the row, so the index may lack it.
    is_new: bool,
    tuple: pg::HeapTuple,
}

/// The line pointers at the head of the HOT chains of one block.
struct RootOffsets {
    block: u32,
    offsets: [u16; pg::MaxHeapTuplesPerPage as usize],
}

fn next_row(
    scan: &mut pg::TableScanDescData,
    slot: &mut pg::TupleTableSlot,
    build_snapshot: &pg::SnapshotData,
    roots: &mut RootOffsets,
) -> Result<Option<ScannedRow>, SiftError> {
    let found = guard(|| unsafe {
        let (scan_p, slot_p, snap_p) =
            (ptr::from_mut(scan), ptr::from_mut(slot), ptr::from_ref(build_snapshot).cast_mut());
        if !pg::table_scan_getnextslot_tidrange(scan_p, pg::ScanDirection::ForwardScanDirection, slot_p) {
            return None;
        }
        let tuple = pg::ExecFetchSlotHeapTuple(slot_p, false, ptr::null_mut());
        let mut root = *ptr::from_ref(&(*tuple).t_self).cast::<CItemPointerData>();
        let xmin = pg::HeapTupleHeaderGetRawXmin((*tuple).t_data);
        let is_new = xmin == pg::FrozenTransactionId
            || (!pg::HeapTupleHeaderXminFrozen((*tuple).t_data)
                && if build_snapshot.suboverflowed {
                    !sift_abi::xid::xid_precedes(xmin, build_snapshot.xmin)
                } else {
                    pg::XidInMVCCSnapshot(xmin, snap_p)
                });
        let mut rootless = false;
        if is_new && pg::HeapTupleIsHeapOnly(tuple) {
            let block = root.block();
            if roots.block != block {
                let buffer = (*slot_p.cast::<pg::BufferHeapTupleTableSlot>()).buffer;
                pg::LockBuffer(buffer, pg::BufferLockMode::BUFFER_LOCK_SHARE);
                pg::heap_get_root_tuples(pg::BufferGetPage(buffer), roots.offsets.as_mut_ptr());
                pg::LockBuffer(buffer, pg::BufferLockMode::BUFFER_LOCK_UNLOCK);
                roots.block = block;
            }
            let offset = roots.offsets[usize::from(root.ip_posid) - 1];
            rootless = offset == 0;
            if !rootless {
                root.ip_posid = offset;
            }
        }
        Some((ScannedRow { root: root.to_u64(), is_new, tuple }, rootless, root))
    })?;
    match found {
        Some((_, true, at)) => {
            let name = unsafe { (*scan.rs_rd.cast::<HostRel>()).name() };
            Err(corrupt_data_err(format!(
                "heap-only tuple ({},{}) has no root in table \"{name}\"",
                at.block(),
                at.ip_posid
            )))
        }
        other => Ok(other.map(|(row, _, _)| row)),
    }
}

/// What the scan does with a row that the index lacks.
#[derive(Debug)]
pub enum Candidate<'a> {
    /// A serial validation inserts it at once.
    Insert(&'a mut Inserter),
    /// A worker sends its address to the leader.
    Send(*mut pg::shm_mq_handle),
    /// The leader keeps its address to insert later.
    Collect(&'a mut CCandidateRows),
}

impl Candidate<'_> {
    /// Takes the row, and says whether the scan goes on.
    fn take(&mut self, row: &ScannedRow) -> Result<bool, SiftError> {
        unsafe {
            match self {
                Self::Insert(inserter) => {
                    insert(inserter, row.tuple, row.root)?;
                    Ok(true)
                }
                Self::Send(queue) => {
                    let position = row.root as i64;
                    Ok(guard(|| {
                        let data = ptr::from_ref(&position).cast();
                        pg::shm_mq_send(*queue, size_of::<i64>(), data, false, false)
                            == pg::shm_mq_result::SHM_MQ_SUCCESS
                    })?)
                }
                Self::Collect(candidates) => {
                    collect(candidates, row.root as i64)?;
                    Ok(true)
                }
            }
        }
    }
}

pub fn sift_r3_val_scan_tidrange_try(
    heap: &HostRel,
    index: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
    ctx: &mut ValidationScan,
    build_snap: &pg::SnapshotData,
    lo_blk: u32,
    hi_blk: u32,
    candidate: &mut Candidate<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let relation: pg::Relation = heap.as_ptr().cast();
        let previous = ctx.scan;
        let scan = guard(|| {
            let mut low = CItemPointerData::new(lo_blk, 1);
            let mut high = CItemPointerData::new(hi_blk, MAX_OFFSET_NUMBER);
            let (low, high) = (ptr::from_mut(&mut low).cast(), ptr::from_mut(&mut high).cast());
            if previous.is_null() {
                return pg::table_beginscan_tidrange(
                    relation,
                    snap.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast()),
                    low,
                    high,
                );
            }
            pg::table_rescan_tidrange(previous, low, high);
            previous
        })?;
        ctx.scan = scan;
        let mut roots = RootOffsets { block: INVALID_BLOCK_NUMBER, offsets: [0; pg::MaxHeapTuplesPerPage as usize] };
        while let Some(row) = next_row(&mut *scan, &mut *ctx.slot, build_snap, &mut roots)? {
            check_interrupts()?;
            ctx.scanned += 1;
            if !row.is_new || guard(|| sift_cdi_validation_holds(index.as_ptr(), ctx.moves, row.root))? {
                continue;
            }
            if !candidate.take(&row)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn collect(candidates: &mut CCandidateRows, position: i64) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        let mut value = pg::Datum::from(position as usize);
        let mut isnull = false;
        pg::tuplestore_putvalues(candidates.rows, candidates.desc.cast(), &mut value, &mut isnull);
        candidates.peak = candidates.peak.max(pg::MemoryContextMemAllocated(candidates.cx.cast(), true));
    })?)
}

pub fn sift_r3_val_cands_begin_try(payload_kb: c_int) -> Result<(pg::TupleDesc, *mut pg::Tuplestorestate), SiftError> {
    Ok(guard(|| unsafe {
        let desc = pg::tuple_desc(1, |desc| {
            pg::TupleDescInitEntry(desc, 1, ptr::null(), pg::INT8OID, -1, 0);
        });
        (desc.cast(), pg::tuplestore_begin_heap(false, false, payload_kb))
    })?)
}

pub fn sift_r3_val_cands_collect_try(ldr: &CParLeader, c: &mut CCandidateRows) -> Result<(), SiftError> {
    unsafe {
        let workers = sift_r3_par_pcxt_nworkers(&*ldr.pcxt).max(0) as usize;
        let parts = sift_pg_base::guard::opt_slice_mut(ldr.parts.cast::<u8>(), workers * VALIDATE_QUEUE_BYTES);
        let context = ldr.pcxt;
        let bgw = sift_pg_base::guard::opt_slice((*context).worker, workers);
        for (worker, chunk) in parts.chunks_exact_mut(VALIDATE_QUEUE_BYTES).enumerate() {
            let queue = guard(|| pg::shm_mq_attach(chunk.as_mut_ptr().cast(), (*context).seg, bgw[worker].bgwhandle))?;
            let received = collect_from(&mut *queue, c);
            guard(|| pg::shm_mq_detach(queue))?;
            received?;
        }
        Ok(())
    }
}

fn collect_from(queue: &mut pg::shm_mq_handle, candidates: &mut CCandidateRows) -> Result<(), SiftError> {
    loop {
        let position = guard(|| unsafe {
            let mut length = 0;
            let mut data = ptr::null_mut();
            let result = pg::shm_mq_receive(ptr::from_mut(queue), &mut length, &mut data, false);
            (result == pg::shm_mq_result::SHM_MQ_SUCCESS).then(|| data.cast::<i64>().read_unaligned())
        })?;
        match position {
            Some(position) => collect(candidates, position)?,
            None => return Ok(()),
        }
    }
}

/// What the insertion of a validated row needs; `BlValInsert` in C.
#[derive(Debug)]
pub struct Inserter {
    heap: pg::Relation,
    index: pg::Relation,
    info: *mut pg::IndexInfo,
    state: *mut CValidateIndexState,
    estate: *mut pg::EState,
    econtext: *mut pg::ExprContext,
    predicate: *mut pg::ExprState,
    slot: *mut pg::TupleTableSlot,
}

pub fn sift_r3_val_ins_begin_try(
    heap: &HostRel,
    index: &HostRel,
    info: &mut sift_abi::PgIndexInfo,
    state: &mut CValidateIndexState,
) -> Result<Inserter, SiftError> {
    let (heap, index): (pg::Relation, pg::Relation) = (heap.as_ptr().cast(), index.as_ptr().cast());
    let info: *mut pg::IndexInfo = ptr::from_mut(info).cast();
    let state: *mut CValidateIndexState = ptr::from_mut(state);
    Ok(guard(|| unsafe {
        let estate = pg::CreateExecutorState();
        let slot = pg::MakeSingleTupleTableSlot((*heap).rd_att, &raw const pg::TTSOpsHeapTuple);
        let econtext = pg::GetPerTupleExprContext(estate);
        (*econtext).ecxt_scantuple = slot;
        let predicate = pg::ExecPrepareQual((*info).ii_Predicate, estate);
        Inserter { heap, index, info, state, estate, econtext, predicate, slot }
    })?)
}

/// Inserts into the index the row of `tuple`, at the address `root` of its HOT chain.
fn insert(to: &mut Inserter, tuple: pg::HeapTuple, root: u64) -> Result<(), SiftError> {
    Ok(guard(|| unsafe {
        let mut values: [pg::Datum; pg::INDEX_MAX_KEYS as usize] = [0; pg::INDEX_MAX_KEYS as usize];
        let mut isnull = [false; pg::INDEX_MAX_KEYS as usize];
        let mut at = CItemPointerData::from_u64(root);
        pg::MemoryContextReset((*to.econtext).ecxt_per_tuple_memory);
        let outer = pg::CurrentMemoryContext;
        pg::CurrentMemoryContext = (*to.econtext).ecxt_per_tuple_memory;
        pg::ExecStoreHeapTuple(tuple, to.slot, false);
        if to.predicate.is_null() || pg::ExecQual(to.predicate, to.econtext) {
            pg::FormIndexDatum(to.info, to.slot, to.estate, values.as_mut_ptr(), isnull.as_mut_ptr());
            let check = if (*to.info).ii_Unique {
                pg::IndexUniqueCheck::UNIQUE_CHECK_YES
            } else {
                pg::IndexUniqueCheck::UNIQUE_CHECK_NO
            };
            let at = ptr::from_mut(&mut at).cast();
            pg::index_insert(to.index, values.as_mut_ptr(), isnull.as_mut_ptr(), at, to.heap, check, false, to.info);
            (*to.state).tups_inserted += 1.0;
        }
        pg::ExecClearTuple(to.slot);
        pg::CurrentMemoryContext = outer;
    })?)
}

pub fn sift_r3_val_cands_insert_end_try(
    inserter: &mut Inserter,
    snap: Option<&sift_abi::HostSnap>,
    candidates: &CCandidateRows,
) -> Result<(), SiftError> {
    unsafe {
        let snapshot: pg::Snapshot = snap.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut().cast());
        let (kept, fetched, fetch) = guard(|| {
            let heap = inserter.heap;
            let kept = pg::MakeSingleTupleTableSlot(candidates.desc.cast(), &raw const pg::TTSOpsMinimalTuple);
            let fetched = pg::table_slot_create(heap, ptr::null_mut());
            (kept, fetched, pg::table_index_fetch_begin(heap))
        })?;
        loop {
            check_interrupts()?;
            let found = guard(|| {
                if !pg::tuplestore_gettupleslot(candidates.rows, true, false, kept) {
                    return None;
                }
                let mut isnull = false;
                let root = CItemPointerData::from_u64(pg::slot_getattr(kept, 1, &mut isnull) as u64);
                let (mut at, mut call_again) = (root, false);
                let at = ptr::from_mut(&mut at).cast();
                let seen = pg::table_index_fetch_tuple(fetch, at, snapshot, fetched, &mut call_again, ptr::null_mut());
                let tuple =
                    if seen { pg::ExecFetchSlotHeapTuple(fetched, false, ptr::null_mut()) } else { ptr::null_mut() };
                Some((root, tuple))
            })?;
            let Some((root, tuple)) = found else {
                break;
            };
            if tuple.is_null() {
                let name = (*inserter.heap.cast::<HostRel>()).name();
                return Err(corrupt_data_err(format!(
                    "validation tuple ({},{}) is missing in table \"{name}\"",
                    root.block(),
                    root.ip_posid
                )));
            }
            insert(inserter, tuple, root.to_u64())?;
            guard(|| pg::ExecClearTuple(kept))?;
        }
        let spilled = guard(|| {
            pg::table_index_fetch_end(fetch);
            pg::ExecDropSingleTupleTableSlot(fetched);
            pg::ExecDropSingleTupleTableSlot(kept);
            !pg::tuplestore_in_memory(candidates.rows)
        })?;
        let peak = candidates.peak.max(guard(|| pg::MemoryContextMemAllocated(candidates.cx.cast(), true))?);
        let line = sift_pg_base::cstr::cstring_lossy(format!(
            "sift validation store: peak={peak} spill={}",
            i32::from(spilled)
        ));
        call_host(|err| sift_bl_log_debug1(line.as_ptr(), err))?;
        Ok(guard(|| pg::tuplestore_end(candidates.rows))?)
    }
}

pub fn sift_r3_val_ins_end(inserter: Inserter) -> Result<(), SiftError> {
    let info = inserter.info;
    Ok(guard(|| unsafe {
        pg::ExecDropSingleTupleTableSlot(inserter.slot);
        pg::FreeExecutorState(inserter.estate);
        (*info).ii_ExpressionsState = ptr::null_mut();
        (*info).ii_PredicateState = ptr::null_mut();
        (crate::host::bindings().crt.sift_progress_build_end)();
    })?)
}
