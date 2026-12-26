//! Live C-ABI cutover replacing `src/col/f2/build/validate.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_check_interrupts, sift_host_limit_get, sift_host_mem_budget_bytes};
use crate::r3_f2_gp_ffi::build_ffi::build::{
    SIFT_BUDGET_MAINT_MEM, sift_r3_bld_progress_build_count, sift_r3_bld_small_allocset_try,
};
use crate::r3_f2_gp_ffi::build_ffi::par::{
    CParLeader, CParWorker, sift_r3_par_common_init, sift_r3_par_cv_cancel_sleep, sift_r3_par_end,
    sift_r3_par_enter_try, sift_r3_par_spin_acquire, sift_r3_par_spin_init,
    sift_r3_par_spin_release, sift_r3_par_wait_try, sift_r3_par_worker_begin_try,
    sift_r3_par_worker_end, sift_r3_par_worker_number,
};
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::sift_r3_p1_ctx_mem_allocated;
use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_ctx_delete;
use crate::r3_f2_gp_ffi::{err_from_buf, maxalign, scope_alloc, scope_free};

const VALIDATE_QUEUE_BYTES: usize = 16 * 1024;
use crate::f2::storage::abi::consts::VALIDATE_BLOCKS_PER_WORD;
const VALIDATE_STORE_KB: usize = 256;
const VALIDATE_STORE_PAYLOAD_KB: c_int = ((VALIDATE_STORE_KB - 64) / 2) as c_int;
const VALIDATE_PARTICIPANT_KB: usize = 64 + 64 + 64 + 16;

const SNAPSHOT_DATA_SIZE: usize = 104;
const BUFFER_USAGE_SIZE: usize = 128;
const WAL_USAGE_SIZE: usize = 32;

/// C-ABI mirror of `ValidateIndexState` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CValidateIndexState {
    pub _f0: u64,
    pub htups: f64,
    pub _f16: u64,
    pub tups_inserted: f64,
}

/// C-ABI mirror of `SiftF2BuildSnapshot` header (8 bytes before flexible `snapshot[]`).
#[repr(C)]
#[derive(Debug)]
pub struct CBuildSnapshot {
    pub bytes: usize,
}

/// Internal `ValidationPlan` header (48 bytes before flexible `words[]`).
#[repr(C)]
#[derive(Debug)]
pub struct CValidationPlan {
    pub lock: u8,
    pub _pad0: [u8; 3],
    pub ready: [u8; 12],
    pub capacity: u32,
    pub nwords: u32,
    pub next: u32,
    pub end: u32,
    pub windows: u32,
    pub completed: u32,
    pub selected: u32,
    pub _pad1: u32,
}

/// Internal `ValidationShared` header (72 bytes before flexible `build[]`).
#[repr(C)]
#[derive(Debug)]
pub struct CValidationShared {
    pub common: [u8; 44],
    pub _pad0: u32,
    pub plan_offset: usize,
    pub scanned: AtomicU64,
    pub blocks: AtomicU64,
}

/// Internal `CandidateRows` state (32 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CCandidateRows {
    pub cx: *mut c_void,
    pub peak: usize,
    pub rows: *mut c_void,
    pub desc: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CValidateIndexState>() == 32);
const _: () = assert!(core::mem::size_of::<CValidationPlan>() == 48);
const _: () = assert!(core::mem::size_of::<CValidationShared>() == 72);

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
fn plan_size(capacity: u32) -> usize {
    core::mem::size_of::<CValidationPlan>() + (capacity as usize) * 8
}

#[inline]
fn window_size(plan: &CValidationPlan, start: u32) -> u32 {
    plan.capacity.min(plan.nwords - start)
}

#[inline]
unsafe fn plan_words(plan: *mut CValidationPlan) -> *mut u64 {
    // SAFETY: `words[]` follows `CValidationPlan` immediately.
    unsafe {
        plan.cast::<u8>()
            .add(core::mem::size_of::<CValidationPlan>())
            .cast::<u64>()
    }
}

#[inline]
unsafe fn sift_r3_val_rel_nblocks(heap: *mut c_void) -> u32 {
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_rel_nblocks(heap) }
}

