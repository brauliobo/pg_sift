//! One VACUUM of a Format 2 table, from its first to its last step.

use super::dead::VacuumRows;
use super::oldest::{Oldest, frozen_xid};
use super::source::{EntryParts, HorizonCache, PinnedPart};
use super::spool::log;
use super::{Partitions, SettleLimits, VacuumTable, cutoff, maintenance_memory, pace_pay, settle, step_spent};
use crate::f2::vm::{orphan_prep, vacuum_map};
use crate::host::{
    TableTrace, sift_col_meta_note_ok, sift_del_bulk, sift_dv_consolidate, sift_f2_pace_reset, sift_f2_pin_cache_off,
    sift_f2_say_table_vacuum, sift_f2_scope_refresh, sift_f2_table_trace_begin, sift_f2_tail_relocate_ex,
    sift_f2_tier_maintain, sift_f2d_read_next_fxid, sift_f2s_bridge_prune, sift_fsm_reclaim,
    sift_fsm_reclaim_exclusive, sift_fsm_stats_fast, sift_fsm_tail_shrink, sift_horizon_vacuum_read_begin,
    sift_horizon_vacuum_read_end, sift_l0_slab_flush, sift_l0_slab_rows, sift_lease_gen_cursor,
    sift_maint_rel_vacuum_begin, sift_maint_rel_vacuum_end, sift_maint_standby_streams, sift_maint_step_active,
    sift_maint_step_begin, sift_maint_step_end, sift_maint_window, sift_mem_trim_os, sift_pacer_note_lock_yield,
    sift_r3_host_maint_is_autovacuum, sift_r3_stage_flush, sift_standby_safe_horizon, sift_tbl_vm_fractions,
    sift_vacuum_rewrite_budget, sift_vacuum_say_deferred, sift_worker_paced,
};
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::{file_locator, sift_f2_pg_gate, sift_f2_pg_phase_visit_tbl};
use crate::lock::api::sift_tbl_rowlock_vacuum_mxid;
use crate::lock::tier1::sift_tbl_rowlock_clear_lockers;
use crate::types::CSiftMaintWindow;
use core::ffi::c_int;
use core::{mem, ptr};
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::{SIFT_JOB_VACUUM, SIFT_PT_PEND_DEL};
use sift_pg_base::pg::externs::sift_fsm_scanned_here;
use sift_pg_base::pg::vacuum::{
    COUNTS_FROZEN_PAGES, VacuumGoal, VacuumIndexes, VacuumOptions, VacuumPhase, VacuumProgress, VacuumRel, VacuumStats,
    VacuumStrategy, set_failsafe, vacuum_delay,
};
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, PgMemCtx, check_interrupts, guard, pg_entry};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::compress::sift_colz_thread_fini;
use sift_pg_sys::pg;
use sift_shm::RelFileLocator;
use sift_table_am::f2_vac_orch::{
    F2VacFullHost, VacRelstatsCurrent, VacRelstatsNew, VacRunInit, run_vac_full, vac_relstats_dirty,
    vac_should_flush_l0,
};
use sift_table_am::vm_sweep::{VmOrphanSeen, VmVacuumOpts};

/// Fewer rows than this wait in the slab for the next VACUUM.
const FLUSH_ROWS: u64 = 2048;
const PROGRESS_STEPS: i32 = 1024;
const GATE_CHECKPOINT: c_int = 146;
const PHASE_BEGIN: c_int = 3;
const PHASE_INDEXES_DONE: c_int = 4;

#[pg_entry(export, relation = rel)]
fn sift_rs_f2_vacuum_entry(
    rel: VacuumRel<'_>,
    options: VacuumOptions<'_>,
    strategy: VacuumStrategy<'_>,
    explicit: bool,
) -> Result<(), PgError> {
    visit(PHASE_BEGIN)?;
    let (mut vacuum, init) = Vacuum::begin(rel.with_strategy(strategy), options, explicit)?;
    vacuum.held.succeeded = run_vac_full(&mut vacuum, init)?;
    vacuum.run.partitions.close()
}

