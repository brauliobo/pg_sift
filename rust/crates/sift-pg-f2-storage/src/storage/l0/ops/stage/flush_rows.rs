//! Writes the rows a transaction holds back: into the slab of their partition, or as a part of their own.

use core::ffi::{CStr, c_int};
use core::ptr;

use sift_abi::col::SIFT_COLTAG_WIDE_BLOB;
use sift_abi::{HostMemCtx, HostRel};
use sift_alloc::BudgetVec;
use sift_f2_l0::del_route::SIFT_BULK_DEL_MIN;
use sift_f2_l0::l0_stage_algo::stage_subxid_runs;
use sift_f2_l0::l0_wire::{L0HeapRef, SIFT_L0_HREF_WIRE_SIZE};
use sift_f2_l0::rows::{RowHead, Rows};
use sift_f2_l0::staged::{PartRange, StagedPart};
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, PgMcxtGuard};
use sift_pg_sys::pg;
use sift_pg_table::rows::new_rows;
use sift_pg_table::types::CTxnStage;

use super::del::reindex;
use super::flush::{renew_part, sift_r3_sf_layout_uncommitted};
use super::runs::DelRun;
use super::{free_parts, part_of, sift_r3_stg_bulk_budget};
use crate::f2::consts::SIFT_L0_MICRO_MIN;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::mf::io::split_lock;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec, sift_f2d_mcxt_create};
use crate::f2::storage::abi::consts::SIFT_L0_TO_L1_DIRECT_ROWS;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::build::compact_hooks::{
    sift_f2d_compact_release_outputs_quiet, sift_f2d_compact_release_outputs_try,
};
use crate::f2::storage::build::du::mf_find_entry_inner;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::hot::{is_hot, lock_range};
use crate::f2::storage::l0::ops::href::{append_refs, append_refs_deleting};
use crate::f2::storage::l0::ops::pg::calls::{
    self, L0Event, count_deletes, note, sift_r3_sf_phase_visit, test_fails, top_xid,
};
use crate::f2::storage::l0::ops::pg::href::stage_values;
use crate::f2::storage::l0::ops::pg::stage::{note_part_flushed, sift_r3_sf_manifest_commit_add_try};
use crate::f2::storage::l0::ops::slab::{slab_append, slab_append_deleting};
use crate::f2::storage::l0::ops::{
    CL0Bounds, SIFT_L0_APPENDED, SIFT_L0_MOVED, SIFT_L0_NO_ROOM, SIFT_STAGE_HEAP_REFS, SIFT_STAGE_VALUES,
};
use crate::f2::storage::l0::rows::{release_wide, spill_wide, write_l0_part};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::pg::externs::sift_r3_host_mcxt_allocated;
use sift_f2_l0::staged::StagedRows;
use sift_f2_l0::staged_deletes::StagedDelete;

/// Deletes are written in one record with fewer new rows than this.
const SIFT_L0_FUSE_ROWS: usize = 16;
const SIFT_L0_HEAPREF_BATCH_MAX: usize = 4096;

/// A memory context that is current until it is dropped.
pub(crate) struct ScratchTopCx<'a> {
    entered: Option<PgMcxtGuard>,
    cx: sift_pg_base::pg::PgMemCtx<'a>,
}

impl<'a> ScratchTopCx<'a> {
    pub(crate) fn enter(parent: Option<&'a HostMemCtx>, name: &'static CStr) -> Result<Self, SiftError> {
        unsafe {
            let cx = sift_f2d_mcxt_create(parent, name)?;
            Ok(Self { entered: Some(PgMcxtGuard::switch(cx.mcxt().as_ptr())), cx })
        }
    }
    pub(crate) fn enter_current(name: &'static CStr) -> Result<Self, SiftError> {
        Self::enter(unsafe { sift_r3_mcxt_current().as_ref() }, name)
    }
    pub(crate) fn enter_top(name: &'static CStr) -> Result<Self, SiftError> {
        Self::enter(unsafe { crate::f2::storage::l0::uniq::sift_r3_uniq_top_xact_cx().as_ref() }, name)
    }
}

