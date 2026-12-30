//! What the leader and the workers of a parallel derived build do with the shared units.
use super::shared::{Finished, SharedBuild};
use crate::preagg::api::abi::{CDerivedBase, CPreaggIndexSpec, derived_build_guard_ptr};
use crate::preagg::api::build_idx::{sift_preagg_build_range, sift_preagg_index_part};
use crate::preagg::common::{SIFT_PREAGG_GRANULE, sift_uncommitted_guard_track_part};
use crate::preagg::derived::abi::{SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived::budget::{
    sift_derived_progress_carried, sift_derived_progress_copied, sift_derived_progress_decoded,
    sift_derived_progress_rows,
};
use crate::preagg::derived_ledger_api::{sift_derived_append, sift_derived_append_carried};
use crate::preagg::derived_run::{
    sift_host_derived_preagg_verdict, sift_host_derived_progress_part_done, sift_host_derived_trim_part_scratch,
};
use crate::preagg::pdl::derived_am::{derived_ops_rs, derived_part_id_rs};
use crate::preagg::pdl::*;
use crate::preagg::range_finish_api::sift_preagg_write_ranges;
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::{PgMcxtGuard, pg_try_call};

/// The index build a participant works for.
#[derive(Copy, Clone)]
pub(crate) struct BuildEnv {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) build: *mut SiftDerivedBuildPrefix,
}

pub(super) struct Participant<'a> {
    env: BuildEnv,
    shared: &'a SharedBuild,
    worker: bool,
}

impl<'a> Participant<'a> {
    /// # Safety
    /// Every pointer of `env` is live and used by nobody else for the value's life.
    pub(super) const unsafe fn new(env: BuildEnv, shared: &'a SharedBuild, worker: bool) -> Self {
        Self { env, shared, worker }
    }

    fn build(&self) -> SiftDerivedBuildPrefix {
        // SAFETY: `new` requires a live build.
        unsafe { *self.env.build }
    }

    fn update(&self, change: impl FnOnce(&mut SiftDerivedBuildPrefix)) {
        // SAFETY: as for `build`; the borrow ends with `change`.
        change(unsafe { &mut *self.env.build });
    }

    pub(super) fn run(&self) -> Result<(), SiftError> {
        let config = self.shared.config();
        if config.ndirty > 0 {
            self.run_dirty()
        } else if config.nranges == 0 {
            self.run_parts()
        } else if self.worker {
            self.run_ranges()
        } else {
            self.run_last_range()
        }
    }

    /// Runs `unit` in a context of its own, then shares the records it emitted.
    fn run_unit(&self, cx: *mut HostMemCtx, unit: impl FnOnce()) -> Result<(), SiftError> {
        // SAFETY: `cx` is live, and the units keep only plain values across PostgreSQL calls.
        unsafe {
            let entered = PgMcxtGuard::switch(cx);
            let ran = pg_try_call(unit);
            drop(entered);
            ran?;
            if self.worker && self.shared.shares_records() {
                let ledger = self.build().ledger;
                let n = ledger.n.max(0) as usize;
                self.shared.share(sift_pg_base::guard::opt_slice(ledger.records, n))?;
                self.update(|b| b.ledger.n = 0);
            }
            mcxt_reset(cx)?;
            pg_try_call(|| sift_host_derived_trim_part_scratch())
        }
    }

    /// Claims units below `limit` until none is left or a session waits for the lock.
    fn run_units(&self, name: &CStr, limit: u32, mut unit: impl FnMut(usize)) -> Result<(), SiftError> {
        let env = self.env;
        let config = self.shared.config();
        let no_yield = self.build().no_yield;
        self.update(|b| {
            b.budget = config.budget;
            b.report_progress = config.report_progress && !self.worker;
            b.no_yield = true;
        });
        let cx = mcxt_create(sift_pdl_current_context(), name, false)?;
        while let Some(at) = self.shared.claim(limit) {
            let before = self.build();
            self.run_unit(cx, || unit(at as usize))?;
            #[cfg(feature = "testing")]
            if self.worker && config.ndirty > 0 {
                sift_pdl_pg_test_phase_wait(117)?; // SIFT_TEST_PHASE_DERIVED_RANGE_DONE
            }
            // SAFETY: `new` requires a live index and build.
            unsafe {
                pg_try_call(|| {
                    if config.creating {
                        let rows = self.shared.parts()[at as usize].part.nrows;
                        sift_host_derived_progress_part_done(env.index, rows);
                    } else if config.report_progress && !self.worker {
                        let (rescanned, reported) = (before.base_rows_rescanned, before.progress_rows);
                        sift_derived_progress_decoded(env.build, rescanned, reported);
                    }
                })?;
            }
        }
        self.update(|b| b.no_yield = no_yield);
        mcxt_delete(cx)
    }