fn visit(phase: c_int) -> Result<(), PgError> {
    sift_f2_pg_phase_visit_tbl(phase).map_err(Into::into)
}

/// What this backend told the maintenance scheduler and its caches. Taken back however the VACUUM ends.
#[derive(Debug)]
struct VacuumHeld {
    relid: u32,
    step: bool,
    announced: bool,
    succeeded: bool,
}

impl VacuumHeld {
    fn begin(relid: u32) -> Result<Self, PgError> {
        unsafe {
            let mut held = Self { relid, step: false, announced: false, succeeded: false };
            // SAFETY: reads the state of this backend.
            held.step = guard(|| sift_r3_host_maint_is_autovacuum())? && sift_maint_step_begin();
            // SAFETY: the calling backend runs the VACUUM.
            guard(|| sift_f2_pin_cache_off(true))?;
            held.announced = guard(|| sift_maint_rel_vacuum_begin(relid, true))?;
            Ok(held)
        }
    }
}

impl Drop for VacuumHeld {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: each call takes back what `begin` did, once.
            warn(guard(|| sift_f2_pin_cache_off(false)));
            if self.announced {
                warn(guard(|| sift_maint_rel_vacuum_end(self.relid, self.succeeded, false)));
            }
            if self.step {
                sift_maint_step_end();
                sift_f2_pace_reset();
            }
            sift_mem_trim_os();
        }
    }
}

/// Reports an error that a destructor cannot return.
fn warn(result: Result<(), PgError>) {
    if let Err(error) = result {
        let error = SiftError::from(error);
        sift_pg_base::kept::keep_err(log(pg::WARNING, &format!("sift table vacuum: cleanup failed: {error}")));
    }
}

/// Keeps the rows that this VACUUM still reads from being recycled by others.
#[derive(Debug)]
struct VacuumReadHold<'a>(VacuumRel<'a>);

impl<'a> VacuumReadHold<'a> {
    fn begin(rel: VacuumRel<'a>) -> Result<Self, PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { sift_horizon_vacuum_read_begin(rel.as_raw()) })?;
        Ok(Self(rel))
    }
}

impl Drop for VacuumReadHold<'_> {
    fn drop(&mut self) {
        // SAFETY: the table is open, and `begin` took the hold.
        warn(guard(|| unsafe { sift_horizon_vacuum_read_end(self.0.as_raw()) }));
    }
}

#[derive(Debug)]
struct Vacuum<'a> {
    /// Emptied after each partition.
    scratch: PgMemCtx<'a>,
    run: VacuumRun<'a>,
    reading: Option<VacuumReadHold<'a>>,
    held: VacuumHeld,
}

#[derive(Debug)]
struct VacuumRun<'a> {
    table: VacuumTable<'a>,
    explicit: bool,
    goal: VacuumGoal,
    limits: SettleLimits,
    /// The freeze limit of PostgreSQL, and `relfrozenxid` when the VACUUM began.
    freeze: u64,
    frozen: u64,
    truncate: bool,
    /// The version of the manifest and its next part when the VACUUM began.
    version: u64,
    next_part: u64,
    started: i64,
    trace: Option<TableTrace>,
    rewrite_budget: u64,
    partitions: Partitions,
    window: Option<Box<CSiftMaintWindow>>,
    dead: VacuumRows<'a>,
    progress: VacuumProgress,
    parts_done: i32,
    doubted: bool,
    orphans: VmOrphanSeen,
    /// Whether the entries without a row are gone from the indexes, and whether some entries had to stay.
    orphans_gone: bool,
    entries_left: bool,
}

