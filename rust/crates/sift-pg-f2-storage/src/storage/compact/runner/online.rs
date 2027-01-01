use crate::f2::manifest::mf::io::CSiftManifestEdit;
use crate::f2::storage::abi::SIFT_BOUND_BYTES;
use crate::f2::storage::abi::base::{pg_free, sift_f2d_current_mcxt};
use crate::f2::storage::abi::structs::{CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::epoch::bounds_hold;
use crate::f2::storage::compact::exec::CSiftCompactDeletes;
use crate::f2::storage::compact::job::{CompactFold, CompactJob, Inputs};
use crate::f2::storage::compact::runner::adopt_api::{
    sift_compact_adopt_deletes, sift_compact_collect_meanwhile, sift_compact_collect_settled_dead,
    sift_compact_collect_unsettled_dead,
};
use crate::f2::storage::compact::runner::part_io::{sift_compact_preagg_slack, sift_compact_release_outputs};
use crate::f2::storage::compact::runner::pg_try::{
    CSiftCompactIn, McxtOwnedGuard, SIFT_F2_LINEAGE_LOCK_BLKNO, SIFT_F2_SPLIT_LOCK_BLKNO, pg_try, pg_try_void,
    sift_f2c_compact_visit, sift_f2c_page_lock, sift_f2c_page_unlock, sift_maint_par_commit_lock,
    sift_maint_par_commit_unlock,
};
use crate::f2::storage::compact::runner::xform_lineage_api::sift_transform_inline_ok;
use crate::f2::storage::compact::runner::xform_log_api::{
    sift_transform_commit, sift_transform_dep_hint_begin, sift_transform_dep_hint_end, sift_transform_needed,
};
use crate::f2::storage::compact::runner::{InputSource, sift_compact_read_inputs};
use crate::f2::storage::compact::sink::*;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::compact::xform::log::CSiftTransformPrepared;
use crate::f2::storage::l0::delvec::api::{sift_dv_extents_push, sift_dv_read, sift_dv_stream_len};
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::host::CSiftLineageFoldBuf;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_compact::sink::SettledRows;
use sift_f2_compact::write_outputs::{Deletes, OnlineHost, OnlinePlan};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{LockMode, PartLock, PgMcxtGuard, xact};
use sift_pg_base::zero::FromZeros;
use sift_pg_core::sys::common::CFullTransactionId;

/// The transform of one compaction, logged but not yet committed (`SiftLineagePrepared`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct LineagePrepared {
    active: bool,
    _pad: [u8; 7],
    transform: CSiftTransformPrepared,
}
sift_pg_base::from_zeros!(LineagePrepared);
const _: () = assert!(size_of::<LineagePrepared>() == 80);

/// The derived data of the table; drop ends the view.
pub(crate) struct DerivedView(pub CDerivedListBuildView);

impl DerivedView {
    pub(crate) fn none() -> Self {
        Self(FromZeros::new_zeroed())
    }
}

impl Drop for DerivedView {
    fn drop(&mut self) {
        // SAFETY: the view is empty or came from `sift_derived_list_prepare`.
        unsafe { sift_derived_list_view_end((&raw mut self.0).cast()) };
    }
}

/// What a compaction holds until its commit is done.
#[derive(Debug)]
pub(crate) struct CompactLocks {
    split: bool,
    lineage: bool,
    partition: bool,
    /// The interrupt holdoff count from before the lock.
    commit: Option<u32>,
    dep_hint: bool,
    bridge_slot: c_int,
    pub committed: bool,
}

impl Default for CompactLocks {
    fn default() -> Self {
        Self {
            split: false,
            lineage: false,
            partition: false,
            commit: None,
            dep_hint: false,
            bridge_slot: -1,
            committed: false,
        }
    }
}

/// Releases what a compaction holds and the lock of the partition that its caller took.
pub(crate) struct OnlineLocks<'a> {
    rel: &'a HostRel,
    part_id: u32,
    pub held: &'a mut CompactLocks,
}