    fn run_parts(&self) -> Result<(), SiftError> {
        let env = self.env;
        // SAFETY: the operations table is static.
        let Some(build_part) = (unsafe { (*derived_ops_rs(env.index)?).build_part }) else {
            return Err(SiftError::invariant("a derived index method cannot build one part"));
        };
        let parts = self.shared.parts();
        // SAFETY: `new` requires live arguments.
        self.run_units(c"sift derived parallel part", parts.len() as u32, |at| unsafe {
            build_part(env.heap.cast(), env.index.cast(), env.base, env.spec, &parts[at], env.build);
        })
    }

    fn run_dirty(&self) -> Result<(), SiftError> {
        let env = self.env;
        let shared = self.shared;
        // SAFETY: `new` requires live arguments.
        let (by_granule, verdict) = unsafe {
            let spec = &*env.spec;
            let has_view = shared.config().view_bytes > 0;
            (
                spec.granularity == SIFT_PREAGG_GRANULE as i32 || !spec.lookup.decl.is_null(),
                pg_try_call(|| has_view.then(|| sift_host_derived_preagg_verdict(env.index)))?
                    .unwrap_or(ptr::null_mut()),
            )
        };
        let previous = self.build().previous;
        let done = self.run_units(c"sift derived dirty range", shared.config().ndirty, |at| {
            let r = shared.dirty()[at];
            let part = &shared.parts()[r.part_idx as usize];
            let prior = usize::try_from(r.prior_idx).ok().map(|at| self.prior_ledger(&shared.priors()[at], verdict));
            self.update(|b| b.previous = prior.as_ref().map_or(ptr::null(), ptr::from_ref));
            // SAFETY: `new` requires live arguments; `prior` outlives the call.
            unsafe {
                if by_granule {
                    sift_preagg_build_range(
                        env.heap, env.index, env.base, part, env.spec, r.first, r.end, env.build, None,
                    );
                } else {
                    let (base, spec) = (env.base.cast(), env.spec.cast());
                    sift_preagg_index_part(env.heap, env.index, base, spec, part, env.build);
                }
            }
        });
        self.update(|b| b.previous = previous);
        done
    }

    /// A ledger of the one record a dirty range may reuse, certified as the ledger it comes from.
    fn prior_ledger(&self, prior: &SiftDerivedRecord, verdict: *mut c_void) -> SiftDerivedLedger {
        let config = self.shared.config();
        let mut ledger = SiftDerivedLedger::default();
        ledger.header.link_mode = config.link_mode;
        ledger.header.synced_base_manifest_version = u64::from(config.lookup_cert_full);
        ledger.records = ptr::from_ref(prior).cast_mut();
        ledger.n = 1;
        ledger.lookup_certified = config.lookup_certified;
        ledger.certified_lookup = config.certified_lookup;
        ledger.verdict = verdict;
        ledger
    }

    fn run_ranges(&self) -> Result<(), SiftError> {
        let cx = mcxt_create(sift_pdl_current_context(), c"sift derived granule range", false)?;
        while let Some(at) = self.shared.claim_range() {
            self.run_range(cx, at)?;
        }
        mcxt_delete(cx)
    }

    fn run_last_range(&self) -> Result<(), SiftError> {
        let cx = mcxt_create(sift_pdl_current_context(), c"sift derived leader range", false)?;
        let budget = self.build().budget;
        let done = self.run_range(cx, self.shared.config().nranges - 1);
        self.update(|b| b.budget = budget);
        done?;
        mcxt_delete(cx)
    }

    fn run_range(&self, cx: *mut HostMemCtx, at: u32) -> Result<(), SiftError> {
        let env = self.env;
        let stage = self.shared.stage(at);
        self.update(|b| b.budget = self.shared.config().budget);
        // SAFETY: `new` requires live arguments.
        self.run_unit(cx, || unsafe {
            let part = &self.shared.parts()[0];
            sift_preagg_build_range(
                env.heap,
                env.index,
                env.base,
                part,
                env.spec,
                stage.first,
                stage.end,
                env.build,
                Some(&stage),
            );
        })
    }

