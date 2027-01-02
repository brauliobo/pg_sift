use super::pg::val_rows::{Candidate, Inserter, ValidationScan};
use crate::abi::SIFT_BUDGET_MAINT_MEM;
use crate::c::{limit_of, sift_host_mem_budget_bytes};
use crate::f2::consts::{VALIDATE_QUEUE_BYTES, VALIDATE_STORE_KB};
use crate::f2::storage::abi::consts::VALIDATE_BLOCKS_PER_WORD;
use crate::f2::storage::build::core::par::{
    CParLeader, CParWorker, cancel_wait, sift_r3_par_common_init, sift_r3_par_enter_try, sift_r3_par_spin_acquire,
    sift_r3_par_spin_init, sift_r3_par_spin_release, sift_r3_par_wait_try, sift_r3_par_worker_begin_try,
    sift_r3_par_worker_number,
};
use crate::f2::storage::codec::p1::sift_r3_p1_ctx_mem_allocated;
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::common::{maxalign, scope_alloc, scope_free};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::RelFields as _;
const VALIDATE_STORE_PAYLOAD_KB: c_int = ((VALIDATE_STORE_KB - 64) / 2) as c_int;
const VALIDATE_PARTICIPANT_KB: usize = 64 + 64 + 64 + 16;
const SNAPSHOT_DATA_SIZE: usize = 104;
const BUFFER_USAGE_SIZE: usize = 128;
const WAL_USAGE_SIZE: usize = 32;
pub use sift_f2_part::build_core_validate_abi_types::{CBuildSnapshot, CValidateIndexState, CValidationPlan};
#[repr(C)]
#[derive(Debug)]
pub struct CValidationShared {
    pub common: [u8; 44],
    pub _pad0: u32,
    pub plan_offset: usize,
    pub scanned: AtomicU64,
    pub blocks: AtomicU64,
}
#[repr(C)]
#[derive(Debug)]
pub struct CCandidateRows {
    pub cx: *mut sift_abi::HostMemCtx,
    pub peak: usize,
    pub rows: *mut sift_pg_sys::pg::Tuplestorestate,
    pub desc: *mut sift_abi::PgTupleDesc,
}
const _: () = assert!(core::mem::size_of::<CValidationShared>() == 72);
#[inline]
fn plan_size(capacity: u32) -> usize {
    core::mem::size_of::<CValidationPlan>() + (capacity as usize) * 8
}
#[inline]
fn window_size(plan: &CValidationPlan, start: u32) -> u32 {
    plan.capacity.min(plan.nwords - start)
}
#[inline]
fn plan_words_mut(plan: &mut CValidationPlan, count: usize) -> &mut [u64] {
    unsafe {
        let raw = opt_slice_mut(ptr::from_mut(plan).cast::<u8>(), plan_size(count as u32));
        opt_slice_mut(raw[core::mem::size_of::<CValidationPlan>()..].as_mut_ptr().cast(), count)
    }
}
pub use crate::f2::storage::build::core::pg::par_val::{
    sift_r3_val_cands_begin_try, sift_r3_val_cands_collect_try, sift_r3_val_cands_insert_end_try,
    sift_r3_val_capture_try, sift_r3_val_concurrent_scan_try, sift_r3_val_debug_query_len, sift_r3_val_est_snap_space,
    sift_r3_val_file_close, sift_r3_val_file_read_try, sift_r3_val_file_write_try, sift_r3_val_fill_vm_window_try,
    sift_r3_val_heap_blocks, sift_r3_val_ins_begin_try, sift_r3_val_ins_end, sift_r3_val_launch_workers_try,
    sift_r3_val_log_done, sift_r3_val_mq_create_receivers_try, sift_r3_val_open_temp_try,
    sift_r3_val_progress_finish_try, sift_r3_val_progress_incr_blocks, sift_r3_val_progress_start_try,
    sift_r3_val_release_vm_buf, sift_r3_val_restore_snap_try, sift_r3_val_scan_tidrange_try, sift_r3_val_setup_par_try,
    sift_r3_val_snapshot_usage, sift_r3_val_worker_mq_attach_try, sift_r3_val_workers_try,
};
fn plan_validation(heap: &HostRel, spill: &mut c_int) -> Result<*mut CValidationPlan, SiftError> {
    unsafe {
        let nblocks = (*heap.as_ptr()).blocks()?;
        let nwords = (nblocks as u64).div_ceil(64) as u32;
        let capacity = limit_of(c"validation_words", 1024) as u32;
        let plan_ptr = scope_alloc(plan_size(capacity), true)?.leak().as_mut_ptr().cast::<CValidationPlan>();
        let plan = &mut *plan_ptr;
        plan.nwords = nwords;
        plan.capacity = capacity;
        sift_r3_par_spin_init(&mut plan.lock);
        sift_pg_sys::pg::ConditionVariableInit(plan.ready.as_mut_ptr().cast());
        if nwords > capacity {
            *spill = sift_r3_val_open_temp_try()?;
        }
        let mut vm_buf: c_int = 0;
        let loop_res = (|| -> Result<(), SiftError> {
            for start in (0..nwords).step_by(capacity as usize) {
                let count = window_size(plan, start);
                let words = plan_words_mut(plan, count as usize);
                sift_pg_base::pg::check_interrupts()?;
                let sel = sift_r3_val_fill_vm_window_try(heap, &mut vm_buf, nblocks, start, words)?;
                if *spill >= 0 {
                    sift_r3_val_file_write_try(*spill, words, (start as i64) * 8)?;
                }
                plan.selected += sel;
            }
            Ok(())
        })();
        sift_r3_val_release_vm_buf(vm_buf);
        loop_res?;
        plan.end = if *spill < 0 { nwords } else { 0 };
        plan.windows = u32::from(plan.end != 0);
        Ok(plan_ptr)
    }
}
fn claim_word(
    plan: &mut CValidationPlan,
    spill: c_int,
    base_out: &mut u32,
    word_out: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        use sift_pg_sys::pg;
        let plan_ptr = ptr::from_mut(plan);
        let cv = (&raw mut (*plan_ptr).ready).cast();
        let mut waiting = false;
        loop {
            sift_r3_par_spin_acquire(&mut (*plan_ptr).lock);
            let pos = (*plan_ptr).next;
            if pos < (*plan_ptr).end {
                let cap = (*plan_ptr).capacity as usize;
                *word_out = plan_words_mut(&mut *plan_ptr, cap)[(pos as usize) % cap];
                *base_out = pos * VALIDATE_BLOCKS_PER_WORD;
                (*plan_ptr).next += 1;
                sift_r3_par_spin_release(&mut (*plan_ptr).lock);
                if waiting {
                    cancel_wait();
                }
                return Ok(true);
            } else if pos < (*plan_ptr).nwords {
                sift_r3_par_spin_release(&mut (*plan_ptr).lock);
                if spill < 0 {
                    sift_pg_base::pg::guard(|| pg::ConditionVariableSleep(cv, pg::PG_WAIT_EXTENSION))?;
                    waiting = true;
                } else {
                    let count = (*plan_ptr).capacity.min((*plan_ptr).nwords - pos);
                    let words = plan_words_mut(&mut *plan_ptr, count as usize);
                    sift_r3_val_file_read_try(spill, words, (pos as i64) * 8)?;
                    sift_r3_par_spin_acquire(&mut (*plan_ptr).lock);
                    (*plan_ptr).end += count;
                    (*plan_ptr).windows += 1;
                    sift_r3_par_spin_release(&mut (*plan_ptr).lock);
                    pg::ConditionVariableBroadcast(cv);
                }
                continue;
            }
            sift_r3_par_spin_release(&mut (*plan_ptr).lock);
            if waiting {
                cancel_wait();
            }
            return Ok(false);
        }
    }
}

