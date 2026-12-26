//! Live C-ABI cutover replacing `src/col/f2/build/par.c`.

pub(crate) use crate::r3_core_ffi::crt::worker_par::{
    sift_par_end, sift_par_stop, sift_par_worker_end,
};
mod worker;
pub use self::worker::{sift_r3_f2_build_par, sift_r3_f2_build_worker, sift_r3_f2_build_workers};

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::build_ffi::build::{
    CBuildGens, CBuildHand, CIndexBuildResult, SIFT_F2_PHASE_WRITE, sift_r3_bld_f2_progress_phase,
    sift_r3_bld_gate_scan_try, sift_r3_bld_info_flags, sift_r3_bld_manifest_new_gen_try,
    sift_r3_bld_progress_build_phase, sift_r3_bld_stage_check_unique_try,
    sift_r3_bld_stats_on_error, sift_r3_bld_stats_set, sift_r3_bld_unique_begin_try,
    sift_r3_bld_unique_end_try, sift_r3_f2_build_begin, sift_r3_f2_build_budget,
    sift_r3_f2_build_commit_hands, sift_r3_f2_build_end, sift_r3_f2_build_note_tiny,
    sift_r3_f2_build_parts_written, sift_r3_f2_build_rows, sift_r3_f2_build_scan,
    sift_r3_f2_build_share, sift_r3_f2_build_tiny,
};
use crate::r3_f2_gp_ffi::build_ffi::commit::{
    sift_r3_f2_build_abort_ranged, sift_r3_f2_build_commit_ranged, sift_r3_f2_build_drop,
    sift_r3_f2_build_fuse_attach, sift_r3_f2_build_fuse_begin, sift_r3_f2_build_fuse_decide,
    sift_r3_f2_build_fuse_end, sift_r3_f2_build_rel, sift_r3_f2_build_stage_begin,
    sift_r3_f2_build_stage_merge, sift_r3_f2_build_stage_p1_summary,
    sift_r3_f2_build_stage_plan_claims, sift_r3_f2_build_stage_set_shared_codecs,
    sift_r3_f2_build_use_range_out, sift_r3_f2_build_use_ranges,
};
use crate::r3_f2_gp_ffi::build_ffi::stage::{stage_direct_spill_impl, stage_pool_cap_impl};
use crate::r3_f2_gp_ffi::build_ffi::stage_abi::{
    CStageClaims, CStageWorkerSlot, sift_r3_st_mem_maint_kb, sift_r3_st_progress_build_unit,
};
use crate::r3_f2_gp_ffi::build_ffi::{
    CBuildPtr, CBuildRange, CBuildRangeOut, INVALID_DSA_POINTER, SIFT_TIER_COLD_L2,
    sift_r3_bs_dsa_alloc_try, sift_r3_bs_dsa_free_try, sift_r3_bs_dsa_get_address,
    sift_r3_bs_granule_rows, sift_r3_bs_needs_unique_sort_try,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::p1_codecs_ffi::{
    CF2Rel, sift_r3_p1_build_shared_codecs, sift_r3_shared_codecs_deserialize,
    sift_r3_shared_codecs_serialize,
};
use crate::r3_f2_gp_ffi::{err_from_buf, maxalign, scope_free};

const SIFT_F2_BUILD_GENS_PER_PARTICIPANT: u64 = 4;
const DSA_MIN_SEGMENT_SIZE: usize = 262_144;
const DSA_DEFAULT_INIT_SEGMENT_SIZE: usize = 1_048_576;
const DSA_MAX_SEGMENT_SIZE: usize = 1_099_511_627_776;

/// C-ABI mirror of `SortCoordinateData` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSortCoordinateData {
    pub is_worker: bool,
    pub _pad: [u8; 3],
    pub n_participants: c_int,
    pub sharedsort: *mut c_void,
}

/// C-ABI mirror of `SiftParLeader` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParLeader {
    pub pcxt: *mut c_void,
    pub _f8: u64,
    pub snapshot: *mut c_void,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub _tail: [u64; 2],
}

/// C-ABI mirror of `SiftParWorker` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParWorker {
    pub _f0: u64,
    pub shared: *mut c_void,
    pub parts: *mut c_void,
    pub heap: *mut c_void,
    pub index: *mut c_void,
    pub info: *mut c_void,
    pub snapshot: *mut c_void,
    pub _f56: u64,
    pub restored: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `SiftParMember` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CParMember {
    pub raw: [u64; 4],
}

