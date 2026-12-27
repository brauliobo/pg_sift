//! Rust GPU background worker & backend connection driver
//! (replaces `src/host_pg/agg_exec_gpu_worker.c`, 620 LOC).
//!
//! All worker protocol loops, slot management, retry/abandon state machines,
//! wire paging, and local/remote connection dispatch run in Rust. Irreducible
//! PG bgworker/DSM/latch/timestamp/madvise calls go through `sift_tgv_gpu_op`.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::shm::{SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, slot_word_state};
use sift_gpu::vk_types::SiftVkKey;

use crate::c_host::{sift_host_alloc, sift_host_check_interrupts};
use crate::gpu::slot::{
    SIFT_GPU_S_PAGE, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING, sift_gpu_slot_finish,
    sift_gpu_slot_move,
};
use crate::gpu::vk::abi::{SiftVkJob, SiftVkResult, SiftVkSeat};
use crate::gpu::vk::cache::{sift_vk_fit_cache, sift_vk_resident_batch};
use crate::gpu::vk::mem::{
    sift_vk_caps, sift_vk_error, sift_vk_seat_close, sift_vk_seat_follow, sift_vk_set_account,
};
use crate::gpu::vk::run_finish::sift_vk_run;
use crate::gpu::wire::{
    CSiftGpuShm, CSiftGpuSlot, CSiftVkCaps, CSiftVkChunk, CSiftVkGranule, CSiftVkJob, CSiftVkResult,
};
use crate::gpu::worker::{
    sift_rs_gpu_caps_publish, sift_rs_gpu_resident_out_off, sift_rs_gpu_shm_init,
    sift_rs_gpu_slot_fail_wire_limit, sift_rs_gpu_wire_unpack, sift_rs_gpu_worker_claim,
    sift_rs_gpu_worker_exit_cleanup, sift_rs_gpu_worker_idle_action, sift_rs_gpu_worker_poll_slot,
    sift_rs_gpu_worker_read_wire, sift_rs_gpu_worker_settle, sift_rs_gpu_worker_wire_limit,
    sift_rs_gpu_worker_write_result,
};
use crate::shared::externs::{sift_tgv_gpu_built, sift_tgv_gpu_op, sift_tgv_order_op};
use crate::shared::pg_host::{
    CTgvIo, GPU_OP_CANCELLED, GPU_OP_DSM_TRY, GPU_OP_IDLE_RELEASE, GPU_OP_MCXT_RELEASE_DEL,
    GPU_OP_NOW_US, GPU_OP_WAIT_LATCH, GPU_OP_WORKER_EXIT, GPU_OP_WORKER_INIT, GPU_OP_WORKER_LOG,
    GPU_OP_WORKER_SERVE_TRY, ORD_RANK_CXT_NEW,
};

pub use crate::consts::MAX_ALLOC_SIZE;
pub use crate::consts::WAIT_SLICE_MS;
pub const SIFT_GPU_LOCAL_BATCH_BYTES: u64 = 128 * 1024 * 1024;
pub const SIFT_GPU_AUTO: c_int = 1;
pub use crate::consts::SIFT_GPU_ON;

use crate::consts::SIFT_GPU_W_READY;
const SIFT_GPU_W_FAILED: u32 = 3;
pub const SIFT_GPU_REQ_RUN: u32 = 0;
pub const SIFT_GPU_REQ_RESIDENT: u32 = 1;

pub use crate::consts::SIFT_VK_CANCELLED;
pub use crate::consts::SIFT_VK_FAIL;
pub use crate::consts::SIFT_VK_LOST;
pub use crate::consts::SIFT_VK_OK;

pub type GpuResSink = unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct WorkerExtra {
    pub cache_mb: u32,
    pub software: bool,
    pub device: [c_char; 64],
}