    /// Leaves the totals of this worker, and the records it could not share, to the leader.
    pub(super) fn finish_worker(&self) -> Result<(), SiftError> {
        let build = self.build();
        let config = self.shared.config();
        if config.nranges == 0 && !self.shared.shares_records() {
            let n = build.ledger.n.max(0) as usize;
            // SAFETY: the ledger holds `n` records.
            let records = unsafe { sift_pg_base::guard::opt_slice(build.ledger.records, n) };
            return self.shared.write_links(build.base_rows_rescanned, records);
        }
        let totals = self.shared.progress();
        let add = |total: &AtomicU64, n: u64| total.fetch_add(n, Ordering::SeqCst);
        add(&totals.rows_rescanned, build.base_rows_rescanned);
        add(&totals.rows_copied, build.copied_rows);
        add(&totals.rows_carried, build.carried_rows);
        add(&totals.granules_read, build.granules_read);
        add(&totals.bytes_decoded, build.scanned_bytes);
        #[cfg(feature = "testing")]
        // SAFETY: the counters are this backend's own.
        add(&totals.summary_reused, unsafe { sift_preagg_refresh_stats.summary_granules_reused as u64 });
        Ok(())
    }
}

impl Finished<'_> {
    /// Adds what the workers built to the ledger of `env`.
    ///
    /// # Safety
    /// Every pointer of `env` is live and used by nobody else during the call.
    pub(super) unsafe fn collect(&self, env: BuildEnv, workers: c_int) -> Result<(), SiftError> {
        let shared = self.build();
        let (config, totals) = (shared.config(), shared.progress());
        let total = |n: &AtomicU64| n.load(Ordering::SeqCst);
        // SAFETY: `env.build` is live.
        unsafe {
            (*env.build).base_rows_rescanned += total(&totals.rows_rescanned);
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.summary_granules_reused += total(&totals.summary_reused) as i64;
            }
            append_records(env, self.records(), shared.priors())?;
            if config.ndirty > 0 {
                (*env.build).granules_read += total(&totals.granules_read);
                (*env.build).scanned_bytes += total(&totals.bytes_decoded);
                pg_try_call(|| {
                    sift_derived_progress_copied(env.build, total(&totals.rows_copied));
                    sift_derived_progress_carried(env.build, total(&totals.rows_carried));
                    sift_derived_progress_rows(env.build, total(&totals.rows_rescanned));
                })
            } else if config.nranges > 0 {
                self.write_ranges(env)
            } else if shared.shares_records() {
                Ok(())
            } else {
                self.collect_links(env, workers)
            }
        }
    }

    unsafe fn write_ranges(&self, env: BuildEnv) -> Result<(), SiftError> {
        let part = &self.build().parts()[0];
        // SAFETY: as for `collect`.
        unsafe {
            pg_try_call(|| {
                #[cfg(feature = "testing")]
                self.spilled_bytes().for_each(|n| crate::host::sift_f2_build_add_derived_temp(n));
                let mut read = |at| {
                    let mut data = ptr::null();
                    pg_call(|| self.range_data(at).map(|bytes| data = bytes));
                    data
                };
                sift_preagg_write_ranges(env.index, part, env.spec, self.ranges(), &mut read, env.build);
                sift_host_derived_progress_part_done(env.index, part.part.nrows);
            })
        }
    }

    unsafe fn collect_links(&self, env: BuildEnv, workers: c_int) -> Result<(), SiftError> {
        for at in 0..workers {
            let (rows, records) = self.links(at)?;
            // SAFETY: as for `collect`.
            unsafe {
                (*env.build).base_rows_rescanned += rows;
                append_records(env, records.as_slice(), &[])?;
            }
            records.free()?;
        }
        Ok(())
    }
}

/// Appends `records` to the ledger of `env`, tracking the new parts until the build publishes them.
unsafe fn append_records(
    env: BuildEnv,
    records: &[SiftDerivedRecord],
    priors: &[SiftDerivedRecord],
) -> Result<(), SiftError> {
    let part_id = derived_part_id_rs(env.index);
    let carried = |generation| priors.iter().any(|p| p.link.derived_gen == generation);
    // SAFETY: as for `Finished::collect`.
    unsafe {
        pg_try_call(|| {
            let guard = derived_build_guard_ptr(env.build);
            for record in records {
                let generation = record.link.derived_gen;
                if generation != 0 && carried(generation) {
                    sift_derived_append_carried(env.build.cast(), record);
                    continue;
                }
                sift_derived_append(env.build.cast(), record);
                if generation != 0 {
                    sift_uncommitted_guard_track_part(guard, &record.part, part_id);
                }
            }
        })
    }
}
