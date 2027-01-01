//! Parallel builds and refreshes of a derived index.
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::host::UncommittedGuard;
use crate::preagg::api::abi::CDerivedBase;
use crate::preagg::common::f2c_phase_visit;
use crate::preagg::derived::abi::{SiftDerivedBuild, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart};
use crate::preagg::derived::ledger::order_ledger;
use crate::preagg::lookup::orch::sift_derived_list_view_end;
use crate::preagg::lookup::rdep::sift_derived_list_view_pack_size;
use crate::preagg::pdl::derived_am::{call_ops_prepare, derived_ops_rs};
use crate::preagg::pdl::*;
use crate::shared::CPlanSnapshot;
use core::mem::size_of;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::parallel::{BuildSpec, SourceShape, build_bytes, build_shape, dirty_layout, dirty_record_cap};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_storage::storage::derived::split::DirtyRange;
mod parallel;
mod participant;
mod schedule;
mod shared;
mod span;
use parallel::{BuildLeader, BuildWorker, ParCommonHead};
pub(crate) use participant::BuildEnv;
use participant::Participant;
pub(crate) use schedule::sift_derived_schedule;
pub(crate) use shared::RangeStage;
use shared::{BuildConfig, SharedBuild, shared_bytes};
pub(crate) use span::*;

/// Bytes one claim of the span schedule keeps in the shared spool.
const CLAIM_BYTES: usize = 256 * 1024;

pub unsafe extern "C" fn sift_rs_pdl_derived_build_worker(seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) {
    // SAFETY: PostgreSQL starts the worker with its own segment and table of contents.
    pg_call(|| unsafe { derived_build_worker(seg, toc) });
}

unsafe fn derived_build_worker(seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: the leader filled the areas with `SharedBuild::create`, and everything opened here lives until
    // the worker ends.
    unsafe {
        let mut worker = BuildWorker::begin(toc)?;
        let shared = SharedBuild::attach(worker.shared, worker.area);
        let config = shared.config();
        let base = worker.open_base(config.refresh_heap, config.base)?;
        shared.attach_files(seg.cast())?;
        let build = palloc_pg(size_of::<SiftDerivedBuild<'_>>(), true)?.cast::<SiftDerivedBuild<'_>>();
        (*build).ledger.header.link_mode = config.link_mode;
        (*build).guard = UncommittedGuard::new(&*worker.index);
        let built = build_as_worker(&worker, &shared, &base, build);
        (*build).guard.finish(built.is_ok());
        built?;
        worker.end(&base)
    }
}

unsafe fn build_as_worker(
    worker: &BuildWorker,
    shared: &SharedBuild,
    base: &CDerivedBase,
    build: *mut SiftDerivedBuild<'_>,
) -> Result<(), SiftError> {
    let config = shared.config();
    // SAFETY: as for `derived_build_worker`.
    unsafe {
        let cx = (*build).guard.context().as_ptr();
        if config.view_bytes > 0 {
            (*build).lookup_view = Some(shared.open_view(&*worker.snapshot, sift_pg_base::pg::context(cx))?);
        }
        let built = worker.with_snapshot(|| {
            if config.has_patched {
                (*build).plan = pg_try_call(|| {
                    let mut plan = crate::host::sift_plan_cache_get(base.rel, cx);
                    crate::host::sift_plan_ensure_hydrated(base.rel, (&raw mut plan).cast(), cx);
                    plan.cast::<CPlanSnapshot>().as_ref()
                })?;
            }
            let ops = derived_ops_rs(worker.index.cast::<sift_abi::HostRel>().as_ref())?;
            let creating = config.ndirty == 0 && config.nranges > 0;
            let env = BuildEnv {
                heap: worker.heap,
                index: worker.index,
                base,
                spec: call_ops_prepare(ops, &*worker.heap, &*worker.index, base, creating)?
                    .map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
                build: build.cast(),
            };
            let participant = Participant::new(env, shared, true);
            participant.run().map(|()| participant)
        });
        let view = (*build).lookup_view.take().map(|v| v.handle).as_ptr();
        pg_try_call(|| sift_derived_list_view_end(view))?;
        built?.finish_worker()
    }
}

pub(crate) unsafe fn sift_derived_refresh_max_workers(heap: &sift_abi::HostRel, index: &sift_abi::HostRel) -> c_int {
    let fl = sift_pdl_maintenance_flags();
    let max_pw = sift_pdl_max_workers();
    let max_pmw = sift_pdl_max_maintenance_workers();
    if (fl & (1 | 2 | 4 | 8)) != 0
        || sift_pg_sys::pg::IsInParallelMode()
        || sift_pdl_parallel_worker() != 0
        || sift_pdl_local(heap.as_ptr().cast()) != 0
        || sift_pdl_local(index.as_ptr().cast()) != 0
        || max_pw <= 0
        || max_pmw <= 0
        || ((fl & 16) != 0 && (fl & 32) == 0)
    {
        return 0;
    }
    let rel_pw = sift_pdl_parallel_workers(heap.as_ptr().cast());
    let cap = max_pmw.min(max_pw);
    if rel_pw >= 0 { rel_pw.min(cap) } else { cap }
}
/// The units of one parallel run.
struct Run<'a> {
    concurrent: bool,
    refresh: bool,
    nworkers: c_int,
    area_bytes: u64,
    config: BuildConfig,
    parts: &'a [SiftDerivedSourcePart],
    dirty: &'a [DirtyRange],
    priors: &'a [SiftDerivedRecord],
}