/// Internal DSM layout for parallel F2 build (`SiftParCommon` at offset 0).
#[repr(C)]
#[derive(Debug)]
pub struct CF2BuildShared {
    pub common: [u8; 44],
    pub _pad0: u32,
    pub derived_stamps: [u8; 48],
    pub derived_probe_offset: usize,
    pub nparticipants: c_int,
    pub _pad1: u32,
    pub sort_offset: usize,
    pub range_offset: usize,
    pub range_parts_offset: usize,
    pub dsa_offset: usize,
    pub dsa_size: usize,
    pub dsa_tranche: c_int,
    pub range_count: c_int,
    pub staged: bool,
    pub _pad2: [u8; 7],
    pub est_stage_bytes: usize,
    pub direct_spill: bool,
    pub file_private: bool,
    pub _pad3: [u8; 6],
    pub shared_codecs_dp: u64,
    pub shared_codecs_len: usize,
    pub tiny: bool,
    pub _pad4: [u8; 7],
    pub fuse_dp: u64,
    pub gens: CBuildGens,
    pub commit_tranche: c_int,
    pub commit_lock: [u8; 16],
    pub fileset: [u8; 52],
    pub _pad5: u32,
    pub claims: CStageClaims,
    pub unique_next: AtomicU32,
    pub _pad6: u32,
    pub pool_used: AtomicU64,
    pub mutex: u8,
    pub _pad7: [u8; 7],
    pub reltuples: f64,
    pub indexed: u64,
    pub phase: [u8; 56],
    pub stage_stats: [u8; 120],
    pub parts_written: AtomicU32,
    pub worker_entity_batches: c_int,
}

const _: () = assert!(core::mem::size_of::<CSortCoordinateData>() == 16);
const _: () = assert!(core::mem::size_of::<CParLeader>() == 56);
const _: () = assert!(core::mem::size_of::<CParWorker>() == 72);
const _: () = assert!(core::mem::size_of::<CParMember>() == 32);

struct ParLayout {
    scan_end: usize,
    sort_bytes: usize,
    range_offset: usize,
    range_parts_offset: usize,
    dsa_offset: usize,
    dsa_size: usize,
    shared_size: usize,
    parts_size: usize,
    staged: bool,
}

#[inline]
fn run_status(err: *mut SiftErrBuf, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

#[inline]
fn check_host(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st == SiftStatus::Ok {
        Ok(())
    } else {
        Err(err_from_buf(st, eb))
    }
}

#[inline]
fn bufferalign(n: usize) -> usize {
    (n + 31) & !31
}

#[inline]
unsafe fn scan_of(sh: *mut CF2BuildShared) -> *mut c_void {
    // SAFETY: `sh` points to the shared DSM segment with space after `BUFFERALIGN(sizeof(CF2BuildShared))`.
    unsafe {
        sh.cast::<u8>()
            .add(bufferalign(core::mem::size_of::<CF2BuildShared>()))
            .cast()
    }
}

#[inline]
unsafe fn range_out_of(sh: *mut CF2BuildShared) -> *mut CBuildRangeOut {
    // SAFETY: `sh.range_parts_offset` is a valid aligned offset in the DSM segment.
    unsafe { sh.cast::<u8>().add((*sh).range_parts_offset).cast() }
}

#[inline]
pub unsafe fn sift_r3_par_barrier_join(member: *mut CParMember, bar: *mut u8, pcxt: *mut c_void) {
    unsafe {
        crate::r3_core_ffi::parbuild::sift_par_barrier_join(member.cast(), bar.cast(), pcxt);
    }
}
#[inline]
pub unsafe fn sift_r3_par_barrier_finish(member: *mut CParMember) {
    unsafe { crate::r3_core_ffi::parbuild::sift_par_barrier_finish(member.cast()) };
}
#[inline]
pub unsafe fn sift_r3_par_barrier_leave(member: *mut CParMember) {
    unsafe { crate::r3_core_ffi::parbuild::sift_par_barrier_leave(member.cast()) };
}
#[inline]
pub unsafe fn sift_r3_par_lwlock_init(lock: *mut u8, tranche: c_int) {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_lwlock_init(lock.cast(), tranche) };
}

