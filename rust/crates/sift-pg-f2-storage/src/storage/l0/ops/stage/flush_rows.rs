//! Writes the rows a transaction holds back: into the slab of their partition, or as a part of their own.

use core::ffi::{c_char, c_int};
use core::ptr;
use sift_pg_base::pg::{LockMode, PartLock};
use sift_pg_base::zero::FromZeros;

use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::{HostMemCtx, HostRel};
use sift_alloc::BudgetVec;
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::l0_stage_algo::stage_subxid_runs;
use sift_f2_l0::rows::{RowHead, Rows};
use sift_f2_l0::staged::{PartRange, StagedPart};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_sys::pg;
use sift_pg_table::rows::new_rows;
use sift_pg_table::types::CTxnStage;

use super::del::{dels_of, sift_r3_stage_del_index_reset};
use super::flush::{renew_part, sift_r3_sf_layout_uncommitted};
use super::runs::{DelRun, sort_dels};
use super::{free_parts, part_of, rows_of, sift_r3_stg_bulk_budget};
use crate::f2::consts::SIFT_L0_MICRO_MIN;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec, sift_f2d_mcxt_create};
use crate::f2::storage::abi::consts::SIFT_L0_TO_L1_DIRECT_ROWS;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::build::bl::bl_dsm_fail;
use crate::f2::storage::build::compact_hooks::{
    sift_f2d_compact_release_outputs_quiet, sift_f2d_compact_release_outputs_try,
};
use crate::f2::storage::common::{corrupt_err, pg_mcxt_delete};
use crate::f2::storage::l0::del::del_manifest_find_entry;
use crate::f2::storage::l0::ops::hot::{sift_l0_hot_active, sift_r3_l0_lock_range};
use crate::f2::storage::l0::ops::href::{sift_r3_l0_href_append, sift_r3_l0_href_append_deleting};
use crate::f2::storage::l0::ops::pg::href::stage_values;
use crate::f2::storage::l0::ops::pg::stage::{
    count_deletes, forget_route, sift_r3_sf_manifest_commit_add_try, sift_r3_sf_note_direct_l1,
    sift_r3_sf_note_flushes_try, sift_r3_sf_phase_visit, sift_r3_sf_post_part_flushed_try, sift_r3_sf_split_lock_try,
    sift_r3_sf_test_route_moved, top_xid,
};
use crate::f2::storage::l0::ops::slab::{slab_append, slab_append_deleting};
use crate::f2::storage::l0::ops::{
    CL0Bounds, CStageDel, SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM, SIFT_STAGE_HEAP_REFS, SIFT_STAGE_VALUES,
    sift_r3_l0_mem_release_os,
};
use crate::f2::storage::l0::rows::{release_wide, spill_wide, write_l0_part};
use crate::f2::storage::l0::uniq::{CItemPointerData, CL0HeapRef};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::pg::externs::sift_r3_host_mcxt_allocated;

/// Deletes are written in one record with fewer new rows than this.
const SIFT_L0_FUSE_ROWS: usize = 16;
const SIFT_L0_HEAPREF_BATCH_MAX: usize = 4096;

/// A memory context that is current until it is dropped.
pub(crate) struct ScratchTopCx {
    entered: Option<PgMcxtGuard>,
    cx: *mut HostMemCtx,
}

impl ScratchTopCx {
    pub(crate) unsafe fn enter(parent: *mut HostMemCtx, name: *const c_char) -> Result<Self, SiftError> {
        unsafe {
            let cx = sift_f2d_mcxt_create(parent, name)?;
            Ok(Self { entered: Some(PgMcxtGuard::switch(cx)), cx })
        }
    }
}

impl Drop for ScratchTopCx {
    fn drop(&mut self) {
        self.entered.take();
        unsafe {
            sift_r3_l0_mem_release_os(sift_r3_host_mcxt_allocated(self.cx, true));
            pg_mcxt_delete(self.cx);
        }
    }
}

/// Keeps partitions from being split or merged.
struct SplitLock(*mut HostRel);

impl SplitLock {
    unsafe fn take(rel: *mut HostRel) -> Result<Self, SiftError> {
        unsafe { sift_r3_sf_split_lock_try(rel, true)? };
        Ok(Self(rel))
    }
}

impl Drop for SplitLock {
    fn drop(&mut self) {
        let _ = unsafe { sift_r3_sf_split_lock_try(self.0, false) };
    }
}