impl Run<'_> {
    /// Builds the units with workers; `false` when none could start and nothing was built.
    ///
    /// # Safety
    /// Every pointer of `env` is live and used by nobody else during the call.
    unsafe fn execute(mut self, env: BuildEnv) -> Result<bool, SiftError> {
        // SAFETY: `env` is live, and the leader outlives the mapping of its areas.
        unsafe {
            let view = (*env.build).lookup_view;
            let snapshot = match view {
                Some(view) => view.snapshot().as_ptr(),
                None if self.refresh => sift_pdl_pg_active_snapshot_set()?.cast(),
                None => ptr::null_mut(),
            };
            let (heap, index) = (rel_oid(env.heap), rel_oid(env.index));
            let budget = crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, self.nworkers + 1, 1);
            self.config = BuildConfig {
                base: rel_oid((*env.base).rel),
                refresh_heap: if self.refresh { heap } else { 0 },
                view_bytes: sift_derived_list_view_pack_size(view.map(|v| v.handle).as_ptr().as_ref()),
                budget: budget as u64,
                nparts: self.parts.len() as u32,
                ndirty: self.dirty.len() as u32,
                npriors: self.priors.len() as u32,
                link_mode: (*env.build).ledger.header.link_mode,
                creating: !self.refresh,
                report_progress: (*env.build).report_progress,
                ..self.config
            };
            let mut leader = BuildLeader::new(env.index, ptr::null_mut());
            let ready = leader.setup(
                self.concurrent,
                c"sift_derived_build_worker",
                self.nworkers,
                snapshot,
                shared_bytes(self.config.view_bytes),
                self.area_bytes as usize,
            )?;
            if !ready {
                return leader.finish().map(|()| false);
            }
            let common = ParCommonHead {
                heapoid: if self.refresh { 0 } else { heap },
                indexoid: index,
                concurrent: self.concurrent,
                _pad: [0; 3],
            };
            let mut shared =
                SharedBuild::create(&leader, common, self.config, self.parts, self.dirty, self.priors, view)?;
            if !leader.launch(self.nworkers)? {
                return leader.finish().map(|()| false);
            }
            let budget = (*env.build).budget;
            let built = Participant::new(env, &shared, false).run();
            if self.config.ndirty > 0 {
                (*env.build).budget = budget;
            }
            built?;
            let finished = shared.wait(&leader)?;
            #[cfg(feature = "testing")]
            if self.config.ndirty > 0 {
                sift_pdl_pg_test_phase_wait(141)?;
            }
            finished.collect(env, leader.launched())?;
            #[cfg(feature = "testing")]
            crate::host::sift_f2_build_set_derived_workers(leader.launched());
            leader.finish().map(|()| true)
        }
    }
}