#[inline]
pub unsafe fn sift_r3_par_stop(ldr: *mut CParLeader) {
    unsafe { sift_par_stop(ldr.cast()) };
}
#[inline]
pub unsafe fn sift_r3_par_end(ldr: *mut CParLeader) {
    unsafe { sift_par_end(ldr.cast()) };
}
#[inline]
pub unsafe fn sift_r3_par_cv_cancel_sleep() {
    unsafe { ConditionVariableCancelSleep() };
}
#[inline]
pub unsafe fn sift_r3_par_fuse_size(fz: *const c_void) -> usize {
    unsafe { sift_f2_scope_fuse_size(fz) }
}
#[inline]
pub unsafe fn sift_r3_par_worker_end(w: *mut CParWorker) {
    unsafe { sift_par_worker_end(w.cast()) };
}

pub use crate::r3_f2_gp_ffi::build_ffi::pg_par_val::{
    sift_r3_par_add_worker_batches, sift_r3_par_barrier_arrive_try, sift_r3_par_barrier_await_try,
    sift_r3_par_barrier_init, sift_r3_par_barrier_lead_try, sift_r3_par_beginscan_parallel_try,
    sift_r3_par_bulk_file_private, sift_r3_par_commit_tranche_try, sift_r3_par_common_init,
    sift_r3_par_dsa_attach_in_place_try, sift_r3_par_dsa_create_in_place_try,
    sift_r3_par_dsa_detach, sift_r3_par_dsa_min_size, sift_r3_par_enter_try,
    sift_r3_par_fileset_attach_try, sift_r3_par_fileset_init_try, sift_r3_par_fuse_par_cleanup_try,
    sift_r3_par_fuse_par_leader_try, sift_r3_par_fuse_par_worker_try, sift_r3_par_fuse_share_try,
    sift_r3_par_init_scan_try, sift_r3_par_launch_try, sift_r3_par_merge_worker_batches,
    sift_r3_par_pcxt_nworkers, sift_r3_par_pcxt_seg, sift_r3_par_scan_est_try,
    sift_r3_par_set_col_workers, sift_r3_par_setup_try, sift_r3_par_spin_acquire,
    sift_r3_par_spin_init, sift_r3_par_spin_release, sift_r3_par_stage_dsa_tranche_try,
    sift_r3_par_tranche_register, sift_r3_par_tuplesort_attach_try, sift_r3_par_tuplesort_est,
    sift_r3_par_tuplesort_init_try, sift_r3_par_wait_try, sift_r3_par_worker_begin_try,
    sift_r3_par_worker_clear_abort, sift_r3_par_worker_enter_globals,
    sift_r3_par_worker_leave_globals, sift_r3_par_worker_number, sift_r3_par_worker_register_abort,
    sift_r3_par_workers_info_try,
};

#[allow(non_snake_case)]
#[inline]
unsafe fn ConditionVariableCancelSleep() {
    let _ = unsafe { crate::pg::externs::ConditionVariableCancelSleep() };
}

#[inline]
unsafe fn sift_f2_scope_fuse_size(fz: *const c_void) -> usize {
    unsafe { crate::f2::scope::store::build_fused_rt::sift_f2_scope_fuse_size(fz.cast()) }
}

unsafe fn add_counts(sh: &mut CF2BuildShared, reltuples: f64, indexed: u64, parts_written: c_int) {
    // SAFETY: `sh.mutex` is initialized.
    unsafe {
        sift_r3_par_spin_acquire(&mut sh.mutex);
        sh.reltuples += reltuples;
        sh.indexed += indexed;
        sift_r3_par_add_worker_batches(&mut sh.worker_entity_batches);
        sift_r3_par_spin_release(&mut sh.mutex);
        if parts_written > 0 {
            sh.parts_written
                .fetch_add(parts_written as u32, Ordering::SeqCst);
        }
    }
}