fn scan_candidates(
    heap: &HostRel,
    index: &HostRel,
    snapshot: &HostSnap,
    plan: &mut CValidationPlan,
    build_snap: &sift_pg_sys::pg::SnapshotData,
    mut candidate: Candidate<'_>,
    spill: c_int,
    total: &AtomicU64,
) -> Result<(), SiftError> {
    let mut scan = ValidationScan::begin(heap, snapshot)?;
    let mut completed = 0u32;
    let res = (|| -> Result<(), SiftError> {
        let (mut base, mut bits) = (0u32, 0u64);
        while claim_word(plan, spill, &mut base, &mut bits)? {
            let progress = bits.count_ones();
            sift_pg_base::pg::check_interrupts()?;
            while bits != 0 {
                let first = bits.trailing_zeros();
                let rest = !(bits >> first);
                let count = if rest != 0 { rest.trailing_zeros() } else { VALIDATE_BLOCKS_PER_WORD };
                let end = first + count;
                if !sift_r3_val_scan_tidrange_try(
                    heap,
                    index,
                    Some(snapshot),
                    &mut scan,
                    build_snap,
                    base + first,
                    base + end - 1,
                    &mut candidate,
                )? {
                    return Ok(());
                }
                bits = if end < VALIDATE_BLOCKS_PER_WORD { bits & (u64::MAX << end) } else { 0 };
            }
            completed += progress;
            (crate::host::bindings().crt.sift_progress_build_count)(completed.into(), plan.selected.into());
            if progress != 0 {
                sift_r3_val_progress_incr_blocks(progress);
            }
        }
        Ok(())
    })();
    sift_r3_par_spin_acquire(&mut plan.lock);
    plan.completed += completed;
    sift_r3_par_spin_release(&mut plan.lock);
    let scanned = scan.end()?;
    total.fetch_add(scanned, Ordering::SeqCst);
    res
}
fn validation_bytes(plan: &CValidationPlan, build: usize, reference: usize, workers: c_int) -> usize {
    let w = workers as usize;
    let local = VALIDATE_PARTICIPANT_KB * 1024 + build + SNAPSHOT_DATA_SIZE;
    let mut bytes =
        core::mem::size_of::<CBuildSnapshot>() + build + reference + plan_size(plan.capacity) + (w + 1) * local;
    if w > 0 {
        let qlen = sift_r3_val_debug_query_len();
        bytes += VALIDATE_STORE_KB * 1024
            + w * VALIDATE_QUEUE_BYTES
            + plan_size(plan.capacity)
            + maxalign(core::mem::size_of::<CValidationShared>() + build)
            + (2 * w + 1) * reference
            + qlen
            + core::mem::size_of::<CParLeader>()
            + w * (SNAPSHOT_DATA_SIZE + BUFFER_USAGE_SIZE + WAL_USAGE_SIZE);
    }
    bytes
}