impl Drop for ScratchTopCx<'_> {
    fn drop(&mut self) {
        self.entered.take();
        unsafe {
            (crate::host::bindings().crt.sift_mem_release_os)(sift_r3_host_mcxt_allocated(
                self.cx.mcxt().as_ptr(),
                true,
            ));
        }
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

struct WriteInput<'a> {
    spec: &'a super::CSiftPartSpec,
    dels: &'a [StagedDelete],
    bulk: bool,
}

/// The records of `run` when it goes with `rows`.
fn fused_records(
    rel: &HostRel,
    input: &WriteInput<'_>,
    part_id: u64,
    rows: &Rows,
    run: Option<&DelRun>,
) -> Result<Option<BudgetVec<CPendDelRec>>, SiftError> {
    let is_small = |run: &&DelRun| rows.len() < SIFT_L0_FUSE_ROWS && run.range.len() < SIFT_BULK_DEL_MIN;
    let Some(run) = run.filter(is_small) else {
        return Ok(None);
    };
    if is_hot(rel, part_id)? {
        return Ok(None);
    }
    Ok(Some(run.records(input.dels, Some(top_xid()?), rows.budget())?))
}

/// Lets `write` store rows, and takes those that it counted out of `rows`, whether it succeeds or not: nobody can write
/// them again.
fn store<T>(
    rel: &HostRel,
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
    if test_fails(c"stage_keep_stored") {
        rows.clear_tag(SIFT_COLTAG_WIDE_BLOB, 0..rows.len());
    } else {
        rows.drop_first(stored);
    }
    // SAFETY: the caller has the relation open.
    let noted = { note_part_flushed(rel, compressed, &runs) };
    written.and_then(|written| noted.map(|()| written))
}

fn write_part(
    rel: &HostRel,
    input: &WriteInput<'_>,
    range: &PartRange,
    rows: &mut Rows,
    stored: &mut usize,
) -> Result<Written, SiftError> {
    unsafe {
        let compressed = rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize;
        let spec = input.spec;
        let mut part = write_l0_part(rel, range.part_id, spec, rows, input.bulk, None)?;
        if compressed {
            note(L0Event::DirectL1);
        }
        let publish = |part: &mut CPartDesc, committed: &mut bool| -> Result<Option<bool>, SiftError> {
            let Some((_lock, _)) = lock_range(rel, range)? else {
                sift_f2d_compact_release_outputs_try(
                    rel,
                    range.part_id,
                    core::slice::from_mut(&mut *ptr::from_mut(part).cast()),
                )?;
                return Ok(None);
            };
            let (lo, key_sig) = (&range.key_lo, sift_f2_spec_key_sig(spec));
            sift_r3_sf_manifest_commit_add_try(rel, range.part_id, lo, part, key_sig, committed).map(Some)
        };
        let mut committed = false;
        let published = publish(&mut part, &mut committed);
        if committed {
            *stored = rows.len();
        } else if published.is_err() {
            sift_f2d_compact_release_outputs_quiet(
                rel,
                range.part_id,
                core::slice::from_mut(&mut *(&raw mut part).cast()),
            );
        }
        let Some(is_table) = published? else {
            return Ok(Written { compressed, ..Written::as_slab(SIFT_L0_MOVED) });
        };
        (crate::host::bindings().agg.sift_col_plan_synopsis_refresh)(rel.as_ptr(), is_table, true);
        Ok(Written { compressed, ..Written::as_slab(SIFT_L0_APPENDED) })
    }
}