impl<'a> Vacuum<'a> {
    fn begin(rel: VacuumRel<'a>, options: VacuumOptions<'_>, explicit: bool) -> Result<(Self, VacRunInit), PgError> {
        unsafe {
            let table = VacuumTable::open(rel)?;
            // SAFETY: PostgreSQL calls VACUUM in a context that outlives the command.
            let home = McxtRef::from_raw(ptr::null_mut());
            let goal = rel.goal(options)?;
            let next = sift_f2d_read_next_fxid();
            let raw = cutoff(next, goal.oldest_xmin);
            // SAFETY: the table is open.
            let safe =
                if goal.aggressive { raw } else { guard(|| sift_standby_safe_horizon(Some(rel.handle()), false))? };
            let (horizon, freeze, frozen) = (safe.min(raw), cutoff(next, goal.freeze_limit), frozen_xid(rel));
            let target = if goal.aggressive { horizon } else { freeze.max(frozen.min(horizon)) };
            let skip_indexes = goal.failsafe || goal.skip_indexes;
            let limits = SettleLimits { horizon, raw, target, aggressive: goal.aggressive };
            let meta = table.meta()?;
            let file = file_locator(rel.handle());
            let file = RelFileLocator { spc_oid: file.spc_oid, db_oid: file.db_oid, rel_number: file.rel_number };
            let started = sift_pg_sys::pg::GetCurrentTimestamp();
            let leased = sift_lease_gen_cursor(&file)?;

            set_failsafe(goal.failsafe, sift_worker_paced())?;
            let held = VacuumHeld::begin(rel.id())?;
            let mut progress = VacuumProgress::begin(rel, maintenance_memory(1));
            // SAFETY: the table is open.
            let trace = goal.verbose.then(|| guard(|| sift_f2_table_trace_begin(rel.handle()))).transpose()?;
            let trace = trace.transpose()?;
            let indexes = if skip_indexes { VacuumIndexes::none(rel, home) } else { VacuumIndexes::open(rel, home)? };
            let reading = Some(VacuumReadHold::begin(rel)?);
            // SAFETY: the table is open.
            guard(|| sift_r3_stage_flush(sift_pg_base::pg::held(rel.as_raw())))??;
            let partitions = Partitions::read(rel)?;
            progress.set_blocks(rel.blocks()?);
            let run = VacuumRun {
                table,
                explicit,
                goal: VacuumGoal { skip_indexes, ..goal },
                limits,
                freeze,
                frozen,
                truncate: !goal.failsafe && goal.truncate && table.store().opts.vacuum_truncate,
                version: meta.manifest_version,
                next_part: meta.next_gen.min(leased),
                started,
                trace,
                rewrite_budget: sift_vacuum_rewrite_budget(goal.aggressive),
                window: (explicit && partitions.len() > 1).then(|| Self::window(table, &limits)).transpose()?,
                dead: VacuumRows::new(rel, indexes, skip_indexes, partitions.len(), maintenance_memory(1)),
                partitions,
                progress,
                parts_done: 0,
                doubted: false,
                orphans: VmOrphanSeen::default(),
                orphans_gone: false,
                entries_left: false,
            };
            let init = VacRunInit {
                nparts: run.partitions.len(),
                old_fx: horizon,
                rewrite_budget: run.rewrite_budget,
                use_window: run.window.is_some(),
            };
            Ok((Self { scratch: PgMemCtx::growing(home, c"sift table vacuum partition")?, run, reading, held }, init))
        }
    }

    fn window(table: VacuumTable<'_>, limits: &SettleLimits) -> Result<Box<CSiftMaintWindow>, PgError> {
        let mut window = Box::new(CSiftMaintWindow::new_zeroed());
        window.horizon = limits.horizon;
        window.raw = limits.raw;
        window.target = limits.target;
        window.aggressive = limits.aggressive;
        window.cut = table.cut()?;
        Ok(window)
    }

    /// Runs one step with memory that is free again after it.
    fn step<T>(&mut self, body: impl FnOnce(&mut VacuumRun<'a>) -> Result<T, PgError>) -> Result<T, PgError> {
        let done = self.scratch.mcxt().switch(|| body(&mut self.run))?;
        self.scratch.reset()?;
        Ok(done)
    }
}

impl<'a> VacuumRun<'a> {
    /// Moves the rows and deletes of a partition that are old enough into parts, and finds its dead rows.
    fn collect(&mut self, at: i32) -> Result<(), PgError> {
        let candidate = self.partitions.get(at)?;
        vacuum_delay()?;
        let folded = self.flush(&candidate)?;
        let Some(entry) = self.table.entry(&candidate)? else { return Ok(()) };
        let mut parts = EntryParts::open(self.table, entry)?;
        while !step_spent()
            && let Some(page) = parts.next()?
        {
            for part in page {
                if step_spent() {
                    break;
                }
                if !self.dead.indexes.is_empty()
                    && (part.ndead > 0 || u32::from(part.flags) & SIFT_PART_FLAG_UNFROZEN != 0)
                {
                    self.collect_dead(entry.part_id, part)?;
                }
                self.parts_done += 1;
                self.report_scanned(0);
            }
        }
        if folded && !step_spent() {
            self.dead.searched(at);
        }
        parts.close()
    }