struct WorkerState {
    shm: *mut CSiftGpuShm,
    seat: SiftVkSeat,
    jobcx: *mut HostMemCtx,
    basecx: *mut HostMemCtx,
    cur: *const CSiftGpuSlot,
    gen_id: u32,
}

impl WorkerState {
    const fn zeroed() -> Self {
        Self {
            shm: ptr::null_mut(),
            seat: SiftVkSeat {
                vk: ptr::null_mut(),
                device: [0; 64],
                software: false,
                cache_bytes: 0,
                opens: 0,
                failed_ms: 0.0,
                err: [0; 200],
            },
            jobcx: ptr::null_mut(),
            basecx: ptr::null_mut(),
            cur: ptr::null(),
            gen_id: 0,
        }
    }
}

thread_local! {
    static SHM_PTR: Cell<*mut CSiftGpuShm> = const { Cell::new(ptr::null_mut()) };
    static WORKER_PTR: Cell<*mut WorkerState> = const { Cell::new(ptr::null_mut()) };
}

#[inline]
pub unsafe fn write_cstr(dst: *mut c_char, cap: usize, src: &[u8]) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let n = src.len().min(cap - 1);
    // SAFETY: `dst` covers `cap` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr().cast::<c_char>(), dst, n);
        *dst.add(n) = 0;
    }
}

#[inline]
pub unsafe fn copy_cstr(dst: *mut c_char, cap: usize, src: *const c_char) {
    if src.is_null() {
        // SAFETY: writes empty NUL-terminated string.
        unsafe { write_cstr(dst, cap, b"") };
        return;
    }
    // SAFETY: `src` is a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(src) }.to_bytes();
    // SAFETY: copies up to `cap - 1` bytes + NUL.
    unsafe { write_cstr(dst, cap, bytes) };
}

#[inline]
pub unsafe fn stage_ptr(shm: *mut CSiftGpuShm, slot_idx: c_int) -> *mut c_char {
    let hdr_aligned = (size_of::<CSiftGpuShm>() + 63) & !63;
    let off = hdr_aligned + (slot_idx as usize) * SIFT_GPU_STAGE_BYTES;
    // SAFETY: `shm` has full `SIFT_GPU_SHM_BYTES` allocation.
    unsafe { shm.cast::<c_char>().add(off) }
}

#[inline]
pub fn now_us() -> i64 {
    let mut io = CTgvIo::default();
    // SAFETY: `GPU_OP_NOW_US` calls `GetCurrentTimestamp()`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_NOW_US, &mut io, ptr::null_mut()) };
    let [timestamp, ..] = io.i;
    timestamp
}

pub unsafe extern "C" fn query_cancelled() -> bool {
    let mut io = CTgvIo::default().integers(&[0]);
    // SAFETY: checks `QueryCancelPending || ProcDiePending`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_CANCELLED, &mut io, ptr::null_mut()) };
    let [cancelled, ..] = io.b;
    cancelled
}

unsafe extern "C" fn account_to(arg: *mut c_void, delta: i64) {
    if !arg.is_null() {
        // SAFETY: `arg` points to `shm.host_bytes` (`AtomicU64`).
        let atom = unsafe { &*arg.cast::<core::sync::atomic::AtomicU64>() };
        atom.fetch_add(delta as u64, Ordering::Relaxed);
    }
}

#[inline]
unsafe fn heartbeat(shm: *mut CSiftGpuShm) {
    if !shm.is_null() {
        // SAFETY: `shm` is valid mapped DSM.
        unsafe {
            (*shm)
                .heartbeat_us
                .store(now_us() as u64, Ordering::Relaxed)
        };
    }
}

