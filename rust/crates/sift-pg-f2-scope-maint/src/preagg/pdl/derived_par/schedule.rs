use super::parallel::{BuildLeader, ParCommonHead};
use super::span::{participant_begin, participant_end};
use super::{CLAIM_BYTES, SIFT_BUDGET_MAINT_MEM};
use crate::preagg::api::abi::{CDerivedBase, CPreaggIndexSpec, derived_build_guard_cx};
use crate::preagg::common::f2c_phase_visit;
use crate::preagg::derived::abi::SiftDerivedBuildPrefix;
use crate::preagg::derived::sched_tail::{SiftScheduleRunPlanC, sift_derived_schedule_plan_run};
use crate::preagg::derived_plan_api::sched_exec::{
    CClaimWindow, CSchedule, sift_rs_derived_sched_dispatch, sift_rs_derived_sched_visit_parts,
    sift_rs_derived_sched_window_bytes,
};
use crate::preagg::pdl::derived_am::{call_ops_prepare, derived_ops_rs};
use crate::preagg::pdl::*;
use core::mem::size_of;
#[cfg(feature = "testing")]
unsafe extern "C" {
    #[link_name = "sift_spool_temp_bytes"]
    fn pdl_spool_temp_bytes(sp: *const c_void) -> u64;
    #[link_name = "sift_spool_spilled"]
    fn pdl_spool_spilled(sp: *const c_void) -> bool;
}
/// Runs the planned schedule and leaves its summaries in the ledger of the build.
unsafe fn run_schedule(
    s: *mut CSchedule,
    walk: *const c_void,
    base: u32,
    info: *const sift_abi::PgIndexInfo,
    plan: &SiftScheduleRunPlanC,
) -> Result<(), SiftError> {
    // SAFETY: the caller owns the schedule and everything it points to.
    unsafe {
        f2c_phase_visit(150);
        let progress = (*s).progress;
        let (index, parts, rows) = ((*s).leader.index, (*s).vst.nparts, (*s).vst.rows);
        if progress {
            sift_pdl_pg_f2_progress_parts(index, rows, parts as u64)?;
        } else {
            crate::host::sift_progress_build_phase(c"scan".as_ptr(), rows);
        }
        let mut leader = BuildLeader::new(index, (&raw mut (*s).leader.phase).cast());
        let run = dispatch(s, walk, base, info, plan, &mut leader);
        if let Err(error) = run {
            let entered = sift_pg_base::pg::PgMcxtGuard::switch(derived_build_guard_cx((*s).build));
            (*(*s).build).mem = ptr::null_mut();
            drop(leader);
            if !(*s).leader.cx.is_null() {
                let _ = participant_end(&mut (*s).leader);
            }
            drop(entered);
            return Err(error);
        }
        leader.finish()?;
        participant_end(&mut (*s).leader)
    }
}