/// How the rows of a part were written.
#[derive(Copy, Clone, Debug)]
pub(super) struct Written {
    pub done: c_int,
    compressed: bool,
    /// The deletes of the partition went with them.
    deletes: bool,
}

impl Written {
    const NOT_YET: Self = Self::as_slab(SIFT_L0_NO_ROOM);

    const fn as_slab(done: c_int) -> Self {
        Self { done, compressed: false, deletes: false }
    }
}

/// The records of `run` when it goes with `rows`.
unsafe fn fused_records(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    part_id: u64,
    rows: &Rows,
    run: Option<&DelRun>,
) -> Result<Option<BudgetVec<CPendDelRec>>, SiftError> {
    unsafe {
        let is_fused = |run: &&DelRun| {
            rows.len() < SIFT_L0_FUSE_ROWS && run.range.len() < SIFT_BULK_DEL_MIN && !sift_l0_hot_active(rel, part_id)
        };
        let Some(run) = run.filter(is_fused) else {
            return Ok(None);
        };
        Ok(Some(run.records(dels_of(st), Some(top_xid()?), rows.budget())?))
    }
}

/// Lets `write` store rows, and takes those that it counted out of `rows`, whether it succeeds or not: nobody can write
/// them again.
unsafe fn store<T>(
    rel: *mut HostRel,
    rows: &mut Rows,
    compressed: bool,
    write: impl FnOnce(&mut Rows, &mut usize) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let mut stored = 0;
    let written = write(rows, &mut stored);
    if stored == 0 {
        return written;
    }
    let runs = stage_subxid_runs(&rows.subxids()[..stored]);
    // SAFETY: the name is a constant.
    if unsafe { bl_dsm_fail(c"stage_keep_stored") } {
        rows.clear_tag(SIFT_COLTAG_WIDE_BLOB, 0..rows.len());
    } else {
        rows.drop_first(stored);
    }
    // SAFETY: the caller has the relation open.
    let noted = unsafe { sift_r3_sf_post_part_flushed_try(rel, compressed, &runs) };
    written.and_then(|written| noted.map(|()| written))
}

unsafe fn write_part(
    rel: *mut HostRel,
    st: *const CTxnStage,
    range: &PartRange,
    rows: &mut Rows,
    stored: &mut usize,
) -> Result<Written, SiftError> {
    unsafe {
        let compressed = rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize;
        let spec = &(*st).spec;
        let mut part = write_l0_part(&*rel, range.part_id, spec, rows, (*st).bulk_rows > 0, None)?;
        if compressed {
            sift_r3_sf_note_direct_l1();
        }
        let publish = |part: &mut CPartDesc, committed: &mut bool| -> Result<Option<bool>, SiftError> {
            let (mut now, mut locked) = (CSiftPartitionEntry::new_zeroed(), false);
            let (lo, hi) = (range.key_lo.as_ptr(), range.key_hi.as_ptr());
            sift_r3_l0_lock_range(rel, range.part_id, lo, hi, (&raw mut now).cast(), &mut locked)?;
            if !locked {
                sift_f2d_compact_release_outputs_try(rel, range.part_id, ptr::from_mut(part).cast(), 1)?;
                return Ok(None);
            }
            let _lock = PartLock::Change.of(&*rel, range.part_id).adopt(LockMode::EXCLUSIVE);
            sift_r3_sf_manifest_commit_add_try(rel, range.part_id, lo, part, sift_f2_spec_key_sig(spec), committed)
                .map(Some)
        };
        let mut committed = false;
        let published = publish(&mut part, &mut committed);
        if committed {
            *stored = rows.len();
        } else if published.is_err() {
            sift_f2d_compact_release_outputs_quiet(rel, range.part_id, (&raw mut part).cast(), 1);
        }
        let Some(is_table) = published? else {
            return Ok(Written { compressed, ..Written::as_slab(SIFT_L0_MOVED) });
        };
        crate::host::sift_col_plan_synopsis_refresh(rel, is_table, true);
        Ok(Written { compressed, ..Written::as_slab(SIFT_L0_APPENDED) })
    }
}