unsafe extern "C" fn worker_cancelled() -> bool {
    let wp = WORKER_PTR.with(Cell::get);
    if wp.is_null() {
        return true;
    }
    // SAFETY: `wp` points to live `WorkerState` on worker main stack.
    let w = unsafe { &*wp };
    // SAFETY: updates worker heartbeat timestamp.
    unsafe { heartbeat(w.shm) };
    let cancelled = if w.cur.is_null() {
        false
    } else {
        // SAFETY: `w.cur` points to live slot in DSM.
        unsafe { (*w.cur).cancelled.load(Ordering::Acquire) == w.gen_id }
    };
    if cancelled {
        return true;
    }
    let mut io = CTgvIo::default().integers(&[1]); // ProcDiePending
    // SAFETY: checks `ProcDiePending`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_CANCELLED, &mut io, ptr::null_mut()) };
    let [cancelled_value, ..] = io.b;
    cancelled_value
}

unsafe extern "C" fn shm_init_cb(ptr: *mut c_void, _size: usize) {
    // SAFETY: initializes freshly mapped DSM segment.
    unsafe { sift_rs_gpu_shm_init(ptr.cast::<CSiftGpuShm>()) };
}

pub unsafe fn attach_shm(err: *mut SiftErrBuf) -> Result<*mut CSiftGpuShm, SiftStatus> {
    let cur = SHM_PTR.with(Cell::get);
    if !cur.is_null() {
        return Ok(cur);
    }
    let mut io = CTgvIo::default().pointers(&[shm_init_cb as *mut c_void]);
    // SAFETY: `GPU_OP_DSM_TRY` attaches or creates `SIFT_GPU_SHM_NAME` under `SIFT_HOST_TRY`.
    let st = unsafe { sift_tgv_gpu_op(GPU_OP_DSM_TRY, &mut io, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let [_, shared_memory, ..] = io.p;
    let p = shared_memory.cast::<CSiftGpuShm>();
    SHM_PTR.with(|c| c.set(p));
    Ok(p)
}

unsafe extern "C" fn worker_exit_cb(_code: c_int, arg: u64) {
    let wp = WORKER_PTR.with(Cell::get);
    if wp.is_null() {
        return;
    }
    // SAFETY: `wp` points to live `WorkerState`.
    let w = unsafe { &mut *wp };
    let shm = arg as usize as *mut CSiftGpuShm;
    let mut io = CTgvIo::default().integers(&[0]); // query MyProcPid
    // SAFETY: reads `MyProcPid`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_INIT, &mut io, ptr::null_mut()) };
    let [process_id, ..] = io.u;
    let my_pid = process_id as u32;
    // SAFETY: cleans up active slot and resets worker state in DSM.
    unsafe { sift_rs_gpu_worker_exit_cleanup(shm, my_pid, w.cur, w.gen_id) };
    if !w.jobcx.is_null() {
        let mut del = CTgvIo::default().pointers(&[w.basecx.cast(), w.jobcx.cast()]);
        // SAFETY: switches back to `basecx` and deletes `jobcx`.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_MCXT_RELEASE_DEL, &mut del, ptr::null_mut()) };
        w.jobcx = ptr::null_mut();
    }
    // SAFETY: closes Vulkan seat.
    unsafe { sift_vk_seat_close(&mut w.seat) };
}

unsafe fn worker_open(
    w: &mut WorkerState,
    device: *const c_char,
    software: bool,
    cache_bytes: u64,
    err: *mut c_char,
    errlen: usize,
) -> bool {
    let opens = w.seat.opens;
    // SAFETY: opens or reuses Vulkan device in `w.seat`.
    let vk = unsafe { sift_vk_seat_follow(&mut w.seat, device, software, cache_bytes) };
    if vk.is_null() {
        // SAFETY: copies error message from `w.seat.err`.
        unsafe { copy_cstr(err, errlen, w.seat.err.as_ptr()) };
        return false;
    }
    if w.seat.opens != opens {
        // SAFETY: registers host byte accounting callback and publishes caps to DSM.
        unsafe {
            sift_vk_set_account(vk, Some(account_to), (&raw mut (*w.shm).host_bytes).cast());
            let caps = sift_vk_caps(vk).cast::<CSiftVkCaps>();
            sift_rs_gpu_caps_publish(w.shm, caps);
        }
    }
    true
}

unsafe fn serve_run(
    w: &mut WorkerState,
    s: *mut CSiftGpuSlot,
    stage: *mut c_char,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `s` is an exclusively claimed slot in DSM.
    let sr = unsafe { &mut *s };
    let mut buf = stage;
    if sr.job.wire_bytes > SIFT_GPU_STAGE_BYTES as u64 {
        let limit = sift_rs_gpu_worker_wire_limit(sr.job.host_budget, MAX_ALLOC_SIZE as u64);
        if sr.job.wire_bytes > limit {
            // SAFETY: fails slot due to wire limit.
            unsafe { sift_rs_gpu_slot_fail_wire_limit(s) };
            return SiftStatus::Ok;
        }
        // SAFETY: allocates wire buffer in current `jobcx`.
        let raw = unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                sr.job.wire_bytes as usize,
                0,
                false,
                eb,
            )
        };
        if raw.is_null() {
            return SiftStatus::ErrOom;
        }
        buf = raw.cast::<c_char>();
        let mut ok = false;
        // SAFETY: reads paged wire bytes from client via `sift_rs_gpu_worker_read_wire`.
        let st = unsafe { sift_rs_gpu_worker_read_wire(s, w.gen_id, stage, buf, &mut ok, eb) };
        if st != SiftStatus::Ok || !ok {
            return st;
        }
    }
    let nchunks = sr.job.nchunks.max(1) as usize;
    let ngran = sr.job.ngran.max(1) as usize;
    // SAFETY: allocates chunk and granule arrays in current `jobcx`.
    let chunks_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            nchunks * size_of::<CSiftVkChunk>(),
            0,
            false,
            eb,
        )
    };
    if chunks_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: allocates zeroed granule array in current `jobcx`.
    let grans_raw = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            ngran * size_of::<CSiftVkGranule>(),
            0,
            true,
            eb,
        )
    };
    if grans_raw.is_null() {
        return SiftStatus::ErrOom;
    }
    let mut job: CSiftVkJob = unsafe { core::mem::zeroed() };
    // SAFETY: unpacks wire job into `chunks`, `grans`, `job`.
    unsafe {
        sift_rs_gpu_wire_unpack(
            buf,
            &sr.job,
            chunks_raw.cast::<CSiftVkChunk>(),
            grans_raw.cast::<CSiftVkGranule>(),
            &mut job,
        );
    }
    let mut res: CSiftVkResult = unsafe { core::mem::zeroed() };
    // SAFETY: executes Vulkan job on `w.seat.vk`.
    let vk_st = unsafe {
        sift_vk_run(
            w.seat.vk,
            (&raw const job).cast::<SiftVkJob>(),
            Some(worker_cancelled),
            (&raw mut res).cast::<SiftVkResult>(),
        )
    };
    // SAFETY: writes result back to slot / staging buffer.
    unsafe {
        let vk_err = sift_vk_error(w.seat.vk);
        sift_rs_gpu_worker_write_result(s, w.gen_id, stage, &res, vk_st, vk_err, eb)
    }
}