pub use crate::r3_f2_gp_ffi::build_ffi::pg_par_val::{
    sift_r3_val_cands_begin_try, sift_r3_val_cands_collect_try, sift_r3_val_cands_insert_end_try,
    sift_r3_val_capture_try, sift_r3_val_concurrent_scan_try, sift_r3_val_cv_broadcast,
    sift_r3_val_cv_init, sift_r3_val_cv_sleep_try, sift_r3_val_debug_query_len,
    sift_r3_val_est_snap_space, sift_r3_val_file_close, sift_r3_val_file_read_try,
    sift_r3_val_file_write_try, sift_r3_val_fill_vm_window_try, sift_r3_val_heap_blocks,
    sift_r3_val_ins_begin_try, sift_r3_val_ins_end, sift_r3_val_launch_workers_try,
    sift_r3_val_log_done, sift_r3_val_mq_create_receivers_try, sift_r3_val_mq_detach,
    sift_r3_val_open_temp_try, sift_r3_val_progress_finish_try, sift_r3_val_progress_incr_blocks,
    sift_r3_val_progress_start_try, sift_r3_val_release_vm_buf, sift_r3_val_restore_snap_try,
    sift_r3_val_scan_ctx_begin_try, sift_r3_val_scan_ctx_end, sift_r3_val_scan_tidrange_try,
    sift_r3_val_setup_par_try, sift_r3_val_snapshot_usage, sift_r3_val_worker_mq_attach_try,
    sift_r3_val_workers_try,
};