    /// `steps` tells how far the current part is.
    fn report_scanned(&self, steps: i32) {
        let total = self.partitions.parts() * PROGRESS_STEPS;
        self.progress.scanned((self.parts_done * PROGRESS_STEPS + steps).min(total), total);
    }

    /// Returns whether the parts have every delete that is old enough. A flush or a fold does nothing while another
    /// session is at it.
    fn flush(&self, candidate: &SiftPartitionEntry) -> Result<bool, PgError> {
        let SettleLimits { horizon, raw, aggressive, .. } = self.limits;
        let (rel, part_id, key, spec) =
            (self.table.rel.as_raw(), candidate.part_id, &candidate.key_lo, self.table.spec());
        let tail = self.table.tail(candidate)?;
        let (has_slab, has_deletes) = (tail.l0_head != INVALID_BLOCK_NUMBER, tail.pd_head != INVALID_BLOCK_NUMBER);
        let mut slab = Oldest::below(self.table, raw);
        slab.slab(part_id, tail.l0_head)?;
        let settled = !has_deletes && slab.xid < raw;
        // SAFETY: the table is open, and the key and the spec outlive each call.
        unsafe {
            let rows =
                if settled && !aggressive { guard(|| sift_l0_slab_rows(&*rel, part_id, tail.l0_head))? } else { 0 };
            let must = aggressive || !slab.certain || slab.xid < self.frozen;
            if vac_should_flush_l0(has_slab, must, has_deletes, slab.xid < horizon, settled, rows, FLUSH_ROWS) {
                guard(|| sift_l0_slab_flush(sift_pg_base::pg::held(rel), part_id, &candidate.key_lo, spec))?;
            }
            if !step_spent() && has_deletes && (aggressive || self.waits_for_fold(part_id, tail.pd_head)?) {
                guard(|| sift_del_bulk(sift_pg_base::pg::held(rel), part_id, key, &[], true, spec))?;
            }
            guard(|| sift_dv_consolidate(sift_pg_base::pg::held(rel), part_id, &candidate.key_lo))?;
        }
        if !step_spent() && tail.has_col_delta {
            self.table.drop_old_column_updates(candidate, horizon)?;
        }
        Ok(!has_deletes || !self.waits_for_fold(part_id, self.table.tail(candidate)?.pd_head)?)
    }

    /// Whether the deletes from page `head` on have one that is old enough for a part.
    fn waits_for_fold(&self, part_id: u64, head: u32) -> Result<bool, PgError> {
        let mut deletes = Oldest::below(self.table, self.limits.horizon);
        deletes.chain(part_id, head, SIFT_PT_PEND_DEL)?;
        Ok(!deletes.certain || deletes.xid < self.limits.horizon)
    }

    fn collect_dead(&mut self, part_id: u64, part: &SiftPartDesc) -> Result<(), PgError> {
        let pin = PinnedPart::open(self.table, part_id, part)?;
        let oldest = self.limits.horizon as u32;
        let mut horizon = HorizonCache::new(xid_fxid_at(sift_f2d_read_next_fxid(), oldest))?;
        let (mut rows, mut ids) = (vec![0; SIFT_GRANULE_ROWS], Box::new([0; SIFT_GRANULE_ROWS]));
        let granules = pin.granules();
        for at in 0..granules {
            if step_spent() {
                break;
            }
            let count = pin.dead_rows(at, &mut horizon, oldest, &mut rows)?;
            if count > 0 {
                pin.row_ids(at, &mut ids)?;
                rows[..count].iter().enumerate().for_each(|(to, &row)| ids[to] = ids[usize::from(row)]);
                self.dead.add(&ids[..count], &self.progress)?;
            }
            self.report_scanned((PROGRESS_STEPS as u64 * u64::from(at + 1) / u64::from(granules)) as i32);
            vacuum_delay()?;
        }
        pin.release()
    }