unsafe fn worker_open_or_copy(
    w: &mut WorkerState,
    device: *const c_char,
    software: bool,
    cache_mb: u32,
    err_dst: &mut [c_char],
) -> bool {
    let mut err = [0; 160];
    // SAFETY: opens or reuses Vulkan seat; copies error message into `err_dst` on failure.
    if unsafe {
        worker_open(
            w,
            device,
            software,
            u64::from(cache_mb) << 20,
            err.as_mut_ptr(),
            err.len(),
        )
    } {
        return true;
    }
    unsafe { copy_cstr(err_dst.as_mut_ptr(), err_dst.len(), err.as_ptr()) };
    false
}

unsafe extern "C" fn serve_body_cb(arg: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `arg` points to `(WorkerState*, SiftGpuSlot*, char*)` tuple on `serve` stack.
    let (w, s, stage) =
        unsafe { &mut *arg.cast::<(*mut WorkerState, *mut CSiftGpuSlot, *mut c_char)>() };
    // SAFETY: pointers are live for `serve_body_cb`.
    let (wr, sr) = unsafe { (&mut **w, &mut **s) };
    if !unsafe {
        worker_open_or_copy(
            wr,
            sr.device.as_ptr(),
            sr.software,
            sr.cache_mb,
            &mut sr.error,
        )
    } {
        sr.status = SIFT_VK_FAIL;
        return SiftStatus::Ok;
    }
    // SAFETY: checks device software flag.
    let is_sw = unsafe { (*sift_vk_caps(wr.seat.vk)).software };
    if !sr.software && is_sw {
        sr.status = SIFT_VK_FAIL;
        // SAFETY: writes error message into slot.
        unsafe {
            write_cstr(
                sr.error.as_mut_ptr(),
                sr.error.len(),
                b"the only device is a software one, which sift.gpu = on alone may use",
            );
        }
        return SiftStatus::Ok;
    }
    if sr.kind == SIFT_GPU_REQ_RESIDENT {
        // SAFETY: runs resident check on `wr.seat.vk`.
        let fit = unsafe { sift_vk_fit_cache(wr.seat.vk, sr.tables) };
        sr.status = if fit { SIFT_VK_OK } else { SIFT_VK_FAIL };
        if sr.status == SIFT_VK_OK {
            let out_off = sift_rs_gpu_resident_out_off(sr.nkeys, size_of::<SiftVkKey>());
            // SAFETY: checks batch residency into `stage + out_off`.
            unsafe {
                sift_vk_resident_batch(
                    wr.seat.vk,
                    (*stage)
                        .cast::<crate::gpu::vk::abi::SiftVkKey>()
                        .cast_const(),
                    sr.nkeys,
                    (*stage).cast::<u8>().add(out_off),
                );
            }
        }
        return SiftStatus::Ok;
    }
    // SAFETY: runs GPU compute job.
    unsafe { serve_run(wr, *s, *stage, eb) }
}