unsafe fn plan_validation(
    heap: *mut c_void,
    spill: &mut c_int,
) -> Result<*mut CValidationPlan, SiftError> {
    // SAFETY: `heap` is a valid Relation.
    unsafe {
        let nblocks = sift_r3_val_rel_nblocks(heap);
        let nwords = (nblocks as u64).div_ceil(64) as u32;
        let capacity = sift_host_limit_get(c"validation_words".as_ptr(), 1024) as u32;
        let plan_ptr = scope_alloc(plan_size(capacity), true)?.cast::<CValidationPlan>();
        let plan = &mut *plan_ptr;
        plan.nwords = nwords;
        plan.capacity = capacity;
        sift_r3_par_spin_init(&mut plan.lock);
        sift_r3_val_cv_init(plan.ready.as_mut_ptr());

        let mut eb = SiftErrBuf::zeroed();
        if nwords > capacity {
            check_host(sift_r3_val_open_temp_try(spill, &mut eb), &eb)?;
        }
        let mut vm_buf: c_int = 0;
        let mut start = 0u32;
        let loop_res = (|| -> Result<(), SiftError> {
            while start < nwords {
                let count = window_size(plan, start);
                let bytes = (count as usize) * 8;
                check_host(sift_host_check_interrupts(&mut eb), &eb)?;
                let mut sel_add = 0u32;
                check_host(
                    sift_r3_val_fill_vm_window_try(
                        heap,
                        &mut vm_buf,
                        nblocks,
                        start,
                        count,
                        plan_words(plan_ptr),
                        &mut sel_add,
                        &mut eb,
                    ),
                    &eb,
                )?;
                plan.selected += sel_add;
                if *spill >= 0 {
                    check_host(
                        sift_r3_val_file_write_try(
                            *spill,
                            plan_words(plan_ptr).cast(),
                            bytes,
                            (start as i64) * 8,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                }
                start += capacity;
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

unsafe fn claim_word(
    plan_ptr: *mut CValidationPlan,
    spill: c_int,
    base_out: &mut u32,
    word_out: &mut u64,
) -> Result<bool, SiftError> {
    // SAFETY: `plan_ptr` is valid (local or shared memory).
    unsafe {
        let plan = &mut *plan_ptr;
        let mut waiting = false;
        let mut eb = SiftErrBuf::zeroed();
        loop {
            sift_r3_par_spin_acquire(&mut plan.lock);
            let pos = plan.next;
            if pos < plan.end {
                *word_out = *plan_words(plan_ptr).add((pos % plan.capacity) as usize);
                *base_out = pos * VALIDATE_BLOCKS_PER_WORD;
                plan.next += 1;
                sift_r3_par_spin_release(&mut plan.lock);
                if waiting {
                    sift_r3_par_cv_cancel_sleep();
                }
                return Ok(true);
            } else if pos < plan.nwords {
                sift_r3_par_spin_release(&mut plan.lock);
                if spill < 0 {
                    check_host(
                        sift_r3_val_cv_sleep_try(plan.ready.as_mut_ptr(), &mut eb),
                        &eb,
                    )?;
                    waiting = true;
                } else {
                    let count = window_size(plan, pos);
                    let bytes = (count as usize) * 8;
                    check_host(
                        sift_r3_val_file_read_try(
                            spill,
                            plan_words(plan_ptr).cast(),
                            bytes,
                            (pos as i64) * 8,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                    sift_r3_par_spin_acquire(&mut plan.lock);
                    plan.end += count;
                    plan.windows += 1;
                    sift_r3_par_spin_release(&mut plan.lock);
                    sift_r3_val_cv_broadcast(plan.ready.as_mut_ptr());
                }
                continue;
            }
            sift_r3_par_spin_release(&mut plan.lock);
            if waiting {
                sift_r3_par_cv_cancel_sleep();
            }
            return Ok(false);
        }
    }
}

/* mode: 0 = insert_missing, 1 = send_candidate, 2 = keep_candidate */
unsafe fn scan_candidates(
    heap: *mut c_void,
    index: *mut c_void,
    snapshot: *mut c_void,
    plan_ptr: *mut CValidationPlan,
    build_snap: *mut c_void,
    mode: c_int,
    arg: *mut c_void,
    spill: c_int,
    total: &AtomicU64,
) -> Result<(), SiftError> {
    // SAFETY: `heap`, `index`, `snapshot`, `plan_ptr`, `build_snap` are valid.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut slot = ptr::null_mut();
        let mut moves = ptr::null_mut();
        check_host(
            sift_r3_val_scan_ctx_begin_try(heap, snapshot, &mut slot, &mut moves, &mut eb),
            &eb,
        )?;
        let mut scan: *mut c_void = ptr::null_mut();
        let mut scanned = 0u64;
        let mut completed = 0u32;

        let res = (|| -> Result<(), SiftError> {
            let mut base = 0u32;
            let mut bits = 0u64;
            while claim_word(plan_ptr, spill, &mut base, &mut bits)? {
                let progress = bits.count_ones();
                check_host(sift_host_check_interrupts(&mut eb), &eb)?;
                while bits != 0 {
                    let first = bits.trailing_zeros();
                    let rest = !(bits >> first);
                    let count = if rest != 0 {
                        rest.trailing_zeros()
                    } else {
                        VALIDATE_BLOCKS_PER_WORD
                    };
                    let end = first + count;
                    let mut cont = false;
                    check_host(
                        sift_r3_val_scan_tidrange_try(
                            heap,
                            index,
                            snapshot,
                            moves,
                            &mut scan,
                            slot,
                            build_snap,
                            base + first,
                            base + end - 1,
                            mode,
                            arg,
                            &mut scanned,
                            &mut cont,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                    if !cont {
                        return Ok(());
                    }
                    bits = if end < VALIDATE_BLOCKS_PER_WORD {
                        bits & (u64::MAX << end)
                    } else {
                        0
                    };
                }
                completed += progress;
                sift_r3_bld_progress_build_count(completed as c_int, (*plan_ptr).selected as c_int);
                if progress != 0 {
                    sift_r3_val_progress_incr_blocks(progress);
                }
            }
            Ok(())
        })();

        sift_r3_par_spin_acquire(&mut (*plan_ptr).lock);
        (*plan_ptr).completed += completed;
        sift_r3_par_spin_release(&mut (*plan_ptr).lock);
        sift_r3_val_scan_ctx_end(slot, moves, scan);
        total.fetch_add(scanned, Ordering::SeqCst);
        res
    }
}

fn validation_bytes(
    plan: &CValidationPlan,
    build: usize,
    reference: usize,
    workers: c_int,
) -> usize {
    let w = workers as usize;
    let local = VALIDATE_PARTICIPANT_KB * 1024 + build + SNAPSHOT_DATA_SIZE;
    let mut bytes = core::mem::size_of::<CBuildSnapshot>()
        + build
        + reference
        + plan_size(plan.capacity)
        + (w + 1) * local;
    if w > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let qlen = unsafe { sift_r3_val_debug_query_len() };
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

#[allow(clippy::too_many_arguments)]
unsafe fn validate_parallel(
    heap: *mut c_void,
    index: *mut c_void,
    ins: *mut c_void,
    state: *mut CValidateIndexState,
    snapshot: *mut c_void,
    build: *const CBuildSnapshot,
    plan_ptr: *mut CValidationPlan,
    spill: c_int,
    workers: c_int,
    worker_blocks: &mut u64,
) -> Result<c_int, SiftError> {
    // SAFETY: all pointers are valid.
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut ldr: *mut CParLeader = ptr::null_mut();
        check_host(sift_r3_par_enter_try(false, &mut ldr, &mut eb), &eb)?;
        let offset = maxalign(core::mem::size_of::<CValidationShared>() + (*build).bytes);
        let mut setup_ok = false;
        check_host(
            sift_r3_val_setup_par_try(
                ldr,
                workers,
                offset + plan_size((*plan_ptr).capacity),
                (workers as usize) * VALIDATE_QUEUE_BYTES,
                snapshot,
                &mut setup_ok,
                &mut eb,
            ),
            &eb,
        )?;
        if !setup_ok {
            return Ok(0);
        }
        let sh_ptr = (*ldr).shared.cast::<CValidationShared>();
        sift_r3_par_common_init((*sh_ptr).common.as_mut_ptr(), heap, index, true);
        (*sh_ptr).plan_offset = offset;
        (*sh_ptr).scanned.store(0, Ordering::Relaxed);
        (*sh_ptr).blocks.store(0, Ordering::Relaxed);
        let build_raw = build
            .cast::<u8>()
            .add(core::mem::size_of::<CBuildSnapshot>());
        ptr::copy_nonoverlapping(
            build_raw,
            sh_ptr
                .cast::<u8>()
                .add(core::mem::size_of::<CValidationShared>()),
            (*build).bytes,
        );
        ptr::copy_nonoverlapping(
            plan_ptr.cast::<u8>(),
            sh_ptr.cast::<u8>().add(offset),
            plan_size((*plan_ptr).end),
        );
        check_host(
            sift_r3_val_mq_create_receivers_try((*ldr).parts, workers, &mut eb),
            &eb,
        )?;
        let mut launched = 0;
        check_host(
            sift_r3_val_launch_workers_try(ldr, &mut launched, &mut eb),
            &eb,
        )?;
        if launched == 0 {
            sift_r3_par_end(ldr);
            return Ok(0);
        }

        let mut c = CCandidateRows {
            cx: ptr::null_mut(),
            peak: 0,
            rows: ptr::null_mut(),
            desc: ptr::null_mut(),
        };
        let par_res = (|| -> Result<(), SiftError> {
            let claims = sh_ptr.cast::<u8>().add(offset).cast::<CValidationPlan>();
            let cur_cx = sift_r3_mcxt_current();
            check_host(
                sift_r3_bld_small_allocset_try(
                    cur_cx,
                    c"sift validation candidates".as_ptr(),
                    &mut c.cx,
                    &mut eb,
                ),
                &eb,
            )?;
            sift_r3_mcxt_switch(c.cx);
            let cres = sift_r3_val_cands_begin_try(
                c.cx,
                VALIDATE_STORE_PAYLOAD_KB,
                &mut c.desc,
                &mut c.rows,
                &mut eb,
            );
            c.peak = sift_r3_p1_ctx_mem_allocated(c.cx);
            sift_r3_mcxt_switch(cur_cx);
            check_host(cres, &eb)?;

            let mut build_snap = ptr::null_mut();
            check_host(
                sift_r3_val_restore_snap_try(build_raw, &mut build_snap, &mut eb),
                &eb,
            )?;
            scan_candidates(
                heap,
                index,
                snapshot,
                claims,
                build_snap,
                2,
                (&mut c as *mut CCandidateRows).cast(),
                spill,
                &(*sh_ptr).scanned,
            )?;
            check_host(sift_r3_val_cands_collect_try(ldr, &mut c, &mut eb), &eb)?;
            check_host(sift_r3_par_wait_try(ldr, &mut eb), &eb)?;
            (*plan_ptr).windows = (*claims).windows;
            (*plan_ptr).next = (*claims).next;
            (*plan_ptr).completed = (*claims).completed;
            (*state).htups = (*sh_ptr).scanned.load(Ordering::Relaxed) as f64;
            *worker_blocks = (*sh_ptr).blocks.load(Ordering::Relaxed);
            Ok(())
        })();
        sift_r3_par_end(ldr);
        par_res?;
        check_host(
            sift_r3_val_cands_insert_end_try(ins, snapshot, &mut c, &mut eb),
            &eb,
        )?;
        sift_r3_rb_ctx_delete(c.cx);
        Ok(launched)
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_concurrent_build_scan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_concurrent_build_scan(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *mut c_void,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_f2_concurrent_build_scan(p_0, p_1, p_2, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_f2_concurrent_build_scan(
    heap: *mut c_void,
    index: *mut c_void,
    scan: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        check_host(
            sift_r3_val_concurrent_scan_try(heap, index, scan, out, &mut eb),
            &eb,
        )
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_validation_capture`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_validation_capture(
    p_0: *mut c_void,
    p_1: *mut c_void,
) -> *mut CBuildSnapshot {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_f2_validation_capture(p_0, p_1, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_f2_validation_capture(
    scan: *mut c_void,
    ctx: *mut c_void,
    out: *mut *mut CBuildSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_val_capture_try(scan, ctx, out, &mut eb), &eb)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// Direct C-ABI entrypoint replacing `sift_f2_validation_heap_blocks`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_validation_heap_blocks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_validation_heap_blocks(heap: *mut c_void) -> u64 {
    unsafe { sift_r3_f2_validation_heap_blocks(heap) }
}

pub(crate) unsafe fn sift_r3_f2_validation_heap_blocks(heap: *mut c_void) -> u64 {
    // SAFETY: `heap` is a valid Relation.
    unsafe { sift_r3_val_heap_blocks(heap) }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_rs_f2_validate_worker`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2_validate_worker(p_0: *mut c_void, p_1: *mut c_void) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_r3_f2_validate_worker(p_0, p_1, eb)
        })
    };
}

pub unsafe extern "C" fn sift_r3_f2_validate_worker(
    seg: *mut c_void,
    toc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut w: CParWorker = core::mem::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        check_host(sift_r3_par_worker_begin_try(&mut w, toc, &mut eb), &eb)?;
        let sh_ptr = w.shared.cast::<CValidationShared>();
        let mut handle = ptr::null_mut();
        check_host(
            sift_r3_val_worker_mq_attach_try(
                w.parts,
                sift_r3_par_worker_number(),
                seg,
                &mut handle,
                &mut eb,
            ),
            &eb,
        )?;
        let blocks = sift_r3_val_heap_blocks(w.heap);
        let plan = sh_ptr
            .cast::<u8>()
            .add((*sh_ptr).plan_offset)
            .cast::<CValidationPlan>();
        let build_raw = sh_ptr
            .cast::<u8>()
            .add(core::mem::size_of::<CValidationShared>());
        let mut build_snap = ptr::null_mut();
        check_host(
            sift_r3_val_restore_snap_try(build_raw, &mut build_snap, &mut eb),
            &eb,
        )?;
        let sres = scan_candidates(
            w.heap,
            w.index,
            w.snapshot,
            plan,
            build_snap,
            1,
            handle,
            -1,
            &(*sh_ptr).scanned,
        );
        let after = sift_r3_val_heap_blocks(w.heap);
        (*sh_ptr)
            .blocks
            .fetch_add(after.saturating_sub(blocks), Ordering::SeqCst);
        sift_r3_val_mq_detach(handle);
        sift_r3_par_worker_end(&mut w);
        sres
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_validate_concurrent`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_validate_concurrent(
    p_0: *mut c_void,
    p_1: *mut c_void,
    p_2: *mut c_void,
    p_3: *mut c_void,
    p_4: *mut CValidateIndexState,
    p_5: *mut CBuildSnapshot,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_f2_validate_concurrent(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_f2_validate_concurrent(
    heap: *mut c_void,
    index: *mut c_void,
    info: *mut c_void,
    snapshot: *mut c_void,
    state: *mut CValidateIndexState,
    build: *mut CBuildSnapshot,
    out_blocks: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    run_status(err, || unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let mut buf_before = [0u8; BUFFER_USAGE_SIZE];
        let mut wal_before = [0u8; WAL_USAGE_SIZE];
        sift_r3_val_snapshot_usage(buf_before.as_mut_ptr(), wal_before.as_mut_ptr());

        let budget = sift_host_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM as u8, 1, 1);
        let reference = sift_r3_val_est_snap_space(snapshot);
        let mut spill: c_int = -1;
        let plan_ptr = plan_validation(heap, &mut spill)?;
        let blocks_before = sift_r3_val_heap_blocks(heap);

        check_host(
            sift_r3_val_progress_start_try(index, (*plan_ptr).selected, &mut eb),
            &eb,
        )?;
        let mut ins = ptr::null_mut();
        check_host(
            sift_r3_val_ins_begin_try(heap, index, info, state, &mut ins, &mut eb),
            &eb,
        )?;

        let mut workers = if (*plan_ptr).selected == 0 {
            0
        } else {
            let mut w = 0;
            check_host(
                sift_r3_val_workers_try(heap, (*plan_ptr).selected, &mut w, &mut eb),
                &eb,
            )?;
            w
        };
        let mut reserved = validation_bytes(&*plan_ptr, (*build).bytes, reference, workers);
        while reserved > budget && workers > 0 {
            workers -= 1;
            reserved = validation_bytes(&*plan_ptr, (*build).bytes, reference, workers);
        }
        if reserved > budget {
            if spill >= 0 {
                sift_r3_val_file_close(spill);
            }
            scope_free(plan_ptr.cast());
            sift_r3_val_ins_end(ins, info);
            return Err(SiftError::Limit {
                msg: "sift: concurrent validation snapshots exceed the maintenance budget"
                    .to_owned(),
                detail: format!(
                    "Serial validation requires {} bytes, but maintenance_work_mem allows {} bytes.",
                    reserved, budget
                ),
                hint: "Increase maintenance_work_mem for this build.".to_owned(),
            });
        }

        let mut worker_blocks = 0u64;
        if workers > 0 {
            workers = validate_parallel(
                heap,
                index,
                ins,
                state,
                snapshot,
                build,
                plan_ptr,
                spill,
                workers,
                &mut worker_blocks,
            )?;
        }
        if (*plan_ptr).selected != 0 && workers == 0 {
            let scanned = AtomicU64::new(0);
            let build_raw = build
                .cast::<u8>()
                .add(core::mem::size_of::<CBuildSnapshot>());
            let mut build_snap = ptr::null_mut();
            check_host(
                sift_r3_val_restore_snap_try(build_raw, &mut build_snap, &mut eb),
                &eb,
            )?;
            scan_candidates(
                heap, index, snapshot, plan_ptr, build_snap, 0, ins, spill, &scanned,
            )?;
            (*state).htups = scanned.load(Ordering::Relaxed) as f64;
        }
        check_host(
            sift_r3_val_progress_finish_try((*plan_ptr).completed, &mut eb),
            &eb,
        )?;
        sift_r3_val_log_done(
            heap,
            blocks_before,
            worker_blocks,
            plan_ptr,
            workers,
            reserved,
            budget,
            buf_before.as_ptr(),
            wal_before.as_ptr(),
            spill,
            state,
        );
        if spill >= 0 {
            sift_r3_val_file_close(spill);
        }
        scope_free(plan_ptr.cast());
        sift_r3_val_ins_end(ins, info);
        *out_blocks = worker_blocks;
        Ok(())
    })
}
