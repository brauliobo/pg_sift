//! Parallel builds and refreshes of a derived index.
use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::preagg::api::abi::{CDerivedBase, derived_build_guard_cx, derived_build_guard_ptr};
use crate::preagg::common::{UNCOMMITTED_GUARD_BYTES, f2c_phase_visit};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived::dirty::SiftPreaggDirtyRange;
use crate::preagg::derived::par::sift_derived_order_ledger;
use crate::preagg::lookup::orch::sift_derived_list_view_end;
use crate::preagg::lookup::rdep::sift_derived_list_view_pack_size;
use crate::preagg::pdl::derived_am::{call_ops_prepare, derived_ops_rs};
use crate::preagg::pdl::*;
use crate::shared::CDerivedListBuildView;
use core::mem::size_of;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::parallel::{BuildSpec, SourceShape, build_bytes, build_shape, dirty_layout, dirty_record_cap};
use sift_pg_base::pg::pg_try_call;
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
        let build = palloc_pg(size_of::<SiftDerivedBuildPrefix>() + UNCOMMITTED_GUARD_BYTES, true)?
            .cast::<SiftDerivedBuildPrefix>();
        (*build).ledger.header.link_mode = config.link_mode;
        let guard = derived_build_guard_ptr(build).cast::<c_void>();
        sift_pdl_pg_uncommitted_guard_init(guard, worker.index)?;
        let built =
            build_as_worker(&worker, &shared, &base, build).and_then(|()| sift_pdl_pg_uncommitted_guard_disarm(guard));
        if let Err(error) = built {
            sift_pdl_pg_uncommitted_guard_finish(guard, 0)?;
            return Err(error);
        }
        worker.end(&base)
    }
}

unsafe fn build_as_worker(
    worker: &BuildWorker,
    shared: &SharedBuild,
    base: &CDerivedBase,
    build: *mut SiftDerivedBuildPrefix,
) -> Result<(), SiftError> {
    let config = shared.config();
    // SAFETY: as for `derived_build_worker`.
    unsafe {
        let cx = derived_build_guard_cx(build);
        if config.view_bytes > 0 {
            (*build).lookup_view = shared.open_view(worker.snapshot, cx)?.cast();
        }
        let built = worker.with_snapshot(|| {
            if config.has_patched {
                (*build).plan = pg_try_call(|| {
                    let mut plan = crate::host::sift_plan_cache_get(base.rel, cx);
                    crate::host::sift_plan_ensure_hydrated(base.rel, (&raw mut plan).cast(), cx);
                    plan.cast()
                })?;
            }
            let ops = derived_ops_rs(worker.index)?;
            let creating = config.ndirty == 0 && config.nranges > 0;
            let env = BuildEnv {
                heap: worker.heap,
                index: worker.index,
                base,
                spec: call_ops_prepare(ops, worker.heap, worker.index, base, creating)?.cast(),
                build,
            };
            let participant = Participant::new(env, shared, true);
            participant.run().map(|()| participant)
        });
        let view = core::mem::replace(&mut (*build).lookup_view, ptr::null_mut());
        pg_try_call(|| sift_derived_list_view_end(view.cast()))?;
        built?.finish_worker()
    }
}

pub(crate) unsafe fn sift_derived_refresh_max_workers(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> c_int {
    let fl = sift_pdl_maintenance_flags();
    let max_pw = sift_pdl_max_workers();
    let max_pmw = sift_pdl_max_maintenance_workers();
    if (fl & (1 | 2 | 4 | 8)) != 0
        || sift_pdl_parallel_mode() != 0
        || sift_pdl_parallel_worker() != 0
        || sift_pdl_local(heap.cast()) != 0
        || sift_pdl_local(index.cast()) != 0
        || max_pw <= 0
        || max_pmw <= 0
        || ((fl & 16) != 0 && (fl & 32) == 0)
    {
        return 0;
    }
    let rel_pw = sift_pdl_parallel_workers(heap.cast());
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
    dirty: &'a [SiftPreaggDirtyRange],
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
            let view = (*env.build).lookup_view.cast::<CDerivedListBuildView>().cast_const();
            let snapshot = match view.as_ref() {
                Some(view) => view.snapshot,
                None if self.refresh => sift_pdl_pg_active_snapshot_set()?.cast(),
                None => ptr::null_mut(),
            };
            let (heap, index) = (rel_oid(env.heap), rel_oid(env.index));
            let budget = crate::host::sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, self.nworkers + 1, 1);
            self.config = BuildConfig {
                base: rel_oid((*env.base).rel),
                refresh_heap: if self.refresh { heap } else { 0 },
                view_bytes: sift_derived_list_view_pack_size(view.cast()),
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
    info: *const sift_abi::PgIndexInfo,
    parts: &[SiftDerivedSourcePart],
) -> bool {
    // SAFETY: as required of the caller.
    pg_call_val(|| unsafe {
        f2c_phase_visit(148);
        let refresh = info.is_null();
        let requested =
            if refresh { sift_derived_refresh_max_workers(env.heap, env.index) } else { sift_pdl_workers(info) };
        let view = (*env.build).lookup_view.cast::<CDerivedListBuildView>();
        if sift_pdl_parallel_mode() != 0 || view.as_ref().is_some_and(|v| v.snapshot.is_null()) {
            return Ok(false);
        }
        let preagg = (*derived_ops_rs(env.index)?).kind == PDL_AM_PREAGG;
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
            concurrent: !refresh && sift_pdl_concurrent(info) != 0,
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
            sift_derived_order_ledger(&mut (*env.build).ledger);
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
    dirty: &[SiftPreaggDirtyRange],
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