impl<'a> OnlineLocks<'a> {
    /// # Safety
    /// The caller holds the compaction lock of the partition, which the drop releases.
    pub(crate) unsafe fn new(rel: &'a HostRel, part_id: u32, held: &'a mut CompactLocks) -> Self {
        Self { rel, part_id, held }
    }
}

impl Drop for OnlineLocks<'_> {
    fn drop(&mut self) {
        let Self { rel, part_id, held } = self;
        // SAFETY: each lock is released only when it was taken.
        unsafe {
            if let Some(holdoff) = held.commit {
                sift_maint_par_commit_unlock(holdoff);
            }
            if held.dep_hint {
                sift_transform_dep_hint_end();
            }
            (crate::host::bindings().scope.sift_f2s_bridge_finish)(held.bridge_slot, held.committed);
            if held.partition {
                PartLock::Change.of(rel, u64::from(*part_id)).release(LockMode::EXCLUSIVE);
            }
            if held.lineage {
                sift_f2c_page_unlock(rel, SIFT_F2_LINEAGE_LOCK_BLKNO);
            }
            if held.split {
                sift_f2c_page_unlock(rel, SIFT_F2_SPLIT_LOCK_BLKNO);
            }
            PartLock::Compact.of(rel, u64::from(*part_id)).release(LockMode::EXCLUSIVE);
        }
    }
}

/// The parts of a partition that a compaction replaces, and the horizon it works with.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Target<'a> {
    pub key_lo: &'a [u8; SIFT_BOUND_BYTES],
    pub gens: &'a [u64],
    pub horizon: u64,
}

/// The state of a compaction that replaces parts in the manifest.
pub(crate) struct OnlineRun<'a> {
    target: Target<'a>,
    asked: OnlinePlan,
    /// Whether the scopes must see the replacement as one.
    bridged: bool,
    entry: CSiftPartitionEntry,
    edit: CSiftManifestEdit,
    /// The parts in the manifest at the commit.
    parts: &'a [CSiftPartDesc],
    unsettled: CSiftCompactDeletes,
    meanwhile: CSiftCompactDeletes,
    fold_buf: Option<&'a mut CSiftLineageFoldBuf>,
    draft: Option<&'a mut CSiftTransformDraft>,
    lineage: &'a mut LineagePrepared,
    held: &'a mut CompactLocks,
}

impl<'a> OnlineRun<'a> {
    pub(crate) fn new(
        target: Target<'a>,
        asked: OnlinePlan,
        bridged: bool,
        fold_buf: &'a mut CSiftLineageFoldBuf,
        draft: &'a mut CSiftTransformDraft,
        lineage: &'a mut LineagePrepared,
        held: &'a mut CompactLocks,
    ) -> Self {
        Self {
            target,
            asked,
            bridged,
            entry: FromZeros::new_zeroed(),
            edit: FromZeros::new_zeroed(),
            parts: &[],
            unsettled: FromZeros::new_zeroed(),
            meanwhile: FromZeros::new_zeroed(),
            fold_buf: Some(fold_buf),
            draft: Some(draft),
            lineage,
            held,
        }
    }

    fn deletes(&mut self, of: Deletes) -> &mut CSiftCompactDeletes {
        match of {
            Deletes::Unsettled => &mut self.unsettled,
            Deletes::Meanwhile => &mut self.meanwhile,
        }
    }
}

impl<'a> PgCompact<'a> {
    fn online(&mut self) -> Result<(&mut CompactJob<'a>, &mut OnlineRun<'a>), SiftError> {
        let run = self.online.as_mut().ok_or_else(|| SiftError::invariant("online state required"))?;
        Ok((&mut self.job, run))
    }