unsafe fn leader_publish_codecs(
    sh: &mut CF2BuildShared,
    leader: *mut c_void,
    slots: *mut CStageWorkerSlot,
    dsa: *mut c_void,
    pcxt: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: `sh`, `leader`, `slots`, `dsa`, `pcxt` are valid.
    unsafe {
        let npart = sift_r3_par_pcxt_nworkers(pcxt) + 1;
        let mut local_sums: Vec<*const crate::r3_f2_gp_ffi::p1_codecs_ffi::CP1WorkerSummary> =
            vec![ptr::null(); npart as usize];
        let mut blobs = vec![ptr::null(); npart as usize];
        let mut lens = vec![0usize; npart as usize];
        local_sums[0] = sift_r3_f2_build_stage_p1_summary(leader).cast();
        for w in 1..npart as usize {
            let sl = &*slots.add(w);
            if sl.p1_dp != INVALID_DSA_POINTER {
                blobs[w] = sift_r3_bs_dsa_get_address(dsa, sl.p1_dp);
                lens[w] = sl.p1_len;
            }
        }
        let mut eb = SiftErrBuf::zeroed();
        let mut sc = ptr::null_mut();
        check_host(
            sift_r3_p1_build_shared_codecs(
                sift_r3_f2_build_rel(leader).cast::<CF2Rel>(),
                SIFT_TIER_COLD_L2,
                local_sums.as_ptr(),
                blobs.as_ptr(),
                lens.as_ptr(),
                npart,
                &mut sc,
                &mut eb,
            ),
            &eb,
        )?;
        for w in 1..npart as usize {
            let sl = &mut *slots.add(w);
            if sl.p1_dp != INVALID_DSA_POINTER {
                check_host(sift_r3_bs_dsa_free_try(dsa, sl.p1_dp, &mut eb), &eb)?;
                sl.p1_dp = INVALID_DSA_POINTER;
            }
        }
        let mut sc_blob = ptr::null_mut();
        let mut sc_len = 0usize;
        check_host(
            sift_r3_shared_codecs_serialize(sc, &mut sc_blob, &mut sc_len, &mut eb),
            &eb,
        )?;
        let mut sc_dp = INVALID_DSA_POINTER;
        let ast = sift_r3_bs_dsa_alloc_try(dsa, sc_len, &mut sc_dp, &mut eb);
        if ast != SiftStatus::Ok {
            scope_free(sc_blob);
            return Err(err_from_buf(ast, &eb));
        }
        ptr::copy_nonoverlapping(
            sc_blob.cast::<u8>(),
            sift_r3_bs_dsa_get_address(dsa, sc_dp).cast::<u8>(),
            sc_len,
        );
        scope_free(sc_blob);
        sift_r3_f2_build_stage_set_shared_codecs(leader, sc.cast());

        let mut fz = ptr::null_mut();
        check_host(
            sift_r3_f2_build_fuse_decide(leader, sc.cast(), npart, &mut fz, &mut eb),
            &eb,
        )?;
        if !fz.is_null() {
            let fsz = sift_r3_par_fuse_size(fz);
            let mut fdp = INVALID_DSA_POINTER;
            check_host(sift_r3_bs_dsa_alloc_try(dsa, fsz, &mut fdp, &mut eb), &eb)?;
            sh.fuse_dp = fdp;
            check_host(
                sift_r3_par_fuse_share_try(
                    fz,
                    sift_r3_bs_dsa_get_address(dsa, fdp),
                    sh.fileset.as_mut_ptr(),
                    pcxt,
                    &mut eb,
                ),
                &eb,
            )?;
        }
        sh.shared_codecs_dp = sc_dp;
        sh.shared_codecs_len = sc_len;
        check_host(
            sift_r3_f2_build_stage_plan_claims(
                leader,
                (&mut sh.claims as *mut CStageClaims).cast(),
                &mut eb,
            ),
            &eb,
        )?;
        Ok(fz)
    }
}

unsafe fn worker_take_codecs(
    sh: &CF2BuildShared,
    bs: *mut c_void,
    dsa: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `sh`, `bs`, `dsa` are valid.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut sc = ptr::null_mut();
        check_host(
            sift_r3_shared_codecs_deserialize(
                sift_r3_f2_build_rel(bs).cast::<CF2Rel>(),
                sift_r3_bs_dsa_get_address(dsa, sh.shared_codecs_dp),
                sh.shared_codecs_len,
                &mut sc,
                &mut eb,
            ),
            &eb,
        )?;
        sift_r3_f2_build_stage_set_shared_codecs(bs, sc.cast());
        if sh.fuse_dp != INVALID_DSA_POINTER {
            let who = sift_r3_par_worker_number() + 1;
            check_host(
                sift_r3_f2_build_fuse_attach(
                    bs,
                    sift_r3_bs_dsa_get_address(dsa, sh.fuse_dp),
                    sh.fileset.as_ptr().cast_mut().cast(),
                    who,
                    &mut eb,
                ),
                &eb,
            )?;
        }
        Ok(())
    }
}