fn validate_parallel(
    heap: &HostRel,
    index: &HostRel,
    ins: &mut Inserter,
    state: &mut CValidateIndexState,
    snapshot: Option<&HostSnap>,
    build: &CBuildSnapshot,
    plan_ptr: &mut CValidationPlan,
    spill: c_int,
    workers: c_int,
    worker_blocks: &mut u64,
) -> Result<c_int, SiftError> {
    unsafe {
        let ldr = sift_r3_par_enter_try(false)?;
        let offset = maxalign(core::mem::size_of::<CValidationShared>() + build.bytes);
        if !sift_r3_val_setup_par_try(
            &mut *ldr,
            workers,
            offset + plan_size(plan_ptr.capacity),
            (workers as usize) * VALIDATE_QUEUE_BYTES,
            snapshot,
        )? {
            return Ok(0);
        }
        let sh_ptr = (*ldr).shared.cast::<CValidationShared>();
        sift_r3_par_common_init(&mut (*sh_ptr).common, heap, index, true);
        (*sh_ptr).plan_offset = offset;
        (*sh_ptr).scanned.store(0, Ordering::Relaxed);
        (*sh_ptr).blocks.store(0, Ordering::Relaxed);
        let build_bytes =
            opt_slice(ptr::from_ref(build).cast::<u8>(), core::mem::size_of::<CBuildSnapshot>() + build.bytes);
        let build_raw = &build_bytes[core::mem::size_of::<CBuildSnapshot>()..];
        let sh_bytes = opt_slice_mut(sh_ptr.cast::<u8>(), offset + plan_size(plan_ptr.capacity));
        let sh_hdr = core::mem::size_of::<CValidationShared>();
        sh_bytes[sh_hdr..sh_hdr + build.bytes].copy_from_slice(build_raw);
        let plan_len = plan_size(plan_ptr.end);
        sh_bytes[offset..offset + plan_len].copy_from_slice(opt_slice(ptr::from_ref(plan_ptr).cast::<u8>(), plan_len));
        let parts = opt_slice_mut((*ldr).parts.cast::<u8>(), workers as usize * VALIDATE_QUEUE_BYTES);
        sift_r3_val_mq_create_receivers_try(parts)?;
        let launched = sift_r3_val_launch_workers_try(&mut *ldr)?;
        if launched == 0 {
            (crate::host::bindings().crt.sift_par_end)(ldr.cast());
            return Ok(0);
        }
        let mut c = CCandidateRows { cx: ptr::null_mut(), peak: 0, rows: ptr::null_mut(), desc: ptr::null_mut() };
        let par_res = (|| -> Result<(), SiftError> {
            let claims = sh_bytes[offset..].as_mut_ptr().cast::<CValidationPlan>();
            c.cx = sift_pg_base::pg::mcxt::mcxt_create_small(ptr::null_mut(), c"sift validation candidates")?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(c.cx);
            let cres = sift_r3_val_cands_begin_try(VALIDATE_STORE_PAYLOAD_KB);
            c.peak = sift_r3_p1_ctx_mem_allocated(&*c.cx);
            drop(_mcxt);
            let (desc, rows) = cres?;
            c.desc = desc.cast();
            c.rows = rows;
            let build_snap = sift_r3_val_restore_snap_try(build_raw)?;
            scan_candidates(
                heap,
                index,
                snapshot.ok_or_else(|| SiftError::invariant("missing validation snapshot"))?,
                &mut *claims,
                &*build_snap.cast(),
                Candidate::Collect(&mut c),
                spill,
                &(*sh_ptr).scanned,
            )?;
            sift_r3_val_cands_collect_try(&*ldr, &mut c)?;
            sift_r3_par_wait_try(&mut *ldr)?;
            plan_ptr.windows = (*claims).windows;
            plan_ptr.next = (*claims).next;
            plan_ptr.completed = (*claims).completed;
            state.htups = (*sh_ptr).scanned.load(Ordering::Relaxed) as f64;
            *worker_blocks = (*sh_ptr).blocks.load(Ordering::Relaxed);
            Ok(())
        })();
        (crate::host::bindings().crt.sift_par_end)(ldr.cast());
        par_res?;
        sift_r3_val_cands_insert_end_try(ins, snapshot, &c)?;
        pg_mcxt_delete(c.cx);
        Ok(launched)
    }
}
pub fn sift_r3_f2_concurrent_build_scan(
    heap: &HostRel,
    index: &HostRel,
    scan: Option<&sift_abi::HostIndexScan>,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = sift_r3_val_concurrent_scan_try(heap, index, scan)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_f2_validation_capture(
    scan: *mut sift_abi::handles::SiftAggScan,
    ctx: *mut c_void,
    out: *mut *mut CBuildSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = sift_r3_val_capture_try(&*scan.cast::<sift_abi::HostIndexScan>(), &*ctx.cast())?;
            Ok(())
        })
    }
}
pub use crate::f2::storage::build::core::pg::par_val::sift_r3_val_heap_blocks as sift_f2_validation_heap_blocks;
pub unsafe fn sift_rs_f2_validate_worker(p_0: *mut sift_abi::handles::DsmSegment, p_1: *mut c_void) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(core::ptr::null_mut(), || {
            sift_r3_f2_validate_worker(&mut *p_0.cast(), &mut *p_1.cast())
        })
    };
}
pub fn sift_r3_f2_validate_worker(
    seg: &mut sift_pg_sys::pg::dsm_segment,
    toc: &mut sift_pg_sys::pg::shm_toc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut w = CParWorker::default();
        sift_r3_par_worker_begin_try(&mut w, toc)?;
        let sh_ptr = w.shared.cast::<CValidationShared>();
        let worker_idx = sift_r3_par_worker_number() as usize;
        let parts = opt_slice_mut(w.parts.cast::<u8>(), (worker_idx + 1) * VALIDATE_QUEUE_BYTES);
        let handle = sift_r3_val_worker_mq_attach_try(parts, worker_idx, seg)?;
        let blocks = sift_r3_val_heap_blocks(sift_pg_base::pg::held(w.heap))?;
        let plan_off = (*sh_ptr).plan_offset;
        let sh_bytes = opt_slice_mut(sh_ptr.cast::<u8>(), plan_off + core::mem::size_of::<CValidationPlan>());
        let plan = sh_bytes[plan_off..].as_mut_ptr().cast::<CValidationPlan>();
        let build_raw = &sh_bytes[core::mem::size_of::<CValidationShared>()..plan_off];
        let build_snap = sift_r3_val_restore_snap_try(build_raw)?;
        let sres = scan_candidates(
            sift_pg_base::pg::held(w.heap),
            sift_pg_base::pg::held(w.index),
            &*w.snapshot,
            &mut *plan,
            &*build_snap.cast(),
            Candidate::Send(handle.cast()),
            -1,
            &(*sh_ptr).scanned,
        );
        let after = sift_r3_val_heap_blocks(sift_pg_base::pg::held(w.heap))?;
        (*sh_ptr).blocks.fetch_add(after.saturating_sub(blocks), Ordering::SeqCst);
        sift_pg_sys::pg::shm_mq_detach(handle.cast());
        (crate::host::bindings().crt.sift_par_worker_end)((&raw mut w).cast());
        sres
    }
}
#[derive(Debug)]
pub struct SiftR3F2ValidateConcurrentArgs {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub info: *mut c_void,
    pub snapshot: *mut HostSnap,
    pub state: *mut CValidateIndexState,
    pub build: *mut CBuildSnapshot,
    pub out_blocks: *mut u64,
    pub err: *mut SiftErrBuf,
}
pub fn sift_r3_f2_validate_concurrent(
    SiftR3F2ValidateConcurrentArgs {
        heap,
        index,
        info,
        snapshot,
        state,
        build,
        out_blocks,
        err,
    }: SiftR3F2ValidateConcurrentArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            crate::f2::manifest::core_f2_wrap::sift_f2_pg_point(c"sift-col-validate")?;
            let before = sift_r3_val_snapshot_usage();
            let budget = sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1);
            let reference = sift_r3_val_est_snap_space(&*snapshot);
            let mut spill: c_int = -1;
            let plan_ptr = plan_validation(sift_pg_base::pg::held(heap), &mut spill)?;
            let blocks_before = sift_r3_val_heap_blocks(sift_pg_base::pg::held(heap))?;
            sift_r3_val_progress_start_try(&*index, (*plan_ptr).selected)?;
            let mut ins = sift_r3_val_ins_begin_try(&*heap, &*index, &mut *info.cast(), &mut *state)?;
            let mut workers =
                if (*plan_ptr).selected == 0 { 0 } else { sift_r3_val_workers_try(&*heap, (*plan_ptr).selected)? };
            let mut reserved = validation_bytes(&*plan_ptr, (*build).bytes, reference, workers);
            while reserved > budget && workers > 0 {
                workers -= 1;
                reserved = validation_bytes(&*plan_ptr, (*build).bytes, reference, workers);
            }
            if reserved > budget {
                if spill >= 0 {
                    sift_r3_val_file_close(spill)?;
                }
                scope_free(plan_ptr.cast());
                sift_r3_val_ins_end(ins)?;
                return Err(SiftError::limit(
                    "sift: concurrent validation snapshots exceed the maintenance budget".to_owned(),
                    "Increase maintenance_work_mem for this build.",
                )
                .with_detail(format!(
                    "Serial validation requires {} bytes, but maintenance_work_mem allows {} bytes.",
                    reserved, budget
                )));
            }
            let mut worker_blocks = 0u64;
            if workers > 0 {
                workers = validate_parallel(
                    &*heap,
                    sift_pg_base::pg::held(index),
                    &mut ins,
                    &mut *(state),
                    snapshot.as_ref(),
                    &*build,
                    &mut *plan_ptr,
                    spill,
                    workers,
                    &mut worker_blocks,
                )?;
            }
            if (*plan_ptr).selected != 0 && workers == 0 {
                let scanned = AtomicU64::new(0);
                let build_bytes =
                    opt_slice(build.cast::<u8>(), core::mem::size_of::<CBuildSnapshot>() + (*build).bytes);
                let build_snap = sift_r3_val_restore_snap_try(&build_bytes[core::mem::size_of::<CBuildSnapshot>()..])?;
                scan_candidates(
                    sift_pg_base::pg::held(heap),
                    sift_pg_base::pg::held(index),
                    &*snapshot,
                    &mut *plan_ptr,
                    &*build_snap.cast(),
                    Candidate::Insert(&mut ins),
                    spill,
                    &scanned,
                )?;
                (*state).htups = scanned.load(Ordering::Relaxed) as f64;
            }
            sift_r3_val_progress_finish_try((*plan_ptr).completed)?;
            sift_r3_val_log_done(
                &*heap,
                blocks_before,
                worker_blocks,
                &*plan_ptr,
                workers,
                reserved,
                budget,
                before,
                spill,
                &*state,
            )?;
            if spill >= 0 {
                sift_r3_val_file_close(spill)?;
            }
            scope_free(plan_ptr.cast());
            sift_r3_val_ins_end(ins)?;
            crate::f2::manifest::core_f2_wrap::sift_f2_pg_point(c"sift-col-validate-done")?;
            *out_blocks = worker_blocks;
            Ok(())
        })
    }
}
