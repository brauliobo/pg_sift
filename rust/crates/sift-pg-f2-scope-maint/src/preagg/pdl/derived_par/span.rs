//! Workers of the preaggregate span schedule and the leaves its claims use.
use super::parallel::BuildWorker;
use crate::preagg::common::f2c_phase_visit;
use crate::preagg::derived::abi::SiftDerivedRecord;
use crate::preagg::derived_plan_api::sched_exec::{
    CClaimWindow, CParticipant, CSpoolRef, sift_rs_derived_sched_execute_claims,
};
use crate::preagg::pdl::derived_am::{call_ops_prepare, derived_ops_rs};
use crate::preagg::pdl::*;
use core::mem::size_of;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_core::sys::runtime::spool::RecordSpool;
pub(crate) fn sift_host_sched_phase_visit(which: c_int) {
    if (0..=5).contains(&which) {
        f2c_phase_visit(142 + which);
    }
}
pub(crate) fn sift_host_sched_barrier_lead(phase: &mut sift_pg_base::abi::engine::CParMember) {
    pg_call(|| sift_pdl_pg_par_barrier_lead(core::ptr::from_mut(phase).cast()));
}
pub(crate) fn sift_host_sched_barrier_finish(phase: &mut sift_pg_base::abi::engine::CParMember) {
    pg_call(|| sift_pdl_pg_par_barrier_finish(core::ptr::from_mut(phase).cast()));
}
pub(crate) fn sift_host_sched_build_gate(_completed: u64) {
    pg_call(|| sift_pdl_pg_f2_gate());
}
fn claim_name(index: c_int) -> Result<CString, SiftError> {
    CString::new(format!("claim-{index}")).map_err(|_| SiftError::invariant("invalid claim name"))
}
crate::scope::store::pg::pg_safe_fns! {
    claim_spool(p: &CParticipant, i: c_int, open: impl FnOnce( *mut sift_abi::handles::SiftSpoolArena, *mut sift_abi::PgSharedFileSet, *const c_char,) -> Result<*mut sift_abi::handles::SiftSpool, SiftError>,
) -> RecordSpool<SiftDerivedRecord> => { { crate::pg_result_val(None, || { let nm = claim_name(i)?; let raw = open(p.arena.cast(), (&raw mut (*p.window).files).cast(), nm.as_ptr())?; Ok(RecordSpool::from_raw(raw.cast())) }) } };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_host_sched_claim_spool_create(p: &CParticipant, i: c_int) -> RecordSpool<SiftDerivedRecord> => { { claim_spool(p, i, |arena, files, nm| sift_pdl_pg_spool_shared(arena, files, nm)) } };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_host_sched_claim_spool_open(p: &CParticipant, i: c_int, rf: &CSpoolRef,) -> RecordSpool<SiftDerivedRecord> => { { claim_spool(p, i, |arena, files, nm| sift_pdl_pg_spool_open(arena, files, nm, ptr::from_ref(rf).cast())) } };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_host_sched_claim_spool_delete(p: &CParticipant, i: c_int, rf: &CSpoolRef) => { pg_call(|| { let nm = claim_name(i)?; sift_pdl_pg_spool_delete( p.arena.cast(), (&raw mut (*p.window).files).cast(), nm.as_ptr(), ptr::from_ref(rf).cast(), ) }); };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) participant_begin(p: &mut CParticipant) -> Result<(), SiftError> => { let cur = sift_pdl_current_context(); let cx = mcxt_create(cur, c"sift derived source part", false)?; p.cx = cx; sift_pdl_pg_mem_init_sub((&raw mut p.mem).cast(), c"preagg_par_build".as_ptr().cast(), cx.cast(), 0, { (*p.window).budget } as u64)?; #[cfg(feature = "testing")] crate::f2::scope::store::pg_leaf::reset_directory_loads(); Ok(()) };
}
pub(super) fn participant_end(p: &mut CParticipant) -> Result<(), SiftError> {
    #[cfg(feature = "testing")]
    {
        crate::f2::scope::store::pg_leaf::report_participant("sift preagg", p.granules, &p.mem);
    }
    sift_pdl_pg_mem_end((&raw mut p.mem).cast())?;
    mcxt_delete(p.cx)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pdl_preagg_span_worker(seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) {
    f2c_phase_visit(149);
    // SAFETY: PostgreSQL starts the worker with its own segment and table of contents.
    pg_call(|| span_worker(seg, toc));
}

crate::scope::store::pg::pg_safe_fns! {
    span_worker(seg: *mut sift_abi::handles::DsmSegment, toc: *mut c_void) -> Result<(), SiftError> => {
// SAFETY: the leader filled the claim window before it started this worker.
    {
        let mut worker = BuildWorker::begin(toc)?;
        let window = worker.shared.cast::<CClaimWindow>();
        let base = worker.open_base((*window).refresh_heap, (*window).base)?;
        sift_pdl_pg_shared_file_set_attach((&raw mut (*window).files).cast(), seg.cast())?;
        let participant = palloc_pg(size_of::<CParticipant>(), true)?.cast::<CParticipant>();
        {
            let p = &mut *participant;
            p.heap = worker.heap;
            p.index = worker.index;
            p.base = &base;
            p.window = window;
            p.arena = worker.area.cast();
            p.who = sift_pdl_worker_number() + 1;
        }
        let worked = worker.with_snapshot(|| {
            let worked = {
                let _caller = PgMcxtGuard::switch(sift_pdl_current_context());
                work_on_claims(&mut *participant)
            };
            let left = sift_pdl_pg_par_barrier_leave((&raw mut (*participant).phase).cast());
            worked.and(left)
        });
        if !(*participant).cx.is_null() {
            let ended = participant_end(&mut *participant);
            worked.and(ended)?;
        } else {
            worked?;
        }
        worker.end(&base)
    }
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// Executes the claims of every window the leader fills until it finishes the phase.
    work_on_claims(participant: &mut CParticipant) -> Result<(), SiftError> => {
// SAFETY: `span_worker` owns the participant, whose window and base it keeps live.
    {
        let window = participant.window;
        let barrier = (&raw mut (*window).barrier).cast();
        sift_pdl_pg_par_barrier_join((&raw mut participant.phase).cast(), barrier, ptr::null_mut())?;
        let (heap, index, base) = (participant.heap, participant.index, participant.base);
        let spec = call_ops_prepare(
            derived_ops_rs(index.cast::<sift_abi::HostRel>().as_ref())?,
            sift_pg_base::pg::held(heap),
            &*index,
            &*base,
            false,
        )?;
        if spec.is_none() {
            ereport_err(PDL_ERR_OBJ_NOT_IN_STATE, "open the validated preaggregate specification", None, None)?;
        }
        participant.spec = spec.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
        while sift_pdl_pg_par_barrier_arrive((&raw mut participant.phase).cast())? != 0 {
            if (*window).n == 0 {
                return sift_pdl_pg_par_barrier_finish((&raw mut participant.phase).cast());
            }
            if participant.cx.is_null() {
                participant_begin(participant)?;
            }
            sift_pg_base::pg::pg_try_call(|| sift_rs_derived_sched_execute_claims(participant))?;
            if sift_pdl_pg_par_barrier_arrive((&raw mut participant.phase).cast())? == 0 {
                break;
            }
        }
        Ok(())
    }
    };
}