    fn collect_dead_rows(&mut self, input: usize, settled: &SettledRows, to: Deletes) -> Result<(), SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { rel, part_id, inputs, horizon, fold, .. } = job;
        let (desc, dead, ngranules) = (inputs.desc(input), inputs.dead(input), inputs.ngranules(input));
        let mut table = inputs.settled(input).to_vec();
        table.resize(ngranules as usize, ptr::null());
        for (g, words) in settled.granules(input) {
            table[g as usize] = words.as_ptr();
        }
        let (table, grows) = (table.as_ptr(), inputs.granule_rows(input));
        let row_tids = if fold.is_none() { None } else { sift_f2c_fold_row_tids_fn() };
        let (fold, deletes) = (fold.as_ptr(), run.deletes(to));
        // SAFETY: the tables have an entry for each granule of the part, and a bitmap a bit for each of its rows.
        pg_try_void(|| unsafe {
            match to {
                Deletes::Unsettled => sift_compact_collect_unsettled_dead(
                    rel,
                    *part_id,
                    desc,
                    ngranules,
                    grows,
                    dead.all.cast(),
                    table,
                    ptr::from_mut(*horizon).cast(),
                    row_tids,
                    fold,
                    deletes,
                ),
                Deletes::Meanwhile => sift_compact_collect_settled_dead(
                    rel, *part_id, desc, ngranules, grows, table, row_tids, fold, deletes,
                ),
            }
        })
    }

    fn lock_page(&mut self, block: u32, nowait: bool) -> Result<bool, SiftError> {
        let rel = self.job.rel;
        // SAFETY: the relation is open.
        pg_try(|| unsafe { sift_f2c_page_lock(rel, block, nowait) })
    }
}