unsafe fn write_spilled(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    (range, bounds): (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    unsafe {
        if sift_r3_sf_test_route_moved() {
            return Ok(Written::as_slab(SIFT_L0_MOVED));
        }
        let goes_to_slab =
            (*st).bulk_rows == 0 && rows.len() < SIFT_L0_MICRO_MIN as usize && !sift_r3_sf_layout_uncommitted(rel);
        if goes_to_slab {
            rows.sort()?;
            if let Some(recs) = fused_records(rel, st, range.part_id, rows, run)? {
                let append =
                    |rows: &mut Rows, stored: &mut usize| slab_append_deleting(rel, range, rows, bounds, &recs, stored);
                let done = store(rel, rows, false, append)?;
                if done != SIFT_L0_NO_ROOM {
                    return Ok(Written { deletes: done == SIFT_L0_APPENDED, ..Written::as_slab(done) });
                }
            }
            let append =
                |rows: &mut Rows, stored: &mut usize| slab_append(rel, range, rows, &(*st).spec, bounds, stored);
            let done = store(rel, rows, false, append)?;
            if done != SIFT_L0_NO_ROOM {
                return Ok(Written::as_slab(done));
            }
        }
        let compressed = rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize;
        store(rel, rows, compressed, |rows, stored| write_part(rel, st, range, rows, stored))
    }
}

/// Writes rows that carry their values, and leaves in `rows` those that are not stored, which own the pages of their
/// wide values.
unsafe fn write_values(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    to: (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    unsafe {
        spill_wide(rel, rows)?;
        write_spilled(rel, st, to, rows, run)
    }
}

unsafe fn write_refs(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    (range, bounds): (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    unsafe {
        let mut refs = BudgetVec::new(rows.budget())?;
        refs.reserve_exact(rows.len())?;
        for (&tid, &xmin) in rows.tids().iter().zip(rows.xmins()) {
            refs.push(CL0HeapRef { ctid: CItemPointerData::from_u64(tid), xmin, flags: 0 })?;
        }
        let (lo, hi, count) = (range.key_lo.as_ptr(), range.key_hi.as_ptr(), refs.len() as u32);
        let mut done = SIFT_L0_NO_ROOM;
        if let Some(recs) = fused_records(rel, st, range.part_id, rows, run)? {
            let (dels, ndels) = (recs.as_ptr().cast(), recs.len() as i32);
            store(rel, rows, false, |_, stored| {
                sift_r3_l0_href_append_deleting(
                    rel,
                    range.part_id,
                    lo,
                    hi,
                    refs.as_ptr(),
                    count,
                    bounds,
                    dels,
                    ndels,
                    stored,
                    &mut done,
                )
            })?;
            if done != SIFT_L0_NO_ROOM {
                return Ok(Written { deletes: done == SIFT_L0_APPENDED, ..Written::as_slab(done) });
            }
        }
        let (spec, flush_cold) = (&raw const (*st).spec, (*st).bulk_rows == 0);
        store(rel, rows, false, |_, stored| {
            let refs = refs.as_ptr();
            sift_r3_l0_href_append(rel, range.part_id, lo, hi, refs, count, spec, bounds, flush_cold, stored, &mut done)
        })?;
        Ok(Written::as_slab(done))
    }
}

/// Writes the rows that heap references stand for, as many at a time as memory allows, and forgets the references of
/// those that are stored.
unsafe fn write_values_of_refs(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at: usize,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    unsafe {
        let part = &rows_of(st).parts()[at];
        let (range, bounds, count) = (part.range, part.bounds, part.rows.len());
        let mut all = Written::as_slab(SIFT_L0_APPENDED);
        while !rows_of(st).parts()[at].rows.is_empty() {
            let _scratch = ScratchTopCx::enter(sift_r3_mcxt_current(), c"sift stage heap values".as_ptr())?;
            let mut rows = new_rows(&(*st).spec)?;
            let refs = &rows_of(st).parts()[at].rows;
            let next = stage_values(rel, &(*st).spec, refs, sift_r3_stg_bulk_budget() as usize, &mut rows)?;
            let read = rows.len();
            let written: Result<Written, SiftError> = if read > 0 {
                write_values(rel, st, (&range, &bounds), &mut rows, run.filter(|_| next == count))
            } else {
                Ok(all)
            };
            if rows.is_empty() || rows.len() < read {
                rows_of(st).forget(at, next, rows.tids())?;
            }
            if !matches!(&written, Ok(written) if written.done != SIFT_L0_MOVED) {
                release_wide(rel, &mut rows, |_, _| true);
            }
            let written = written?;
            if written.done == SIFT_L0_MOVED {
                return Ok(Written { done: SIFT_L0_MOVED, ..all });
            }
            all.compressed |= written.compressed;
            all.deletes |= written.deletes;
        }
        Ok(all)
    }
}

/// Writes the rows of part `at`, and with a few of them the deletes of `run`. Those that are stored leave the part, also
/// when an error follows.
pub(super) unsafe fn write_part_rows(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at: usize,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    unsafe {
        let source = (*st).row_source;
        let written = rows_of(st).write_part(at, |part| -> Result<Written, SiftError> {
            let (range, bounds, count) = (part.range, part.bounds, part.rows.len());
            if count == 0 {
                return Ok(Written::as_slab(SIFT_L0_APPENDED));
            }
            let mut written = Written::NOT_YET;
            if source != SIFT_STAGE_VALUES && count <= SIFT_L0_HEAPREF_BATCH_MAX {
                written = write_refs(rel, st, (&range, &bounds), &mut part.rows, run)?;
            }
            if written.done == SIFT_L0_NO_ROOM && source != SIFT_STAGE_HEAP_REFS {
                written = write_values(rel, st, (&range, &bounds), &mut part.rows, run)?;
            }
            Ok(written)
        })?;
        if written.done == SIFT_L0_NO_ROOM { write_values_of_refs(rel, st, at, run) } else { Ok(written) }
    }
}

/// Writes the parts one by one, and stops with `false` when one of them has moved. `flushed` gets the partitions
/// written while a worker can maintain them.
unsafe fn write_parts(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at_end: bool,
    flushed: &mut Vec<PartRange>,
) -> Result<bool, SiftError> {
    unsafe {
        let maint = crate::host::sift_maint_here_available();
        sift_r3_sf_phase_visit(0);
        for at in 0..rows_of(st).parts().len() {
            sift_pg_base::pg::check_interrupts()?;
            let part = &rows_of(st).parts()[at];
            let range = part.range;
            if part.rows.is_empty() {
                continue;
            }
            let run = if at_end {
                sift_r3_sf_phase_visit(1);
                Some(DelRun::find(dels_of(st), None, &range)).filter(|run| !run.range.is_empty())
            } else {
                None
            };
            let written = write_part_rows(rel, st, at, run.as_ref())?;
            if written.done == SIFT_L0_MOVED {
                return Ok(false);
            }
            if let Some(run) = run.filter(|_| written.deletes) {
                count_deletes(run.range.len())?;
                dels_of(st)[run.range].iter_mut().for_each(|del| del._pad0 = 1);
            }
            if maint {
                flushed.push(range);
            }
            renew_part(st, at)?;
        }
        Ok(true)
    }
}

unsafe fn drop_done_dels(st: *mut CTxnStage) {
    unsafe {
        sift_r3_sf_phase_visit(3);
        let dels = dels_of(st);
        let mut kept = 0;
        for at in 0..dels.len() {
            if dels[at]._pad0 == 0 {
                dels[kept] = dels[at];
                kept += 1;
            }
        }
        (*st).ndels = kept as i32;
    }
}

/// Moves the rows to the partitions they belong to now. After an error those that have not moved are where they were.
unsafe fn reroute(rel: *mut HostRel, st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        sift_r3_sf_phase_visit(4);
        forget_route(st)?;
        let mut parts = rows_of(st).take();
        let moved = parts.iter_mut().try_for_each(|part| {
            let mut count = 0;
            let moved = move_rows(rel, st, part, &mut count);
            part.rows.drop_first(count);
            moved
        });
        let (left, empty): (Vec<_>, Vec<_>) = parts.into_iter().partition(|part| !part.rows.is_empty());
        left.into_iter().for_each(|part| rows_of(st).put_back(part));
        free_parts(empty);
        moved
    }
}

/// Moves the rows of `part` one by one, and counts them: the pages of their wide values go with them.
unsafe fn move_rows(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    part: &StagedPart,
    count: &mut usize,
) -> Result<(), SiftError> {
    unsafe {
        for row in 0..part.rows.len() {
            let rows = &part.rows;
            let head = RowHead {
                tid: rows.tids()[row],
                xmin: rows.xmins()[row],
                cmin: rows.cmins()[row],
                subxid: rows.subxids()[row],
            };
            let key = rows.keys()[row];
            let at = part_of(rel, st, &key)?;
            rows_of(st).push(at, head, key, &rows.row(row))?;
            *count = row + 1;
            if *count == 1 && bl_dsm_fail(c"stage_reroute") {
                return Err(SiftError::limit(
                    "sift test: rows were moved in part (stage_reroute)",
                    "Reset sift.test_dsm_fail.",
                ));
            }
        }
        Ok(())
    }
}

/// Drops the rows that the same transaction deleted, and the deletes of these.
unsafe fn cancel_deleted(st: *mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        if (*st).ndels <= 0 {
            return Ok(());
        }
        let (staged, dels) = (rows_of(st), dels_of(st));
        let mut tids = BudgetVec::new(staged.budget())?;
        tids.reserve_exact(dels.len())?;
        dels.iter().try_for_each(|del| tids.push(del.tid))?;
        tids.sort_unstable();
        let Some(hits) = staged.cancel(&tids)? else {
            return Ok(());
        };
        let is_hit = |tid: u64| tids.binary_search(&tid).is_ok_and(|at| hits[at]);
        let mut kept = 0;
        for at in 0..dels.len() {
            let del = dels[at];
            if !is_hit(del.tid) {
                dels[kept] = CStageDel { is_update: del.is_update && !is_hit(del.succ_tid), ..del };
                kept += 1;
            }
        }
        (*st).ndels = kept as i32;
        Ok(())
    }
}

/// Frees the pages of the wide values of the running subtransaction, whose rows end with it after an error. Those of
/// outer ones can still be written.
pub(super) unsafe fn give_back(rel: *mut HostRel, st: *mut CTxnStage) {
    unsafe {
        let running = pg::GetCurrentSubTransactionId();
        for at in 0..rows_of(st).parts().len() {
            let rows = &mut rows_of(st).part_mut(at).rows;
            release_wide(rel, rows, |rows, row| rows.subxids()[row] == running);
        }
        note_orphans(&*rel);
    }
}

/// Writes all rows a transaction holds back of a relation.
pub(super) unsafe fn write_stage(rel: *mut HostRel, st: *mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    unsafe {
        sift_r3_sf_phase_visit(2);
        if rows_of(st).parts().is_empty() {
            return Ok(());
        }
        if at_end {
            let top = top_xid()?;
            cancel_deleted(st)?;
            rows_of(st).set_xmin(top);
            sort_dels(dels_of(st));
            (*st).dels_disordered = true;
        }
        let mut flushed = Vec::new();
        let written = write_or_reroute(rel, st, at_end, &mut flushed);
        written.inspect_err(|_| give_back(rel, st))?;
        free_parts(rows_of(st).take());
        note_flushes(rel, &flushed)?;
        if at_end {
            drop_done_dels(st);
            sift_r3_stage_del_index_reset(st)?;
        }
        Ok(())
    }
}

unsafe fn write_or_reroute(
    rel: *mut HostRel,
    st: *mut CTxnStage,
    at_end: bool,
    flushed: &mut Vec<PartRange>,
) -> Result<(), SiftError> {
    unsafe {
        if write_parts(rel, st, at_end, flushed)? {
            return Ok(());
        }
        if at_end {
            drop_done_dels(st);
        }
        let _lock = SplitLock::take(rel)?;
        reroute(rel, st)?;
        if write_parts(rel, st, at_end, flushed)? {
            return Ok(());
        }
        let name = crate::f2::manifest::mf::state::rel_name_str(&*rel);
        Err(corrupt_err(format!(
            "sift index \"{name}\": partition ownership changed while splits and merges were locked out"
        )))
    }
}

unsafe fn note_flushes(rel: *mut HostRel, flushed: &[PartRange]) -> Result<(), SiftError> {
    unsafe {
        if flushed.is_empty() {
            return Ok(());
        }
        let mut entries = Vec::with_capacity(flushed.len());
        for part in flushed {
            let mut entry = CSiftPartitionEntry::new_zeroed();
            if del_manifest_find_entry(&*rel, part.part_id, part.key_lo.as_ptr(), (&raw mut entry).cast())? {
                entries.push(entry);
            }
        }
        sift_r3_sf_note_flushes_try(rel, entries.as_ptr(), entries.len() as i32)
    }
}