    /// The most that `relfrozenxid` may become as far as one partition is concerned.
    fn oldest(&mut self, entry: &SiftPartitionEntry) -> Result<u64, PgError> {
        let mut oldest = Oldest::below(self.table, self.limits.horizon);
        oldest.partition(entry)?;
        if oldest.certain {
            return Ok(oldest.xid);
        }
        if !core::mem::replace(&mut self.doubted, true) {
            log(
                pg::WARNING,
                &format!(
                    "sift table vacuum: partition {} does not tell its oldest transaction id, \
                     relfrozenxid does not advance",
                    entry.part_id
                ),
            )?;
        }
        Ok(oldest.xid.min(self.frozen))
    }

    fn remove_dead(&mut self) -> Result<(), PgError> {
        self.progress.scanned(1, 1);
        if self.dead.has_pending() && !step_spent() {
            let (seen, orphans) = orphan_prep(self.table.rel, self.limits.raw)?;
            self.orphans = seen;
            self.entries_left = !self.dead.remove(orphans.as_ref(), &self.progress)?;
            self.orphans_gone = !self.entries_left && orphans.is_some_and(|orphans| orphans.complete);
        }
        self.progress.phase(VacuumPhase::VacuumTable);
        let rel = self.table.rel.handle();
        if self.limits.aggressive {
            guard(|| sift_tbl_rowlock_clear_lockers(rel))?;
        }
        self.goal.oldest_mxact = guard(|| sift_tbl_rowlock_vacuum_mxid(rel, self.goal.oldest_mxact))?;
        if self.truncate {
            self.reclaim(true)?;
        }
        Ok(())
    }

    /// Frees the pages that nothing uses, if no other session has the table open. Returns whether it did.
    fn reclaim(&self, keep_empty: bool) -> Result<bool, PgError> {
        unsafe {
            let rel = self.table.rel;
            // SAFETY: the table is open.
            if guard(|| sift_maint_standby_streams() || sift_fsm_scanned_here(rel.as_raw()))? {
                return Ok(false);
            }
            if !rel.try_lock_exclusive()? {
                if sift_worker_paced() {
                    sift_pacer_note_lock_yield(rel.id());
                }
                return Ok(false);
            }
            // SAFETY: the table is open and locked for this backend alone.
            guard(|| sift_fsm_reclaim_exclusive(rel.handle(), keep_empty))?;
            rel.unlock_exclusive()?;
            Ok(true)
        }
    }

    /// Settles partitions with parallel workers. Returns `None` if they need to be settled one by one.
    fn settle_window(&mut self, partitions: &[i32]) -> Result<Option<Vec<bool>>, PgError> {
        unsafe {
            let kept = partitions.iter().filter(|&&at| self.dead.rule(at).keeps()).count();
            if kept != 0 && kept != partitions.len() {
                return Ok(None);
            }
            let window = self.window.as_mut().ok_or_else(|| SiftError::invariant("VACUUM has no window to settle"))?;
            window.n = partitions.len() as c_int;
            window.keep_dead = kept != 0;
            for (slot, &at) in window.entries.iter_mut().zip(partitions) {
                let entry = self.partitions.get(at)?;
                // SAFETY: both types describe the same C struct.
                *slot = ptr::from_ref(&entry).cast::<crate::types::CSiftPartitionEntry>().read();
            }
            let rel = self.table.rel.handle();
            // SAFETY: the table is open, and the window outlives the call.
            let parallel = guard(|| sift_maint_window(rel, window))?;
            Ok(parallel.then(|| window.steps[..partitions.len()].iter().map(|&step| step != 0).collect()))
        }
    }