/// Starts the planned workers and shares the claims of `walk` among them and this backend.
unsafe fn dispatch(
    s: *mut CSchedule,
    walk: *const c_void,
    base: u32,
    info: *const sift_abi::PgIndexInfo,
    plan: &SiftScheduleRunPlanC,
    leader: &mut BuildLeader,
) -> Result<(), SiftError> {
    // SAFETY: as for `run_schedule`; the window is not shared before the workers start.
    unsafe {
        let window_bytes = sift_rs_derived_sched_window_bytes(plan.workers);
        let arena_bytes = sift_pdl_pg_spool_arena_size(CLAIM_BYTES as u64)? as usize;
        let phase = (&raw mut (*s).leader.phase).cast();
        let refresh = info.is_null();
        let mut parallel = false;
        if plan.workers > 0 {
            let snapshot = if refresh { sift_pdl_pg_active_snapshot_set()?.cast() } else { ptr::null_mut() };
            let concurrent = !refresh && sift_pdl_concurrent(info) != 0;
            let worker = c"sift_preagg_span_worker";
            if leader.setup(concurrent, worker, plan.workers, snapshot, window_bytes, arena_bytes)? {
                let heap = rel_oid((*s).leader.heap);
                let window = leader.shared().cast::<CClaimWindow>();
                window.cast::<ParCommonHead>().write(ParCommonHead {
                    heapoid: if refresh { 0 } else { heap },
                    indexoid: rel_oid((*s).leader.index),
                    concurrent,
                    _pad: [0; 3],
                });
                (*window).refresh_heap = if refresh { heap } else { 0 };
                (*window).base = base;
                let files = (&raw mut (*window).files).cast();
                sift_pdl_pg_shared_file_set_init(files, leader.segment())?;
                let barrier = (&raw mut (*window).barrier).cast();
                sift_pdl_pg_par_barrier_init(barrier)?;
                sift_pdl_pg_par_barrier_join(phase, barrier, leader.context())?;
                parallel = leader.launch(plan.workers)?;
            }
        }
        let participants = leader.launched() + 1;
        (*s).participants = participants;
        let window = if parallel {
            sift_pdl_pg_par_barrier_await(i64::from(participants), phase)?;
            leader.shared().cast()
        } else {
            sift_pdl_pg_memory_context_alloc_zero((*s).scratch, window_bytes as u64)?
        }
        .cast::<CClaimWindow>();
        (*s).leader.window = window;
        (*window).n = 0;
        (*window).link_mode = (*(*s).build).ledger.header.link_mode;
        (*window).budget = crate::host::sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, participants, 1);
        if parallel {
            (*s).leader.arena = leader.area().cast();
            sift_pdl_pg_spool_arena_init(leader.area().cast(), CLAIM_BYTES as u64)?;
        }
        participant_begin(&mut (*s).leader)?;
        sift_pg_base::pg::pg_try_call(|| {
            sift_rs_derived_sched_dispatch(s, walk.cast(), plan.use_sort);
        })?;
        if parallel {
            leader.wait()?;
        }
        #[cfg(feature = "testing")]
        report_schedule(&*s, plan.workers, if parallel { window_bytes + arena_bytes } else { 0 });
        Ok(())
    }
}

#[cfg(feature = "testing")]
unsafe fn report_schedule(s: &CSchedule, workers: c_int, dsm: usize) {
    // SAFETY: the build and its output are live until the caller closes the schedule.
    unsafe {
        let out = (*s.build).ledger.output.cast::<crate::f2::preagg::derived_ledger_api::CDerivedOutput>();
        if !out.is_null() {
            let out = &*out;
            let spill = if !out.sort.is_null() {
                crate::host::sift_bsort_spilled_bytes(out.sort.cast())
            } else {
                pdl_spool_temp_bytes(out.records)
            };
            if spill > 0 {
                crate::host::sift_f2_build_add_derived_temp(spill);
            }
            if pdl_spool_spilled(out.pending) {
                crate::host::sift_f2_build_add_derived_temp(pdl_spool_temp_bytes(out.pending));
            }
            use crate::f2::scope::store::pg_leaf::debug1_str;
            let build = &*s.build;

            debug1_str(&format!(
                "sift preagg source: windows={} lists={} descriptors={} scratch={}",
                s.pages, s.reads, s.window, s.peak
            ));
            debug1_str(&format!(
                "sift preagg schedule: planned={workers} launched={} parts={} visits={} claims={} reads={} records={} dsm={dsm} sorted={}",
                s.participants - 1,
                s.vst.nparts,
                s.vst.visits,
                s.claimed,
                build.granules_read,
                build.ledger.n,
                i32::from(!out.sort.is_null())
            ));
            crate::host::sift_f2_build_set_derived_workers(s.participants - 1);
            crate::host::sift_f2_build_set_derived_parts(s.vst.nparts, out.written);
        }
    }
}

