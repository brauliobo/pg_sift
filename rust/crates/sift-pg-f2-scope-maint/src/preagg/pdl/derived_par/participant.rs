//! What the leader and the workers of a parallel derived build do with the shared units.
use super::shared::{Finished, SharedBuild};
use crate::preagg::api::abi::{CDerivedBase, CPreaggIndexSpec};
use crate::preagg::api::build_cube::{CubeJob, build_cubes};
use crate::preagg::api::build_idx::index_source;
use crate::preagg::common::SIFT_PREAGG_GRANULE;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::derived_ledger_api::carry::SourceStart;
use crate::preagg::derived_run::sift_host_derived_trim_part_scratch;
use crate::preagg::pdl::derived_am::{derived_ops_rs, derived_part_id_rs};
use crate::preagg::pdl::*;
use crate::preagg::range_finish_api::sift_preagg_write_ranges;
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;
use core::slice;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::{PgMcxtGuard, pg_try_call};

/// The index build a participant works for.
#[derive(Copy, Clone)]
pub(crate) struct BuildEnv {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) base: *const CDerivedBase,
    pub(crate) spec: *const CPreaggIndexSpec,
    pub(crate) build: *mut SiftDerivedBuild<'static>,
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

    crate::scope::store::pg::pg_safe_methods! {
            read<T>(&self, get: impl FnOnce(&SiftDerivedBuild<'_>) -> T) -> T => {
    // SAFETY: `new` requires a live build; the borrow ends with `get`.
            get({ &*self.env.build })
            };
        }

    fn update(&self, change: impl FnOnce(&mut SiftDerivedBuild<'_>)) {
        // SAFETY: as for `read`; the borrow ends with `change`.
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

    crate::scope::store::pg::pg_safe_methods! {
            /// Runs `unit` in a context of its own, then shares the records it emitted.
            run_unit(&self, cx: &HostMemCtx, unit: impl FnOnce() -> Result<(), SiftError>) -> Result<(), SiftError> => {
    // SAFETY: `cx` is live, and the units keep only plain values across PostgreSQL calls.
            {
                let entered = PgMcxtGuard::switch(cx.as_ptr());
                let ran = pg_try_call(unit);
                drop(entered);
                ran??;
                if self.worker && self.shared.shares_records() {
                    let mut records = self.read(|b| b.ledger.records);
                    self.shared.share(&records)?;
                    self.update(|b| (b.ledger.n, b.ledger.records) = (0, CountedArray::default()));
                    records.free();
                }
                mcxt_reset(cx.as_ptr())?;
                pg_try_call(|| sift_host_derived_trim_part_scratch())
            }
            };
        }

    /// Claims units below `limit` until none is left or a session waits for the lock.
    fn run_units(
        &self,
        name: &CStr,
        limit: u32,
        mut unit: impl FnMut(usize) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let env = self.env;
        let config = self.shared.config();
        let no_yield = self.read(|b| b.no_yield);
        self.update(|b| {
            b.budget = config.budget;
            b.report_progress = config.report_progress && !self.worker;
            b.no_yield = true;
        });
        let cx = mcxt_create(sift_pdl_current_context(), name, false)?;
        while let Some(at) = self.shared.claim(limit) {
            let start = self.read(SourceStart::of);
            self.run_unit(unsafe { sift_pg_base::pg::context(cx) }, || unit(at as usize))?;
            #[cfg(feature = "testing")]
            if self.worker && config.ndirty > 0 {
                sift_pdl_pg_test_phase_wait(117)?; // SIFT_TEST_PHASE_DERIVED_RANGE_DONE
            }
            if config.creating {
                let rows = self.shared.parts()[at as usize].part.nrows;
                // SAFETY: `new` requires a live index.
                unsafe { pg_try_call(|| crate::host::sift_f2_progress_part_done(&*env.index, rows))? };
            } else {
                self.update(|build| start.report_rows(build));
            }
        }
        self.update(|b| b.no_yield = no_yield);
        mcxt_delete(cx)
    }

    fn run_parts(&self) -> Result<(), SiftError> {
        let env = self.env;
        let Some(build_part) = derived_ops_rs(unsafe { env.index.cast::<sift_abi::HostRel>().as_ref() })?.build_part
        else {
            return Err(SiftError::invariant("a derived index method cannot build one part"));
        };
        let parts = self.shared.parts();
        // SAFETY: `new` requires live arguments.
        self.run_units(c"sift derived parallel part", parts.len() as u32, |at| unsafe {
            build_part(env.heap.cast(), env.index.cast(), env.base, env.spec, &parts[at], env.build);
            Ok(())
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
                pg_try_call(|| {
                    has_view.then(|| {
                        crate::preagg::pdl::preagg::sift_preagg_verdict(env.index.cast::<sift_abi::HostRel>().as_ref())
                            .cast()
                    })
                })?
                .unwrap_or(ptr::null_mut()),
            )
        };
        let previous = self.read(|b| b.previous.map(ptr::from_ref));
        let done = self.run_units(c"sift derived dirty range", shared.config().ndirty, |at| {
            let r = shared.dirty()[at];
            let part = &shared.parts()[r.part_idx as usize];
            let prior = usize::try_from(r.prior_idx).ok();
            let prior = prior.map(|at| self.prior_ledger(&shared.priors()[at], verdict)).transpose()?;
            // SAFETY: `prior` lives until `b.previous` is restored below, before `prior` drops.
            let prior_ref = unsafe { prior.as_ref().map(|p| &*ptr::from_ref(p)) };
            self.update(|b| b.previous = prior_ref);
            // SAFETY: `new` requires live arguments; `prior` outlives the call.
            let res = unsafe {
                let job = CubeJob::new(env.heap, &*env.index, &*env.base, &*env.spec, part);
                if by_granule {
                    build_cubes(&job.only(r.first..r.end), &mut *env.build)
                } else {
                    index_source(&job, part.patched, &mut *env.build)
                }
            };
            // SAFETY: `previous` was the valid prior ledger before this unit.
            self.update(|b| b.previous = previous.map(|p| unsafe { &*p }));
            res
        });
        // SAFETY: `previous` was the valid prior ledger before `run_units`.
        self.update(|b| b.previous = previous.map(|p| unsafe { &*p }));
        done
    }

    /// A ledger of the one record a dirty range may reuse, certified as the ledger it comes from.
    fn prior_ledger(&self, prior: &SiftDerivedRecord, verdict: *mut c_void) -> Result<SiftDerivedLedger, SiftError> {
        let config = self.shared.config();
        let mut ledger = SiftDerivedLedger::default();
        ledger.header.link_mode = config.link_mode;
        ledger.header.synced_base_manifest_version = u64::from(config.lookup_cert_full);
        // SAFETY: the ledger is used only while the shared memory of `prior` is attached.
        ledger.records =
            unsafe { sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(slice::from_ref(prior))?.into_raw() };
        ledger.n = 1;
        ledger.lookup_certified = config.lookup_certified;
        ledger.certified_lookup = config.certified_lookup;
        ledger.verdict = verdict;
        Ok(ledger)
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
        let budget = self.read(|b| b.budget);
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
        unsafe {
            self.run_unit(sift_pg_base::pg::context(cx), || {
                let part = &self.shared.parts()[0];
                let job = CubeJob::new(env.heap, &*env.index, &*env.base, &*env.spec, part);
                build_cubes(&job.only(stage.first..stage.end).staged(&stage), &mut *env.build)
            })
        }
    }

    /// Leaves the totals of this worker, and the records it could not share, to the leader.
    pub(super) fn finish_worker(&self) -> Result<(), SiftError> {
        let config = self.shared.config();
        if config.nranges == 0 && !self.shared.shares_records() {
            let (rows, records) = self.read(|b| (b.base_rows_rescanned, b.ledger.records));
            return self.shared.write_links(rows, &records);
        }
        let totals = self.shared.progress();
        let add = |total: &AtomicU64, n: u64| total.fetch_add(n, Ordering::SeqCst);
        self.read(|build| {
            add(&totals.rows_rescanned, build.base_rows_rescanned);
            add(&totals.rows_copied, build.copied_rows);
            add(&totals.rows_carried, build.carried_rows);
            add(&totals.granules_read, build.granules_read);
            add(&totals.bytes_decoded, build.scanned_bytes);
        });
        #[cfg(feature = "testing")]
        // SAFETY: the counters are this backend's own.
        add(&totals.summary_reused, unsafe { sift_preagg_refresh_stats.summary_granules_reused as u64 });
        Ok(())
    }
}

impl Finished<'_> {
    crate::scope::store::pg::pg_safe_methods! {
            /// Adds what the workers built to the ledger of `env`.
            ///
            /// # Safety
            /// Every pointer of `env` is live and used by nobody else during the call.
            pub(super) collect(&self, env: BuildEnv, workers: c_int) -> Result<(), SiftError> => {
    let shared = self.build();
            let (config, totals) = (shared.config(), shared.progress());
            let total = |n: &AtomicU64| n.load(Ordering::SeqCst);
            // SAFETY: `env.build` is live.
            {
                (*env.build).base_rows_rescanned += total(&totals.rows_rescanned);
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.summary_granules_reused += total(&totals.summary_reused) as i64;
                }
                append_records(env, self.records(), shared.priors())?;
                if config.ndirty > 0 {
                    (*env.build).granules_read += total(&totals.granules_read);
                    (*env.build).scanned_bytes += total(&totals.bytes_decoded);
                    (*env.build).count_copied_rows(total(&totals.rows_copied));
                    (*env.build).count_carried_rows(total(&totals.rows_carried));
                    (*env.build).report_rows(total(&totals.rows_rescanned));
                    Ok(())
                } else if config.nranges > 0 {
                    self.write_ranges(env)
                } else if shared.shares_records() {
                    Ok(())
                } else {
                    self.collect_links(env, workers)
                }
            }
            };
        }

    fn write_ranges(&self, env: BuildEnv) -> Result<(), SiftError> {
        let part = &self.build().parts()[0];
        // SAFETY: as for `collect`.
        unsafe {
            #[cfg(feature = "testing")]
            self.spilled_bytes().for_each(|n| crate::host::sift_f2_build_add_derived_temp(n));
            let read = |at| self.range_data(at);
            sift_preagg_write_ranges(&*env.index, part, &*env.spec, self.ranges(), &read, &mut *env.build)?;
            pg_try_call(|| crate::host::sift_f2_progress_part_done(&*env.index, part.part.nrows))
        }
    }

    fn collect_links(&self, env: BuildEnv, workers: c_int) -> Result<(), SiftError> {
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

crate::scope::store::pg::pg_safe_fns! {
    /// Appends `records` to the ledger of `env`, tracking the new parts until the build publishes them.
    append_records(env: BuildEnv, records: &[SiftDerivedRecord], priors: &[SiftDerivedRecord]) -> Result<(), SiftError> => {
// SAFETY: as for `Finished::collect`.
    let (part_id, build) = { (derived_part_id_rs(&*env.index), &mut *env.build) };
    let carried = |generation| priors.iter().any(|p| p.link.derived_gen == generation);
    for record in records {
        let generation = record.link.derived_gen;
        let carried = generation != 0 && carried(generation);
        build.append(record, carried)?;
        if generation != 0 && !carried {
            build.guard.track_part(&record.part, part_id)?;
        }
    }
    Ok(())
    };
}