    /// What is left once every partition is settled. Returns whether every entry of a dead row is gone, and whether
    /// `pg_class` needs new numbers.
    fn finish_table(&mut self) -> Result<(bool, bool), PgError> {
        unsafe {
            let (store, limits) = (self.table.store, self.limits);
            let keep_dead = self.dead.rule_for_all().keeps();
            // SAFETY: the table is open.
            guard(|| sift_f2_tier_maintain(self.table.rel.handle(), &*store, limits.horizon, keep_dead))?;
            let options = VmVacuumOpts {
                oldest: limits.raw,
                freeze: self.freeze,
                already_swept: self.orphans_gone,
                seen: self.orphans,
                skip_indexes: self.goal.skip_indexes,
                keep_dead,
            };
            let complete = vacuum_map(self.table.rel, &mut self.dead.indexes, options)?;
            let meta = self.table.meta()?;
            let changed =
                !self.explicit || self.dead.removed() > 0 || self.orphans_gone || meta.manifest_version != self.version;
            self.finish_indexes(changed, meta.total_rows)?;
            if self.table.store().nscopes > 0 {
                // SAFETY: the table is open.
                guard(|| sift_f2_scope_refresh(self.table.rel.handle()))?;
            }
            self.progress.phase(VacuumPhase::CleanUp);
            Ok((complete && !self.entries_left, changed))
        }
    }

    fn finish_indexes(&mut self, changed: bool, rows: u64) -> Result<(), PgError> {
        let indexes = &mut self.dead.indexes;
        if changed && !indexes.is_empty() {
            let count = indexes.len();
            self.progress.phase(VacuumPhase::CleanUpIndexes);
            self.progress.indexes(0, count);
            for at in 0..count {
                indexes.clean_up(at, rows as f64, true)?;
                self.progress.indexes(at + 1, count);
            }
        }
        if self.goal.skip_indexes { Ok(()) } else { indexes.close() }
    }

    fn update_stats(&self, oldest: u64) -> Result<(), PgError> {
        let (rel, meta) = (self.table.rel, self.table.meta()?);
        let (pages, live) = (rel.blocks()?, meta.total_rows.saturating_sub(meta.total_dead));
        let (mut visible_pages, mut frozen_pages, mut share) = (0, 0, 0.0);
        let map = (&raw mut visible_pages, &raw mut frozen_pages, &raw mut share);
        // SAFETY: the table is open, and the three results outlive the call.
        guard(|| unsafe { sift_tbl_vm_fractions(rel.handle(), pages, map.0, map.1, map.2) })?;
        let now = rel.stats();
        let (frozen_xid, min_mxid) = (oldest as u32, self.goal.oldest_mxact);
        let current = VacRelstatsCurrent {
            relpages: now.pages as i32,
            reltuples: now.rows as f32,
            relallvisible: now.visible_pages as i32,
            relallfrozen: now.frozen_pages as i32,
            relfrozenxid: now.frozen_xid,
        };
        let next = VacRelstatsNew {
            nb: pages,
            live: live as f64,
            av: visible_pages,
            af: frozen_pages,
            check_allfrozen: COUNTS_FROZEN_PAGES,
            fx: frozen_xid,
            oldest_mxid: min_mxid,
            mxid_precedes: rel.min_mxid_precedes(min_mxid),
        };
        if vac_relstats_dirty(current, next) {
            let rows = live as f64;
            rel.update_stats(&VacuumStats { pages, rows, visible_pages, frozen_pages, frozen_xid, min_mxid, ..now })?;
        }
        rel.report(live, meta.total_dead, self.started)
    }

    /// Gives pages back, and tells what the VACUUM did.
    fn finish_file(&mut self) -> Result<(), PgError> {
        let table = self.table.rel.handle();
        // SAFETY: the table is open.
        unsafe {
            guard(|| sift_f2s_bridge_prune(table))?;
            self.progress.phase(VacuumPhase::Truncate);
            let quarantined = guard(|| sift_fsm_stats_fast(table))?.quarantine_blocks > 0;
            if !(self.truncate && quarantined && self.reclaim(false)?) {
                guard(|| sift_fsm_reclaim(table))?;
            }
            if self.truncate && !step_spent() {
                self.shrink()?;
            }
            let meta = self.table.meta()?;
            let removed = self.dead.removed();
            if removed > 0 || meta.manifest_version != self.version {
                guard(|| sift_col_meta_note_ok(table, SIFT_JOB_VACUUM, self.started, false))?;
            }
            if let Some(trace) = &self.trace {
                let live = meta.total_rows.saturating_sub(meta.total_dead);
                let rounds = self.dead.rounds() as u32;
                guard(|| sift_f2_say_table_vacuum(trace, table, removed, rounds, live, meta.total_dead))??;
            }
        }
        self.progress.end();
        pace_pay()
    }