unsafe fn serve(w: &mut WorkerState, s: *mut CSiftGpuSlot, gen_id: u32, stage: *mut c_char) {
    let mut cx_io =
        CTgvIo::default().pointers(&[w.basecx.cast(), c"sift gpu job".as_ptr().cast_mut().cast()]);
    // SAFETY: creates `jobcx` under `basecx`.
    if unsafe { sift_tgv_order_op(ORD_RANK_CXT_NEW, &mut cx_io, ptr::null_mut()) } != SiftStatus::Ok
    {
        return;
    }
    let [_, job_context, ..] = cx_io.p;
    w.jobcx = job_context.cast::<HostMemCtx>();
    w.cur = s;
    w.gen_id = gen_id;
    // SAFETY: resets slot fields before serving.
    unsafe {
        (*s).error[0] = 0;
        ptr::write_bytes(&mut (*s).res, 0, 1);
    }
    let mut tup = (w as *mut WorkerState, s, stage);
    let mut eb = SiftErrBuf::zeroed();
    let mut try_io = CTgvIo::default().pointers(&[
        w.jobcx.cast(),
        serve_body_cb as *mut c_void,
        (&raw mut tup).cast(),
        (&raw mut eb).cast(),
    ]);
    // SAFETY: runs `serve_body_cb` in `jobcx` under `SIFT_PG_TRY_QUIET`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_SERVE_TRY, &mut try_io, ptr::null_mut()) };
    let [failed, ..] = try_io.b;
    if failed {
        // Caught PG error or non-OK SiftStatus.
        // SAFETY: moves slot out of page states and records failure message.
        unsafe {
            let _ = sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING);
            let _ = sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING);
            (*s).status = SIFT_VK_FAIL;
            let [_, _, _, _, error_message, ..] = try_io.p;
            let msg_ptr = if !error_message.is_null() {
                let [_, _, _, _, error_message, ..] = try_io.p;
                error_message.cast::<c_char>().cast_const()
            } else {
                eb.msg.as_ptr().cast::<c_char>()
            };
            copy_cstr((*s).error.as_mut_ptr(), (*s).error.len(), msg_ptr);
            let cancelled = (*s).cancelled.load(Ordering::Acquire) == gen_id;
            if !cancelled {
                let mut log_io =
                    CTgvIo::default().pointers(&[(*s).error.as_ptr().cast_mut().cast()]);
                let _ = sift_tgv_gpu_op(GPU_OP_WORKER_LOG, &mut log_io, ptr::null_mut());
            }
        }
    }
    let mut del = CTgvIo::default()
        .pointers(&[w.basecx.cast(), w.jobcx.cast()])
        .flags(&[true]); // release_os
    // SAFETY: switches back to `basecx`, releases OS memory, and deletes `jobcx`.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_MCXT_RELEASE_DEL, &mut del, ptr::null_mut()) };
    w.jobcx = ptr::null_mut();
    w.cur = ptr::null();
    // SAFETY: marks slot finished.
    unsafe { sift_gpu_slot_finish(s, gen_id, SIFT_GPU_S_RUNNING) };
}