/// Builds the summaries of `parts` with workers; `false` leaves the build to the caller.
///
/// # Safety
/// `info` is null for a refresh; every pointer of `env` is live and used by nobody else during the call.
pub(crate) unsafe fn sift_derived_parallel_build(
    env: BuildEnv,
    info: Option<&sift_abi::PgIndexInfo>,
    parts: &[SiftDerivedSourcePart],
) -> bool {
    // SAFETY: as required of the caller.
    pg_call_val(|| unsafe {
        f2c_phase_visit(148);
        let refresh = info.is_none();
        let requested = if refresh {
            sift_derived_refresh_max_workers(&*env.heap, &*env.index)
        } else {
            sift_pdl_workers(info.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()))
        };
        let view = (*env.build).lookup_view;
        if sift_pg_sys::pg::IsInParallelMode() || view.is_some_and(|view| view.snapshot().is_none()) {
            return Ok(false);
        }
        let preagg = derived_ops_rs(env.index.cast::<sift_abi::HostRel>().as_ref())?.kind == PDL_AM_PREAGG;
        let spec = env.spec.as_ref().filter(|_| preagg).map(|spec| BuildSpec {
            preagg,
            granular: spec.granularity == PDL_PREAGG_GRANULE,
            lookup: !spec.lookup.decl.is_null(),
            dict_leaves: !spec.dict_leaves.is_null(),
        });
        let sources = parts.iter().map(|p| SourceShape {
            ngranules: p.part.ngranules,
            splittable: p.part.ngranules > 0 && !p.patched && p.part.dv_blk == INVALID_BLOCK_NUMBER,
        });
        let Some(shape) = build_shape(spec.unwrap_or_default(), sources, requested) else {
            return Ok(false);
        };
        let share = crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, shape.nworkers + 1, 1);
        let n = parts.len() as u32;
        let (range_bytes, area_bytes) = build_bytes(shape, n, share as u64, (*env.build).budget);
        let run = Run {
            concurrent: !refresh
                && sift_pdl_concurrent(info.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const())) != 0,
            refresh,
            nworkers: shape.nworkers,
            area_bytes,
            config: BuildConfig {
                nranges: shape.nranges as u32,
                record_cap: shape.record_cap,
                range_bytes,
                ..BuildConfig::default()
            },
            parts,
            dirty: &[],
            priors: &[],
        };
        let built = run.execute(env)?;
        if built {
            order_ledger(&mut (*env.build).ledger);
        }
        Ok(built)
    })
}

/// Rebuilds the `dirty` ranges of `parts` with workers, reusing `priors`; `false` leaves them to the caller.
///
/// # Safety
/// Every pointer of `env` is live and used by nobody else during the call.
pub(crate) unsafe fn sift_derived_refresh_dirty_ranges(
    env: BuildEnv,
    previous: &SiftDerivedLedger,
    parts: &[SiftDerivedSourcePart],
    dirty: &[DirtyRange],
    priors: &[SiftDerivedRecord],
    has_patched: bool,
    nworkers: c_int,
) -> bool {
    pg_call_val(|| {
        let Some(record_cap) = dirty_record_cap(dirty.iter().map(|r| (r.first, r.end))) else {
            return Ok(false);
        };
        let counts = (parts.len() as u32, dirty.len() as u32, priors.len() as u32);
        let certified = previous.lookup_certified;
        let run = Run {
            concurrent: false,
            refresh: true,
            nworkers,
            area_bytes: dirty_layout(counts.0, record_cap, counts.1, counts.2).bytes,
            config: BuildConfig {
                record_cap,
                has_patched,
                lookup_certified: certified,
                lookup_cert_full: certified && previous.header.synced_base_manifest_version != 0,
                certified_lookup: if certified { previous.certified_lookup } else { Default::default() },
                ..BuildConfig::default()
            },
            parts,
            dirty,
            priors,
        };
        // SAFETY: as required of the caller.
        unsafe { run.execute(env) }
    })
}