    fn shrink(&self) -> Result<(), PgError> {
        let (rel, horizon) = (self.table.rel.handle(), self.limits.horizon);
        let keep_dead = self.dead.rule_for_all().keeps();
        let skip_from = if self.explicit || sift_maint_step_active() { self.next_part } else { 0 };
        sift_colz_thread_fini();
        sift_mem_trim_os();
        let store = VacuumTable::open(self.table.rel)?.store;
        // SAFETY: the table is open.
        guard(|| unsafe {
            sift_f2_tail_relocate_ex(rel, &*store, horizon, i64::MIN, false, keep_dead, skip_from, ptr::null_mut());
            sift_fsm_tail_shrink(self.table.rel.handle(), false);
        })
    }
}

impl F2VacFullHost for Vacuum<'_> {
    type Err = PgError;

    fn vac_step_spent(&self) -> bool {
        step_spent()
    }

    fn vac_collect_part(&mut self, at: i32) -> Result<(), PgError> {
        self.step(|run| run.collect(at))?;
        pace_pay()
    }

    fn vac_flush_dead_rows(&mut self) -> Result<(), PgError> {
        self.run.remove_dead()?;
        visit(PHASE_INDEXES_DONE)
    }

    fn vac_part_oldest(&mut self, at: i32) -> Result<u64, PgError> {
        self.step(|run| {
            check_interrupts()?;
            let known = run.partitions.get(at)?;
            run.table.entry(&known)?.map_or(Ok(run.limits.horizon), |entry| run.oldest(&entry))
        })
    }

    fn vac_settle_window(&mut self, partitions: &[i32]) -> Result<Option<Vec<bool>>, PgError> {
        self.run.settle_window(partitions)
    }

    fn vac_settle_one(&mut self, at: i32, left: &mut u64) -> Result<bool, PgError> {
        self.step(|run| {
            let entry = run.partitions.get(at)?;
            settle(run.table, &entry, run.limits, run.dead.rule(at), left)
        })
    }

    fn vac_progress_vacuumed(&mut self, done: i32, of: i32) {
        self.run.progress.vacuumed(done, of);
    }

    fn vac_checkpoint(&mut self, oldest: u64) -> Result<(), PgError> {
        let rel = self.run.table.rel;
        rel.update_stats(&VacuumStats {
            frozen_xid: oldest as u32,
            min_mxid: self.run.goal.oldest_mxact,
            ..rel.stats()
        })?;
        sift_f2_pg_gate(GATE_CHECKPOINT).map_err(Into::into)
    }

    fn vac_say_deferred(&mut self) -> Result<(), PgError> {
        sift_vacuum_say_deferred(self.run.goal.message_level(), self.run.rewrite_budget);
        Ok(())
    }

    fn vac_post_settle(&mut self) -> Result<bool, PgError> {
        let (done, changed) = self.run.finish_table()?;
        if changed {
            let mut oldest = self.run.limits.horizon;
            let now = Partitions::read(self.run.table.rel)?;
            mem::replace(&mut self.run.partitions, now).close()?;
            while let Some(entry) = self.run.partitions.next()? {
                check_interrupts()?;
                oldest = oldest.min(self.step(|run| run.oldest(&entry))?);
            }
            self.run.update_stats(oldest)?;
        }
        self.reading = None;
        Ok(done)
    }

    fn vac_truncate_report(&mut self, deferred: bool) -> Result<bool, PgError> {
        self.run.finish_file()?;
        Ok(!self.run.goal.skip_indexes && !deferred && !step_spent())
    }
}