unsafe fn compute_layout(
    staged: bool,
    leader: *const c_void,
    snapshot: *mut c_void,
    nworkers: c_int,
) -> Result<ParLayout, SiftError> {
    // SAFETY: `leader` is a valid `SiftF2Build`.
    unsafe {
        let b = CBuildPtr(leader.cast_mut().cast());
        let nranges = if staged { *b.ranges() as usize } else { 0 };
        let slot_sz = if staged {
            core::mem::size_of::<CStageWorkerSlot>()
        } else {
            core::mem::size_of::<CBuildHand>()
        };
        let parts_size = slot_sz * ((nworkers + 1) as usize);
        let mut eb = SiftErrBuf::zeroed();
        let mut usort = false;
        check_host(
            sift_r3_bs_needs_unique_sort_try(leader, &mut usort, &mut eb),
            &eb,
        )?;
        let sort_bytes = if usort {
            sift_r3_par_tuplesort_est(nworkers + 1)
        } else {
            0
        };
        let mut pscan_est = 0usize;
        check_host(
            sift_r3_par_scan_est_try(b.heap(), snapshot, &mut pscan_est, &mut eb),
            &eb,
        )?;
        let scan_end = bufferalign(bufferalign(core::mem::size_of::<CF2BuildShared>()) + pscan_est);
        let range_offset = maxalign(scan_end + sort_bytes);
        let range_parts_offset =
            maxalign(range_offset + nranges * core::mem::size_of::<CBuildRange>());
        let dsa_offset =
            maxalign(range_parts_offset + nranges * core::mem::size_of::<CBuildRangeOut>());
        let dsa_size = if staged {
            maxalign(sift_r3_par_dsa_min_size().max(64 * 1024))
        } else {
            0
        };
        let shared_size = dsa_offset + dsa_size;
        Ok(ParLayout {
            scan_end,
            sort_bytes,
            range_offset,
            range_parts_offset,
            dsa_offset,
            dsa_size,
            shared_size,
            parts_size,
            staged,
        })
    }
}