pub(crate) unsafe fn sift_derived_schedule(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const CDerivedBase,
    info: *const sift_abi::PgIndexInfo,
    build: *mut SiftDerivedBuildPrefix,
) -> bool {
    unsafe {
        pg_call_val(|| {
            f2c_phase_visit(151);
            let ops = derived_ops_rs(index.cast())?;
            let spec = call_ops_prepare(ops, heap, index, base, false)?.cast::<CPreaggIndexSpec>();
            let Some(spec) = spec.as_ref() else {
                return Ok(false);
            };
            if !spec.lookup.decl.is_null() || !spec.dict_leaves.is_null() {
                return Ok(false);
            }
            let old = sift_pdl_current_context();
            let scratch = mcxt_create(old, c"sift preagg schedule", true)?;
            let mut scratch_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(scratch));
            let s = palloc_pg(size_of::<CSchedule>(), true)?.cast::<CSchedule>();
            let schedule = &mut *s;
            schedule.scratch = scratch;
            schedule.leader.heap = heap;
            schedule.leader.index = index;
            schedule.leader.base = base;
            schedule.leader.spec = spec;
            schedule.build = build;
            schedule.progress = !info.is_null();
            schedule.vst.limit = if !info.is_null() { u64::MAX } else { (*build).budget };
            let mut read_buf = [0u64; 3]; // sizeof(SiftStructRead) == 24, 8-byte aligned
            sift_pdl_pg_struct_read_begin((*base).rel.cast(), read_buf.as_mut_ptr().cast())?;
            let mut scheduled = false;
            let body_res = (|| -> Result<(), SiftError> {
                let mut walk_buf = [0u64; 6]; // sizeof(SiftManifestWalk) == 48, 8-byte aligned
                sift_pdl_pg_manifest_walk_open(read_buf.as_mut_ptr().cast(), walk_buf.as_mut_ptr().cast())?;
                let more = sift_pg_base::pg::pg_try_call(|| {
                    crate::host::sift_manifest_walk_partitions(
                        walk_buf.as_ptr().cast(),
                        sift_rs_derived_sched_visit_parts,
                        s.cast(),
                    )
                })?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(old);
                let planned = if !info.is_null() {
                    sift_pdl_workers(info.cast())
                } else {
                    let pw = sift_pdl_pg_plan_create_index_workers(
                        u64::from(rel_oid(heap.cast())),
                        u64::from(rel_oid(index.cast())),
                    )?;
                    pw as i32
                };
                let walk_rel = *(walk_buf.as_ptr().cast::<*mut c_void>());
                let walk_ver = ptr::read_unaligned(walk_buf.as_ptr().cast::<u8>().add(32).cast::<u64>());
                let meta_ok = sift_pdl_pg_buffer_is_valid(walk_rel)?;
                let mut rp = SiftScheduleRunPlanC::default();
                let schedule = &mut *s;
                sift_derived_schedule_plan_run(
                    schedule.vst.nparts,
                    schedule.vst.split,
                    planned,
                    more,
                    meta_ok != 0,
                    sift_pdl_parallel_mode() != 0,
                    schedule.vst.unordered,
                    !schedule.whole.is_null(),
                    &mut rp,
                );
                scheduled = rp.scheduled;
                if scheduled {
                    let header = &mut (*build).ledger.header;
                    header.derived_state = rp.derived_state;
                    header.synced_base_manifest_version = if more { 0 } else { walk_ver };
                    run_schedule(s, walk_buf.as_ptr().cast(), rel_oid(walk_rel.cast()), info, &rp)?;
                } else if !schedule.whole.is_null() {
                    crate::host::sift_bsort_end(schedule.whole.cast());
                    schedule.whole = ptr::null_mut();
                }
                sift_pdl_pg_manifest_walk_close(walk_buf.as_mut_ptr().cast())
            })();
            let s = &mut *s;
            if !s.whole.is_null() {
                crate::host::sift_bsort_end(s.whole.cast());
                s.whole = ptr::null_mut();
            }
            let _ = sift_pdl_pg_struct_read_end(read_buf.as_mut_ptr().cast());
            scratch_mcxt.take();
            let _ = mcxt_delete(scratch);
            body_res?;
            Ok(scheduled)
        })
    }
}