fn write_spilled(
    rel: &HostRel,
    input: &WriteInput<'_>,
    (range, bounds): (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    {
        if test_fails(c"stage_route_moved") {
            return Ok(Written::as_slab(SIFT_L0_MOVED));
        }
        let goes_to_slab =
            !input.bulk && rows.len() < SIFT_L0_MICRO_MIN as usize && !sift_r3_sf_layout_uncommitted(rel);
        if goes_to_slab {
            rows.sort()?;
            if let Some(recs) = fused_records(rel, input, range.part_id, rows, run)? {
                let append =
                    |rows: &mut Rows, stored: &mut usize| slab_append_deleting(rel, range, rows, bounds, &recs, stored);
                let done = store(rel, rows, false, append)?;
                if done != SIFT_L0_NO_ROOM {
                    return Ok(Written { deletes: done == SIFT_L0_APPENDED, ..Written::as_slab(done) });
                }
            }
            let append =
                |rows: &mut Rows, stored: &mut usize| slab_append(rel, range, rows, input.spec, bounds, stored);
            let done = store(rel, rows, false, append)?;
            if done != SIFT_L0_NO_ROOM {
                return Ok(Written::as_slab(done));
            }
        }
        let compressed = rows.len() >= SIFT_L0_TO_L1_DIRECT_ROWS as usize;
        store(rel, rows, compressed, |rows, stored| write_part(rel, input, range, rows, stored))
    }
}

/// Writes rows that carry their values, and leaves in `rows` those that are not stored, which own the pages of their
/// wide values.
fn write_values(
    rel: &HostRel,
    input: &WriteInput<'_>,
    to: (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    {
        spill_wide(rel, rows)?;
        write_spilled(rel, input, to, rows, run)
    }
}

fn write_refs(
    rel: &HostRel,
    input: &WriteInput<'_>,
    (range, bounds): (&PartRange, &CL0Bounds),
    rows: &mut Rows,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    {
        let refs = refs_of(rows)?;
        if let Some(recs) = fused_records(rel, input, range.part_id, rows, run)? {
            let append =
                |_: &mut Rows, stored: &mut usize| append_refs_deleting(rel, range, &refs, bounds, &recs, stored);
            let done = store(rel, rows, false, append)?;
            if done != SIFT_L0_NO_ROOM {
                return Ok(Written { deletes: done == SIFT_L0_APPENDED, ..Written::as_slab(done) });
            }
        }
        let flush_cold = !input.bulk;
        let append =
            |_: &mut Rows, stored: &mut usize| append_refs(rel, range, &refs, bounds, input.spec, flush_cold, stored);
        Ok(Written::as_slab(store(rel, rows, false, append)?))
    }
}

/// The references to the rows of a heap, as a slab has them.
fn refs_of(rows: &Rows) -> Result<BudgetVec<u8>, SiftError> {
    let mut refs = BudgetVec::new(rows.budget())?;
    refs.reserve_exact(rows.len() * SIFT_L0_HREF_WIRE_SIZE)?;
    for (&tid, &xmin) in rows.tids().iter().zip(rows.xmins()) {
        let mut bytes = [0; SIFT_L0_HREF_WIRE_SIZE];
        L0HeapRef { block: (tid >> 16) as u32, offset: tid as u16, flags: 0, xmin }.encode(&mut bytes);
        refs.extend_from_slice(&bytes)?;
    }
    Ok(refs)
}

/// Writes the rows that heap references stand for, as many at a time as memory allows, and forgets the references of
/// those that are stored.
fn write_values_of_refs(
    rel: &HostRel,
    input: &WriteInput<'_>,
    staged: &mut StagedRows,
    at: usize,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    let part = &staged.parts()[at];
    let (range, bounds, count) = (part.range, part.bounds, part.rows.len());
    let mut all = Written::as_slab(SIFT_L0_APPENDED);
    while !staged.parts()[at].rows.is_empty() {
        let _scratch = ScratchTopCx::enter_current(c"sift stage heap values")?;
        let mut rows = new_rows(input.spec)?;
        let refs = &staged.parts()[at].rows;
        let next = stage_values(rel, input.spec, refs, sift_r3_stg_bulk_budget() as usize, &mut rows)?;
        let read = rows.len();
        let written: Result<Written, SiftError> = if read > 0 {
            write_values(rel, input, (&range, &bounds), &mut rows, run.filter(|_| next == count))
        } else {
            Ok(all)
        };
        if rows.is_empty() || rows.len() < read {
            staged.forget(at, next, rows.tids())?;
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

/// Writes the rows of part `at`, and with a few of them the deletes of `run`. Those that are stored leave the part, also
/// when an error follows.
pub(super) fn write_part_rows(
    rel: &HostRel,
    st: &mut CTxnStage,
    at: usize,
    run: Option<&DelRun>,
) -> Result<Written, SiftError> {
    {
        let source = st.row_source;
        let input = WriteInput { spec: &st.spec, dels: &st.dels, bulk: st.bulk_rows > 0 };
        let written = st.rows.write_part(at, |part| -> Result<Written, SiftError> {
            let (range, bounds, count) = (part.range, part.bounds, part.rows.len());
            if count == 0 {
                return Ok(Written::as_slab(SIFT_L0_APPENDED));
            }
            let mut written = Written::NOT_YET;
            if source != SIFT_STAGE_VALUES && count <= SIFT_L0_HEAPREF_BATCH_MAX {
                written = write_refs(rel, &input, (&range, &bounds), &mut part.rows, run)?;
            }
            if written.done == SIFT_L0_NO_ROOM && source != SIFT_STAGE_HEAP_REFS {
                written = write_values(rel, &input, (&range, &bounds), &mut part.rows, run)?;
            }
            Ok(written)
        })?;
        if written.done == SIFT_L0_NO_ROOM {
            write_values_of_refs(rel, &input, &mut st.rows, at, run)
        } else {
            Ok(written)
        }
    }
}

/// Writes the parts one by one, and stops with `false` when one of them has moved. `flushed` gets the partitions
/// written while a worker can maintain them.
fn write_parts(
    rel: &HostRel,
    st: &mut CTxnStage,
    at_end: bool,
    flushed: &mut Vec<PartRange>,
) -> Result<bool, SiftError> {
    {
        let maint = (crate::host::bindings().maint.sift_maint_here_available)();
        sift_r3_sf_phase_visit(0);
        for at in 0..st.rows.parts().len() {
            sift_pg_base::pg::check_interrupts()?;
            let part = &st.rows.parts()[at];
            let range = part.range;
            if part.rows.is_empty() {
                continue;
            }
            let run = if at_end {
                sift_r3_sf_phase_visit(1);
                Some(DelRun::find(&st.dels, None, &range)).filter(|run| !run.range.is_empty())
            } else {
                None
            };
            let written = write_part_rows(rel, st, at, run.as_ref())?;
            if written.done == SIFT_L0_MOVED {
                return Ok(false);
            }
            if let Some(run) = run.filter(|_| written.deletes) {
                count_deletes(run.range.len());
                st.dels.mark_written(run.range);
            }
            if maint {
                flushed.push(range);
            }
            renew_part(st, at)?;
        }
        Ok(true)
    }
}

fn drop_done_dels(st: &mut CTxnStage) -> Result<(), SiftError> {
    sift_r3_sf_phase_visit(3);
    Ok(st.dels.drop_written()?)
}

/// Moves the rows to the partitions they belong to now. After an error those that have not moved are where they were.
fn reroute(rel: &HostRel, st: &mut CTxnStage) -> Result<(), SiftError> {
    sift_r3_sf_phase_visit(4);
    st.routing.forget();
    let mut parts = st.rows.take();
    let moved = parts.iter_mut().try_for_each(|part| {
        let mut count = 0;
        let moved = move_rows(rel, st, part, &mut count);
        part.rows.drop_first(count);
        moved
    });
    let (left, empty): (Vec<_>, Vec<_>) = parts.into_iter().partition(|part| !part.rows.is_empty());
    left.into_iter().for_each(|part| st.rows.put_back(part));
    free_parts(empty);
    moved
}

/// Moves the rows of `part` one by one, and counts them: the pages of their wide values go with them.
fn move_rows(rel: &HostRel, st: &mut CTxnStage, part: &StagedPart, count: &mut usize) -> Result<(), SiftError> {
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
        st.rows.push(at, head, key, &rows.row(row))?;
        *count = row + 1;
        if *count == 1 && test_fails(c"stage_reroute") {
            return Err(SiftError::limit(
                "sift test: rows were moved in part (stage_reroute)",
                "Reset sift.test_dsm_fail.",
            ));
        }
    }
    Ok(())
}

/// Drops the rows that the same transaction deleted, and the deletes of these.
fn cancel_deleted(st: &mut CTxnStage) -> Result<(), SiftError> {
    if st.dels.is_empty() {
        return Ok(());
    }
    let (staged, dels) = (&mut st.rows, &mut st.dels);
    let mut tids = BudgetVec::new(staged.budget())?;
    tids.reserve_exact(dels.len())?;
    dels.iter().try_for_each(|del| tids.push(del.tid))?;
    tids.sort_unstable();
    let Some(hits) = staged.cancel(&tids)? else {
        return Ok(());
    };
    let is_hit = |tid: u64| tids.binary_search(&tid).is_ok_and(|at| hits[at]);
    dels.keep(|del| {
        let mut kept = *del;
        kept.is_update &= !is_hit(del.succ_tid);
        (!is_hit(del.tid)).then_some(kept)
    })?;
    Ok(())
}

/// Frees the pages of the wide values of the running subtransaction, whose rows end with it after an error. Those of
/// outer ones can still be written.
pub(super) fn give_back(rel: &HostRel, st: &mut CTxnStage) {
    {
        let running = pg::GetCurrentSubTransactionId();
        for at in 0..st.rows.parts().len() {
            let rows = &mut st.rows.part_mut(at).rows;
            release_wide(rel, rows, |rows, row| rows.subxids()[row] == running);
        }
        note_orphans(rel);
    }
}

/// Writes all rows a transaction holds back of a relation.
pub(super) fn write_stage(rel: &HostRel, st: &mut CTxnStage, at_end: bool) -> Result<(), SiftError> {
    {
        sift_r3_sf_phase_visit(2);
        if st.rows.parts().is_empty() {
            return Ok(());
        }
        if at_end {
            let top = top_xid()?;
            cancel_deleted(st)?;
            st.rows.set_xmin(top);
            st.dels.sort_by_key();
        }
        let mut flushed = Vec::new();
        let written = write_or_reroute(rel, st, at_end, &mut flushed);
        written.inspect_err(|_| give_back(rel, st))?;
        free_parts(st.rows.take());
        note_flushes(rel, &flushed)?;
        if at_end {
            drop_done_dels(st)?;
            reindex(&mut st.dels)?;
        }
        Ok(())
    }
}

fn write_or_reroute(
    rel: &HostRel,
    st: &mut CTxnStage,
    at_end: bool,
    flushed: &mut Vec<PartRange>,
) -> Result<(), SiftError> {
    {
        if write_parts(rel, st, at_end, flushed)? {
            return Ok(());
        }
        if at_end {
            drop_done_dels(st)?;
        }
        let _lock = split_lock(rel).hold(LockMode::SHARE)?;
        reroute(rel, st)?;
        if write_parts(rel, st, at_end, flushed)? {
            return Ok(());
        }
        let name = crate::f2::manifest::mf::state::rel_name_str(rel);
        Err(corrupt_err(format!(
            "sift index \"{name}\": partition ownership changed while splits and merges were locked out"
        )))
    }
}

fn note_flushes(rel: &HostRel, flushed: &[PartRange]) -> Result<(), SiftError> {
    unsafe {
        if flushed.is_empty() {
            return Ok(());
        }
        let mut entries = Vec::with_capacity(flushed.len());
        for part in flushed {
            let (found, _, entry) = mf_find_entry_inner(rel, part.part_id, part.key_lo.as_ptr())?;
            if found {
                entries.push(entry);
            }
        }
        calls::note_flushes(rel, &entries)
    }
}