unsafe fn init_shared(
    ldr: &CParLeader,
    lay: &ParLayout,
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    leader: *mut c_void,
    nworkers: c_int,
    sort: &mut CSortCoordinateData,
) -> Result<*mut CF2BuildShared, SiftError> {
    // SAFETY: `ldr.shared` and `ldr.parts` are allocated to `lay` sizes.
    unsafe {
        let b = CBuildPtr(leader.cast());
        let sh_ptr = ldr.shared.cast::<CF2BuildShared>();
        ptr::write_bytes(ldr.parts.cast::<u8>(), 0, lay.parts_size);
        ptr::write_bytes(sh_ptr, 0, 1);
        let sh = &mut *sh_ptr;
        sift_r3_par_common_init(sh.common.as_mut_ptr(), heap, index, concurrent);
        sh.nparticipants = nworkers + 1;
        sh.file_private = sift_r3_par_bulk_file_private(index);
        sh.range_offset = lay.range_offset;
        sh.range_parts_offset = lay.range_parts_offset;
        sh.dsa_offset = lay.dsa_offset;
        sh.dsa_size = lay.dsa_size;
        sh.range_count = *b.ranges();
        sh.staged = lay.staged;
        sh.shared_codecs_dp = INVALID_DSA_POINTER;
        sh.fuse_dp = INVALID_DSA_POINTER;

        /* Copy derived.stamps (48B at derived+16) and derived.probe (ptr@64, bytes@72) */
        let drv = b.derived_ptr().cast::<u8>();
        ptr::copy_nonoverlapping(drv.add(16), sh.derived_stamps.as_mut_ptr(), 48);
        let probe_bytes = *drv.add(72).cast::<usize>();
        if probe_bytes > 0 {
            let probe = *drv.add(64).cast::<*const u8>();
            sh.derived_probe_offset = lay.shared_size;
            ptr::copy_nonoverlapping(
                probe,
                sh_ptr.cast::<u8>().add(sh.derived_probe_offset),
                probe_bytes,
            );
        }

        sift_r3_par_spin_init(&mut sh.mutex);
        sift_r3_par_barrier_init(sh.phase.as_mut_ptr());
        let seg = sift_r3_par_pcxt_seg(ldr.pcxt);
        let mut eb = SiftErrBuf::zeroed();

        if lay.staged {
            let worker_budget =
                sift_r3_f2_build_budget(sh.nparticipants, if lay.sort_bytes > 0 { 2 } else { 1 })
                    as usize;
            let pool_cap = stage_pool_cap_impl(worker_budget);
            let maint_cap = (sift_r3_st_mem_maint_kb() * 1024 * 3 / 4).max(64 * 1024);
            let total_pool_cap = (pool_cap * (sh.nparticipants as usize)).min(maint_cap);
            let est_comp = *b.field::<f64>(8256);
            let init_seg = pool_cap.clamp(DSA_MIN_SEGMENT_SIZE, DSA_DEFAULT_INIT_SEGMENT_SIZE);
            let mut first_gen = 0u64;
            check_host(
                sift_r3_bld_manifest_new_gen_try(index, *b.ranges(), &mut first_gen, &mut eb),
                &eb,
            )?;

            sh.direct_spill = stage_direct_spill_impl(est_comp, total_pool_cap);
            sh.est_stage_bytes = est_comp as usize;
            sh.gens.first = first_gen;
            sh.gens.end = first_gen + (*b.ranges() as u64);
            sh.gens.next.store(sh.gens.end, Ordering::Relaxed);
            ptr::copy_nonoverlapping(
                (*b.splits()).cast::<u8>(),
                sh_ptr.cast::<u8>().add(lay.range_offset),
                (*b.ranges() as usize) * core::mem::size_of::<CBuildRange>(),
            );
            let rout = range_out_of(sh_ptr);
            ptr::write_bytes(rout, 0, *b.ranges() as usize);
            for i in 0..(*b.ranges() as usize) {
                (*rout.add(i)).parts_ref = INVALID_DSA_POINTER;
                (*rout.add(i)).dels_ref = INVALID_DSA_POINTER;
            }
            check_host(
                sift_r3_par_fileset_init_try(sh.fileset.as_mut_ptr(), seg, &mut eb),
                &eb,
            )?;
            sh.pool_used.store(0, Ordering::Relaxed);
            sh.unique_next.store(0, Ordering::Relaxed);
            check_host(
                sift_r3_par_stage_dsa_tranche_try(&mut sh.dsa_tranche, &mut eb),
                &eb,
            )?;
            let dsa_place = sh_ptr.cast::<u8>().add(lay.dsa_offset).cast();
            check_host(
                sift_r3_par_dsa_create_in_place_try(
                    dsa_place,
                    lay.dsa_size,
                    sh.dsa_tranche,
                    seg,
                    init_seg,
                    DSA_MAX_SEGMENT_SIZE,
                    &mut eb,
                ),
                &eb,
            )?;
        } else {
            let ngen = (SIFT_F2_BUILD_GENS_PER_PARTICIPANT as c_int) * sh.nparticipants;
            let mut first_gen = 0u64;
            check_host(
                sift_r3_bld_manifest_new_gen_try(index, ngen, &mut first_gen, &mut eb),
                &eb,
            )?;
            check_host(
                sift_r3_par_commit_tranche_try(&mut sh.commit_tranche, &mut eb),
                &eb,
            )?;
            sift_r3_par_lwlock_init(sh.commit_lock.as_mut_ptr(), sh.commit_tranche);
            sh.gens.next.store(first_gen, Ordering::Relaxed);
            sh.gens.end = first_gen + (ngen as u64);
        }

        check_host(
            sift_r3_par_init_scan_try(heap, scan_of(sh_ptr), ldr.snapshot, &mut eb),
            &eb,
        )?;
        if lay.sort_bytes > 0 {
            sh.sort_offset = lay.scan_end;
            sort.sharedsort = sh_ptr.cast::<u8>().add(lay.scan_end).cast();
            check_host(
                sift_r3_par_tuplesort_init_try(sort.sharedsort, sh.nparticipants, seg, &mut eb),
                &eb,
            )?;
        }
        Ok(sh_ptr)
    }
}