unsafe fn worker_idle_release(w: &mut WorkerState) {
    // SAFETY: closes Vulkan seat.
    unsafe { sift_vk_seat_close(&mut w.seat) };
    let mut free_mask = 0u64;
    for i in 0..SIFT_GPU_SLOTS {
        // SAFETY: reads slot word from DSM.
        let word = unsafe { (*w.shm).slot[i].word.load(Ordering::Acquire) };
        if slot_word_state(word) == sift_gpu::shm::GpuSlotState::Free {
            free_mask |= 1u64 << i;
        }
    }
    let mut io = CTgvIo::default()
        .pointers(&[w.shm.cast()])
        .unsigned(&[free_mask]);
    // SAFETY: advises MADV_DONTNEED on free staging buffers and trims OS heap.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_IDLE_RELEASE, &mut io, ptr::null_mut()) };
}

unsafe fn worker_loop(w: &mut WorkerState, extra: &WorkerExtra) {
    let shm = w.shm;
    let mut last_job = now_us();
    let mut released = false;
    // SAFETY: opens initial Vulkan device for worker; publishes failure into DSM.
    if !unsafe {
        worker_open_or_copy(
            w,
            extra.device.as_ptr(),
            extra.software,
            extra.cache_mb,
            &mut (*shm).last_error,
        )
    } {
        unsafe {
            (*shm)
                .failed_at_us
                .store(now_us() as u64, Ordering::Relaxed);
            let _ = sift_rs_gpu_worker_settle(shm, SIFT_GPU_W_FAILED);
        }
        return;
    }
    // SAFETY: transitions worker state to READY.
    if !unsafe { sift_rs_gpu_worker_settle(shm, SIFT_GPU_W_READY) } {
        // SAFETY: closes seat if cancelled during startup.
        unsafe { sift_vk_seat_close(&mut w.seat) };
        return;
    }
    loop {
        let mut did = false;
        let mut latch = CTgvIo::default().integers(&[0]); // ResetLatch
        // SAFETY: resets worker latch.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WAIT_LATCH, &mut latch, ptr::null_mut()) };
        // SAFETY: refreshes heartbeat.
        unsafe { heartbeat(shm) };
        for i in 0..SIFT_GPU_SLOTS {
            let mut gen_id = 0u32;
            // SAFETY: polls slot `i` in DSM.
            let act = unsafe { sift_rs_gpu_worker_poll_slot(shm, i as c_int, &mut gen_id) };
            if act == 0 {
                continue;
            }
            did = true;
            if act == 2 {
                // SAFETY: serves slot `i`.
                unsafe { serve(w, &mut (*shm).slot[i], gen_id, stage_ptr(shm, i as c_int)) };
            }
        }
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: checks PG interrupts (`SIGTERM`/cancel).
        if unsafe { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
            break;
        }
        if did {
            last_job = now_us();
            released = false;
        } else {
            let idle = sift_rs_gpu_worker_idle_action(now_us(), last_job, released);
            if idle == 2 {
                break;
            }
            if idle == 1 {
                // SAFETY: releases Vulkan seat and staging pages while idle.
                unsafe { worker_idle_release(w) };
                released = true;
            }
            let mut wio = CTgvIo::default().integers(&[1, 1000]);
            // SAFETY: sleeps on PG latch.
            let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WAIT_LATCH, &mut wio, ptr::null_mut()) };
        }
    }
    // SAFETY: closes Vulkan seat on worker exit.
    unsafe { sift_vk_seat_close(&mut w.seat) };
}