impl OnlineHost for PgCompact<'_> {
    fn prepare_online(&mut self) -> Result<OnlinePlan, SiftError> {
        sift_f2c_compact_visit(37);
        let (job, run) = self.online()?;
        let (rel, part_id, Target { key_lo, gens, horizon }) = (job.rel, job.part_id, run.target);
        let n = gens.len() as c_int;
        let (mut fold_buf, mut draft) = (run.fold_buf.take(), run.draft.take());
        // SAFETY: what this makes lives in the current context, which outlives the compaction.
        let found = pg_try(|| unsafe {
            run.bridged |= (crate::host::bindings().scope.sift_f2s_bridge_needed)(rel.as_ptr());
            let traced = run.bridged || sift_transform_needed(rel);
            sift_f2c_edit_init_online(
                &mut run.edit,
                part_id,
                key_lo.as_ptr(),
                gens.as_ptr(),
                n,
                sift_f2_spec_key_sig(job.spec),
            );
            (crate::host::bindings().crt.sift_xid_horizon_init)(job.horizon, CFullTransactionId { value: horizon });
            sift_fsm_meta_pool_drain(rel);
            sift_col_meta_maybe_upgrade_24(rel.as_ptr());
            if !sift_manifest_find_entry(rel, part_id, key_lo.as_ptr(), (&raw mut run.entry).cast()) {
                return None;
            }
            job.asked.bounds_hold = (run.entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0
                || bounds_hold(job.cut, sift_f2c_col_delta_anchor_flags(rel.as_ptr(), &run.entry));
            let mut nparts: c_int = 0;
            let parts = sift_manifest_read_parts(rel.as_ptr(), &run.entry, &mut nparts);
            let manifest = sift_pg_base::guard::opt_slice(parts.cast(), nparts.max(0) as usize);
            let inputs = super::pg_try::run_pg_call_out(rel.as_ptr(), ptr::null_mut(), || {
                sift_compact_read_inputs(rel, part_id, InputSource::Manifest(manifest, gens), job.horizon)
            });
            job.inputs = Inputs::new(inputs, n);
            let inputs = &job.inputs;
            if let Some(draft) = draft.as_deref_mut() {
                let first = inputs.as_ptr().cast();
                draft.inline_ok = traced
                    && !inputs.any_unsettled()
                    && sift_transform_inline_ok(rel, run.bridged, first, size_of::<CSiftCompactIn>(), n);
            }
            let packed = inputs.descs().any(|d| d.flags & sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT as u16 != 0);
            if packed {
                sift_manifest_require_owners(rel.as_ptr());
            }
            job.fold = CompactFold::new(sift_f2c_fold_open(
                rel.as_ptr(),
                &run.entry,
                parts,
                nparts,
                gens.as_ptr(),
                n,
                horizon,
            ));
            job.asked.slack = sift_compact_preagg_slack(manifest, gens);
            pg_free(parts);
            if let Some(view) = job.derived.as_deref_mut() {
                *view = (crate::host::bindings().preagg.sift_derived_list_prepare)(rel.as_ptr());
            }
            if let Some(buf) = fold_buf.as_deref_mut() {
                buf.cx = sift_f2d_current_mcxt();
            }
            Some((packed, traced))
        })?;
        let Some((packed, traced)) = found else {
            return Err(SiftError::invalid(format!("sift: partition {part_id} is not in the manifest")));
        };
        job.fold_buf = fold_buf.filter(|_| run.bridged);
        job.draft = draft.filter(|_| traced);
        let unsettled = (0..job.inputs.len()).map(|i| job.inputs.dead(i).unsettled).collect();
        Ok(OnlinePlan { unsettled, packed, ..run.asked.clone() })
    }
    fn outputs(&self) -> usize {
        self.job.outputs.len()
    }
    fn prepare_fold(&mut self) -> Result<(), SiftError> {
        let derived = self.job.derived_ptr();
        let (job, run) = self.online()?;
        let CompactJob { part_id, outputs, fold, .. } = job;
        let (out, nout) = (outputs.as_slice().as_ptr(), outputs.len() as c_int);
        // SAFETY: the parts that read the view are written, and the fold is open.
        pg_try_void(|| unsafe {
            if !derived.is_null() {
                sift_derived_list_view_end(derived.cast());
            }
            if !fold.is_none() {
                sift_f2c_fold_prepare(fold.as_ptr(), *part_id, run.target.key_lo.as_ptr(), out, nout);
            }
        })
    }
    fn collect_unsettled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collect_dead_rows(input, settled, Deletes::Unsettled)
    }
    fn collect_settled(&mut self, input: usize, settled: &SettledRows) -> Result<(), SiftError> {
        self.collect_dead_rows(input, settled, Deletes::Meanwhile)
    }
    fn adopt(&mut self, deletes: Deletes) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { rel, part_id, outputs, .. } = job;
        let of = run.deletes(deletes);
        if of.n == 0 {
            return Ok(true);
        }
        let (out, nout) = (outputs.as_mut_slice().as_mut_ptr(), outputs.len() as c_int);
        // SAFETY: the outputs are parts just written.
        pg_try(|| unsafe {
            let adopted = sift_compact_adopt_deletes(rel, *part_id, of, out, nout);
            pg_free(of.recs);
            adopted
        })
    }
    fn test_gates(&mut self) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        let (job, run) = self.online()?;
        // SAFETY: stop points and a delete for tests; the inputs are live.
        pg_try_void(|| unsafe {
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_compact();
            #[cfg(feature = "testing")]
            if sift_f2c_test_compact_delete_pending() {
                crate::f2::storage::compact::runner::adopt_api::sift_compact_test_delete_meanwhile(
                    job.rel,
                    job.part_id,
                    run.target.key_lo.as_ptr(),
                    job.inputs.desc(0),
                    job.spec,
                );
            }
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_release();
        })
    }
    fn wants_lineage(&mut self, did_join: bool, any_unsettled: bool) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        Ok(job
            .draft
            .as_ref()
            .is_some_and(|draft| !draft.embedded && (run.bridged || draft.populated || did_join || any_unsettled)))
    }
    fn lock_split(&mut self) -> Result<bool, SiftError> {
        let locked = self.lock_page(SIFT_F2_SPLIT_LOCK_BLKNO, true)?;
        self.online()?.1.held.split = locked;
        Ok(locked)
    }
    fn lock_lineage(&mut self) -> Result<bool, SiftError> {
        let locked =
            self.lock_page(SIFT_F2_LINEAGE_LOCK_BLKNO, (crate::host::bindings().maint.sift_maint_step_active)())?;
        self.online()?.1.held.lineage = locked;
        Ok(locked)
    }
    fn lock_partition(&mut self) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        let lock = PartLock::Change.of(job.rel, job.part_id);
        run.held.partition = if (crate::host::bindings().maint.sift_maint_step_active)() {
            lock.try_acquire(LockMode::EXCLUSIVE)?
        } else {
            lock.acquire(LockMode::EXCLUSIVE)?;
            true
        };
        Ok(run.held.partition)
    }
    fn begin_commit(&mut self) -> Result<(), SiftError> {
        let (job, run) = self.online()?;
        let (rel, held) = (job.rel, &mut *run.held);
        // SAFETY: the locks of the pages are held.
        pg_try_void(|| unsafe {
            if held.lineage {
                sift_transform_dep_hint_begin(rel);
                held.dep_hint = true;
            }
            if held.split || held.lineage {
                let holdoff = xact::interrupt_holdoff_count();
                held.commit = sift_maint_par_commit_lock().then_some(holdoff);
            }
        })
    }
    fn reread_parts(&mut self) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        let (rel, part_id, key_lo, entry) = (job.rel, job.part_id, run.target.key_lo.as_ptr(), &raw mut run.entry);
        // SAFETY: the parts live in the current context, which outlives the compaction.
        let parts = pg_try(|| unsafe {
            if !sift_manifest_find_entry(rel, part_id, key_lo, entry.cast()) {
                return None;
            }
            let mut n = 0;
            let parts = sift_manifest_read_parts(rel.as_ptr(), entry, &mut n);
            (!parts.is_null()).then(|| opt_slice(parts, n.max(0) as usize))
        })?;
        run.parts = parts.unwrap_or_default();
        Ok(parts.is_some())
    }
    fn recheck_input(&mut self, input: usize) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { rel, part_id, inputs, fold, .. } = job;
        let (rel, part_id, fold) = (*rel, *part_id as u32, fold.as_ptr());
        let (was, dead, grows) = (inputs.desc(input), inputs.dead(input), inputs.granule_rows(input));
        let of_input = |d: &&CSiftPartDesc| d.part_gen == run.target.gens[input];
        let Some(now) = run.parts.iter().find(of_input).filter(|now| now.header_blk == was.header_blk) else {
            return Ok(false);
        };
        let replaced = (now.dv_gen, now.dv_blk) != (was.dv_gen, was.dv_blk);
        // SAFETY: the block begins the deletion vector of the part.
        let grown = |blk| pg_try(|| unsafe { sift_dv_stream_len(rel, blk) }).map(|len| len != dead.stream_len);
        if replaced || (now.dv_blk != INVALID_BLOCK_NUMBER && grown(now.dv_blk)?) {
            let deletes = &mut run.meanwhile;
            // SAFETY: the vectors have an entry for each granule of the part.
            unsafe {
                let caller = sift_f2d_current_mcxt();
                let scratch = pg_try(|| sift_mem_allocset_create(caller, c"sift compact vector".as_ptr()))?;
                let scratch = McxtOwnedGuard::new(scratch, false);
                let vector = pg_try(|| {
                    let _cx = PgMcxtGuard::switch(scratch.cx());
                    sift_dv_read(rel.as_ptr(), ptr::from_ref(now).cast(), part_id, grows)
                })?;
                pg_try_void(|| {
                    let committed = dead.committed.cast();
                    sift_compact_collect_meanwhile(rel, part_id, was, committed, vector.cast(), fold, deletes);
                })?;
            }
        }
        inputs.set_desc(input, *now);
        Ok(true)
    }
    fn promote_and_release(&mut self) -> Result<(), SiftError> {
        let CompactJob { rel, inputs, outputs, released, res, .. } = &mut self.job;
        let level = outputs.as_slice().first().map(|d| d.level);
        res.promoted = level.is_some_and(|level| inputs.descs().all(|d| level > d.level));
        let (ext, next) = released.variables();
        // SAFETY: the list is that of the compaction.
        pg_try_void(|| unsafe {
            for desc in inputs.descs() {
                sift_dv_extents_push(rel, ptr::from_ref(desc).cast(), ext, next);
            }
        })
    }
    fn commit_fold(&mut self) -> Result<bool, SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { outputs, released, res, fold, .. } = job;
        if fold.is_none() {
            return Ok(true);
        }
        let (parts, nparts) = (run.parts.as_ptr(), run.parts.len() as c_int);
        let (out, nout, (ext, next)) = (outputs.as_slice().as_ptr(), outputs.len() as c_int, released.variables());
        // SAFETY: the fold is open, and the list is that of the compaction.
        pg_try(|| unsafe {
            sift_f2c_fold_commit(
                fold.as_ptr(),
                &run.entry,
                parts,
                nparts,
                out,
                nout,
                (&raw mut run.edit).cast(),
                &mut *ext,
                &mut *next,
                &mut res.stripped,
            )
        })
    }
    fn publish(&mut self, lineage: bool, granules_preserved: bool) -> Result<(), SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { rel, part_id, inputs, outputs, released, res, fold, fold_buf, draft, plan, .. } = job;
        let (rel, part_id) = (*rel, *part_id);
        let (old, stride, nold) = (inputs.as_ptr(), size_of::<CSiftCompactIn>(), inputs.len() as c_int);
        let (out, nout, (ext, next)) = (outputs.as_slice().as_ptr(), outputs.len() as c_int, released.variables());
        res.nparts_out = nout;
        // SAFETY: the edit, the lists and the prepared transform stay until the commit is done.
        pg_try_void(|| unsafe {
            sift_f2c_edit_set_publish(&mut run.edit, out, nout, *ext, *next, &mut run.held.committed);
            let _ = (crate::host::bindings().crt.sift_wal_snapshot_conflict)(
                rel.as_ptr(),
                INVALID_BLOCK_NUMBER,
                res.stripped,
            );
            if let Some(draft) = draft.as_deref_mut().filter(|_| lineage) {
                (crate::host::bindings().scope.sift_f2s_lineage_attach_run)(
                    rel.as_ptr(),
                    part_id,
                    ptr::from_mut(draft).cast(),
                    old.cast(),
                    stride,
                    nold,
                    out.cast(),
                    nout,
                    granules_preserved,
                    res.dead_dropped,
                    res.aborted_dropped,
                    plan.folding,
                    fold_buf.as_deref().map_or(ptr::null(), ptr::from_ref),
                    ptr::from_mut(run.lineage).cast(),
                    (&raw mut run.edit).cast(),
                    ext.cast(),
                    next,
                );
                if run.bridged {
                    run.held.bridge_slot = (crate::host::bindings().scope.sift_f2s_bridge_begin)(
                        rel.as_ptr(),
                        part_id,
                        old.cast(),
                        stride,
                        nold,
                        out.cast(),
                        nout,
                    );
                }
            }
            let _ = sift_manifest_commit(rel.as_ptr(), &run.edit);
            sift_transform_commit(rel, &mut run.lineage.transform);
            crate::storage::compact::runner::f2cv_op::sift_f2c_gate_fold(!fold.is_none());
        })
    }
    fn abandon(&mut self) -> Result<(), SiftError> {
        let (job, run) = self.online()?;
        let CompactJob { rel, part_id, outputs, fold, .. } = job;
        let (rel, part_id) = (*rel, *part_id);
        let (out, nout) = (outputs.as_mut_slice().as_mut_ptr(), outputs.len() as c_int);
        outputs.truncate(0);
        let fold = core::mem::replace(fold, CompactFold::NONE);
        // SAFETY: nothing of the compaction was published.
        pg_try_void(|| unsafe {
            sift_f2s_lineage_abort(rel.as_ptr(), ptr::from_mut(run.lineage).cast());
            if !fold.is_none() {
                sift_f2c_fold_finish(fold.as_ptr(), false, xact::interrupt_holdoff_count());
            }
            sift_compact_release_outputs(rel.as_ptr(), part_id, out.cast(), nout);
        })
    }
}