/// Rust entrypoint invoked by `PGDLLEXPORT void sift_gpu_worker_main(Datum)`.
///
/// # Safety
/// Must only be invoked as a PostgreSQL dynamic background worker entrypoint.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_gpu_worker_main() {
    // SAFETY: checks whether this build has Vulkan support.
    if !unsafe { sift_tgv_gpu_built() } {
        let mut io = CTgvIo::default().integers(&[0]);
        // SAFETY: terminates bgworker with code 0.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_EXIT, &mut io, ptr::null_mut()) };
        return;
    }
    let mut w = WorkerState::zeroed();
    let mut extra = WorkerExtra {
        cache_mb: 0,
        software: false,
        device: [0; 64],
    };
    let mut init = CTgvIo::default()
        .integers(&[1])
        .pointers(&[(&raw mut extra).cast()])
        .unsigned(&[size_of::<WorkerExtra>() as u64]);
    // SAFETY: runs PG bgworker initialization.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_INIT, &mut init, ptr::null_mut()) };
    let [process_id, ..] = init.u;
    let my_pid = process_id as u32;
    let [_, process_number, ..] = init.i;
    let my_procno = process_number as c_int;
    let [_, base_context, ..] = init.p;
    w.basecx = base_context.cast::<HostMemCtx>();
    let mut eb = SiftErrBuf::zeroed();
    let Ok(shm) = (unsafe { attach_shm(&mut eb) }) else {
        let mut ex = CTgvIo::default().integers(&[1]);
        // SAFETY: exits worker with status 1 on DSM failure.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_EXIT, &mut ex, ptr::null_mut()) };
        return;
    };
    if shm.is_null() {
        let mut ex = CTgvIo::default().integers(&[1]);
        // SAFETY: exits worker with status 1.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_EXIT, &mut ex, ptr::null_mut()) };
        return;
    }
    w.shm = shm;
    WORKER_PTR.with(|c| c.set(&raw mut w));
    // SAFETY: claims worker slot in DSM.
    if !unsafe { sift_rs_gpu_worker_claim(shm, my_pid) } {
        let mut ex = CTgvIo::default().integers(&[0]);
        // SAFETY: exits cleanly when another worker already claimed it.
        let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_EXIT, &mut ex, ptr::null_mut()) };
        return;
    }
    let mut reg = CTgvIo::default()
        .integers(&[2])
        .pointers(&[worker_exit_cb as *mut c_void, shm.cast()]);
    // SAFETY: registers before_exit handler.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_INIT, &mut reg, ptr::null_mut()) };
    // SAFETY: publishes procno and heartbeat, then runs loop.
    unsafe {
        (*shm).worker_procno = my_procno;
        heartbeat(shm);
        worker_loop(&mut w, &extra);
    }
    let mut ex = CTgvIo::default().integers(&[0]);
    // SAFETY: exits bgworker cleanly.
    let _ = unsafe { sift_tgv_gpu_op(GPU_OP_WORKER_EXIT, &mut ex, ptr::null_mut()) };
}
