use crate::c::{sift_host_alloc, sift_host_check_interrupts};
pub use crate::consts::{MAX_ALLOC_SIZE, WAIT_SLICE_MS};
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
    sift_rs_gpu_worker_read_wire, sift_rs_gpu_worker_settle, sift_rs_gpu_worker_write_result,
};
use crate::shared::externs::{sift_apc_rank_cxt_new, sift_tgv_gpu_built};
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::shm::{SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, slot_word_state};
use sift_gpu::vk_types::SiftVkKey;
pub const SIFT_GPU_LOCAL_BATCH_BYTES: u64 = 128 * 1024 * 1024;
pub const SIFT_GPU_AUTO: c_int = 1;
pub use crate::consts::SIFT_GPU_ON;
use crate::consts::SIFT_GPU_W_READY;
const SIFT_GPU_W_FAILED: u32 = 3;
pub const SIFT_GPU_REQ_RUN: u32 = 0;
pub const SIFT_GPU_REQ_RESIDENT: u32 = 1;
pub use crate::consts::{SIFT_VK_CANCELLED, SIFT_VK_FAIL, SIFT_VK_LOST, SIFT_VK_OK};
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
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr().cast::<c_char>(), dst, n);
        *dst.add(n) = 0;
    }
}
#[inline]
pub unsafe fn copy_cstr(dst: *mut c_char, cap: usize, src: *const c_char) {
    unsafe {
        if src.is_null() {
            {
                write_cstr(dst, cap, b"")
            };
            return;
        }
        let bytes = { CStr::from_ptr(src) }.to_bytes();
        {
            write_cstr(dst, cap, bytes)
        };
    }
}
#[inline]
pub unsafe fn stage_ptr(shm: *mut CSiftGpuShm, slot_idx: c_int) -> *mut c_char {
    let hdr_aligned = (size_of::<CSiftGpuShm>() + 63) & !63;
    let off = hdr_aligned + (slot_idx as usize) * SIFT_GPU_STAGE_BYTES;
    unsafe { shm.cast::<c_char>().add(off) }
}
#[inline]
pub fn now_us() -> i64 {
    let mut now = 0;
    let _ = unsafe { crate::shared::externs::sift_gpu_pg_now(&raw mut now) };
    now
}
pub unsafe extern "C" fn query_cancelled() -> bool {
    let mut cancelled = false;
    let _ = unsafe { crate::shared::externs::sift_gpu_pg_cancelled(0, &raw mut cancelled) };
    cancelled
}
unsafe extern "C" fn account_to(arg: *mut c_void, delta: i64) {
    if !arg.is_null() {
        let atom = unsafe { &*arg.cast::<core::sync::atomic::AtomicU64>() };
        atom.fetch_add(delta as u64, Ordering::Relaxed);
    }
}
#[inline]
unsafe fn heartbeat(shm: *mut CSiftGpuShm) {
    if !shm.is_null() {
        unsafe {
            (*shm)
                .heartbeat_us
                .store(now_us() as u64, Ordering::Relaxed)
        };
    }
}
unsafe extern "C" fn worker_cancelled() -> bool {
    unsafe {
        let wp = WORKER_PTR.with(Cell::get);
        if wp.is_null() {
            return true;
        }
        let w = { &*wp };
        {
            heartbeat(w.shm)
        };
        let cancelled = if w.cur.is_null() {
            false
        } else {
            (*w.cur).cancelled.load(Ordering::Acquire) == w.gen_id
        };
        if cancelled {
            return true;
        }
        let mut cancelled = false;
        let _ = { crate::shared::externs::sift_gpu_pg_cancelled(1, &raw mut cancelled) };
        cancelled
    }
}
unsafe extern "C" fn shm_init_cb(ptr: *mut c_void, _size: usize) {
    unsafe { sift_rs_gpu_shm_init(ptr.cast::<CSiftGpuShm>()) };
}
pub unsafe fn attach_shm(err: &mut SiftErrBuf) -> Result<*mut CSiftGpuShm, SiftStatus> {
    let cur = SHM_PTR.with(Cell::get);
    if !cur.is_null() {
        return Ok(cur);
    }
    let mut shared_memory = ptr::null_mut();
    let st = unsafe {
        crate::shared::externs::sift_gpu_pg_attach(
            (shm_init_cb as *mut u8).cast(),
            &raw mut shared_memory,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let p = shared_memory.cast::<CSiftGpuShm>();
    SHM_PTR.with(|c| c.set(p));
    Ok(p)
}
unsafe extern "C" fn worker_exit_cb(_code: c_int, arg: u64) {
    unsafe {
        let wp = WORKER_PTR.with(Cell::get);
        if wp.is_null() {
            return;
        }
        let w = { &mut *wp };
        let shm = arg as usize as *mut CSiftGpuShm;
        let mut pid = 0;
        let _ = { crate::shared::externs::sift_gpu_pg_pid(&raw mut pid) };
        let my_pid = pid as u32;
        {
            sift_rs_gpu_worker_exit_cleanup(shm, my_pid, w.cur, w.gen_id)
        };
        if !w.jobcx.is_null() {
            let _ = {
                crate::shared::externs::sift_gpu_pg_release(
                    w.basecx.cast(),
                    w.jobcx.cast(),
                    false,
                    ptr::null_mut(),
                )
            };
            w.jobcx = ptr::null_mut();
        }
        {
            sift_vk_seat_close(&mut w.seat)
        };
    }
}
unsafe fn worker_open(
    w: &mut WorkerState,
    device: *const c_char,
    software: bool,
    cache_bytes: u64,
    err: *mut c_char,
    errlen: usize,
) -> bool {
    unsafe {
        let opens = w.seat.opens;
        let vk = { sift_vk_seat_follow(&mut w.seat, device, software, cache_bytes) };
        if vk.is_null() {
            {
                copy_cstr(err, errlen, w.seat.err.as_ptr())
            };
            return false;
        }
        if w.seat.opens != opens {
            {
                sift_vk_set_account(vk, Some(account_to), (&raw mut (*w.shm).host_bytes).cast());
                let caps = sift_vk_caps(vk).cast::<CSiftVkCaps>();
                sift_rs_gpu_caps_publish(w.shm, caps);
            }
        }
        true
    }
}
unsafe fn serve_run(
    w: &mut WorkerState,
    s: *mut CSiftGpuSlot,
    stage: *mut c_char,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sr = { &mut *s };
        let mut buf = stage;
        if sr.job.wire_bytes > SIFT_GPU_STAGE_BYTES as u64 {
            let limit = sift_gpu::worker_proto::worker_wire_limit(
                sr.job.host_budget,
                MAX_ALLOC_SIZE as u64,
            );
            if sr.job.wire_bytes > limit {
                {
                    sift_rs_gpu_slot_fail_wire_limit(s)
                };
                return SiftStatus::Ok;
            }
            let raw = {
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
            let st = { sift_rs_gpu_worker_read_wire(s, w.gen_id, stage, buf, &mut ok, eb) };
            if st != SiftStatus::Ok || !ok {
                return st;
            }
        }
        let nchunks = sr.job.nchunks.max(1) as usize;
        let ngran = sr.job.ngran.max(1) as usize;
        let chunks_raw = {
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
        let grans_raw = {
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
        let mut job: CSiftVkJob = { core::mem::zeroed() };
        {
            sift_rs_gpu_wire_unpack(
                buf,
                &sr.job,
                chunks_raw.cast::<CSiftVkChunk>(),
                grans_raw.cast::<CSiftVkGranule>(),
                &mut job,
            );
        }
        let mut res: CSiftVkResult = { core::mem::zeroed() };
        let vk_st = {
            sift_vk_run(
                w.seat.vk,
                (&raw const job).cast::<SiftVkJob>(),
                Some(worker_cancelled),
                (&raw mut res).cast::<SiftVkResult>(),
            )
        };
        {
            let vk_err = sift_vk_error(w.seat.vk);
            sift_rs_gpu_worker_write_result(s, w.gen_id, stage, &res, vk_st, vk_err, eb)
        }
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
    unsafe {
        let (w, s, stage) =
            { &mut *arg.cast::<(*mut WorkerState, *mut CSiftGpuSlot, *mut c_char)>() };
        let (wr, sr) = { (&mut **w, &mut **s) };
        if !{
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
        let is_sw = { (*sift_vk_caps(wr.seat.vk)).software };
        if !sr.software && is_sw {
            sr.status = SIFT_VK_FAIL;
            {
                write_cstr(
                    sr.error.as_mut_ptr(),
                    sr.error.len(),
                    b"the only device is a software one, which sift.gpu = on alone may use",
                );
            }
            return SiftStatus::Ok;
        }
        if sr.kind == SIFT_GPU_REQ_RESIDENT {
            let fit = { sift_vk_fit_cache(wr.seat.vk, sr.tables) };
            sr.status = if fit { SIFT_VK_OK } else { SIFT_VK_FAIL };
            if sr.status == SIFT_VK_OK {
                let out_off = sift_rs_gpu_resident_out_off(sr.nkeys, size_of::<SiftVkKey>());
                {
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
        serve_run(wr, *s, *stage, &mut *eb)
    }
}
unsafe fn serve(w: &mut WorkerState, s: *mut CSiftGpuSlot, gen_id: u32, stage: *mut c_char) {
    unsafe {
        let mut context = core::ptr::null_mut();
        if {
            sift_apc_rank_cxt_new(
                w.basecx.cast(),
                c"sift gpu job".as_ptr(),
                &mut context,
                ptr::null_mut(),
            )
        } != SiftStatus::Ok
        {
            return;
        }
        w.jobcx = context.cast::<HostMemCtx>();
        w.cur = s;
        w.gen_id = gen_id;
        {
            (*s).error[0] = 0;
            ptr::write_bytes(&mut (*s).res, 0, 1);
        }
        let mut tup = (w as *mut WorkerState, s, stage);
        let mut eb = SiftErrBuf::zero();
        let mut error_message = ptr::null_mut();
        let mut failed = false;
        let _ = {
            crate::shared::externs::sift_gpu_pg_serve(
                w.jobcx.cast(),
                (serve_body_cb as *mut u8).cast(),
                (&raw mut tup).cast(),
                (&raw mut eb).cast(),
                &raw mut error_message,
                &raw mut failed,
            )
        };
        if failed {
            {
                let _ = sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING);
                let _ = sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING);
                (*s).status = SIFT_VK_FAIL;
                let msg_ptr = if !error_message.is_null() {
                    error_message.cast::<c_char>().cast_const()
                } else {
                    eb.msg.as_ptr().cast::<c_char>()
                };
                copy_cstr((*s).error.as_mut_ptr(), (*s).error.len(), msg_ptr);
                let cancelled = (*s).cancelled.load(Ordering::Acquire) == gen_id;
                if !cancelled {
                    let _ = crate::shared::externs::sift_gpu_pg_log(
                        (*s).error.as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                    );
                }
            }
        }
        let _ = {
            crate::shared::externs::sift_gpu_pg_release(
                w.basecx.cast(),
                w.jobcx.cast(),
                true,
                ptr::null_mut(),
            )
        };
        w.jobcx = ptr::null_mut();
        w.cur = ptr::null();
        {
            sift_gpu_slot_finish(s, gen_id, SIFT_GPU_S_RUNNING)
        };
    }
}
fn worker_idle_release(w: &mut WorkerState) {
    unsafe {
        {
            sift_vk_seat_close(&mut w.seat)
        };
        let mut free_mask = 0u64;
        for i in 0..SIFT_GPU_SLOTS {
            let word = { (*w.shm).slot[i].word.load(Ordering::Acquire) };
            if slot_word_state(word) == sift_gpu::shm::GpuSlotState::Free {
                free_mask |= 1u64 << i;
            }
        }
        let _ = { crate::shared::externs::sift_gpu_pg_idle(w.shm.cast(), free_mask) };
    }
}
fn worker_loop(w: &mut WorkerState, extra: &WorkerExtra) {
    unsafe {
        let shm = w.shm;
        let mut last_job = now_us();
        let mut released = false;
        if !{
            worker_open_or_copy(
                w,
                extra.device.as_ptr(),
                extra.software,
                extra.cache_mb,
                &mut (*shm).last_error,
            )
        } {
            {
                (*shm)
                    .failed_at_us
                    .store(now_us() as u64, Ordering::Relaxed);
                let _ = sift_rs_gpu_worker_settle(shm, SIFT_GPU_W_FAILED);
            }
            return;
        }
        if !{ sift_rs_gpu_worker_settle(shm, SIFT_GPU_W_READY) } {
            {
                sift_vk_seat_close(&mut w.seat)
            };
            return;
        }
        loop {
            let mut did = false;
            let _ = { crate::shared::externs::sift_gpu_pg_reset() };
            {
                heartbeat(shm)
            };
            for i in 0..SIFT_GPU_SLOTS {
                let mut gen_id = 0u32;
                let act = { sift_rs_gpu_worker_poll_slot(shm, i as c_int, &mut gen_id) };
                if act == 0 {
                    continue;
                }
                did = true;
                if act == 2 {
                    {
                        serve(w, &mut (*shm).slot[i], gen_id, stage_ptr(shm, i as c_int))
                    };
                }
            }
            let mut eb = SiftErrBuf::default();
            if { sift_host_check_interrupts(&mut eb) } != SiftStatus::Ok {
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
                    {
                        worker_idle_release(w)
                    };
                    released = true;
                }
                let _ = { crate::shared::externs::sift_gpu_pg_wait(1000, ptr::null_mut()) };
            }
        }
        {
            sift_vk_seat_close(&mut w.seat)
        };
    }
}
pub unsafe extern "C" fn sift_tgv_gpu_worker_main() {
    unsafe {
        if !{ sift_tgv_gpu_built() } {
            let _ = { crate::shared::externs::sift_gpu_pg_exit(0) };
            return;
        }
        let mut w = WorkerState::zeroed();
        let mut extra = WorkerExtra {
            cache_mb: 0,
            software: false,
            device: [0; 64],
        };
        let mut pid = size_of::<WorkerExtra>() as u64;
        let mut procno = 0;
        let mut context = ptr::null_mut();
        let _ = {
            crate::shared::externs::sift_gpu_pg_worker(
                (&raw mut extra).cast(),
                pid,
                &raw mut pid,
                &raw mut procno,
                &raw mut context,
                ptr::null_mut(),
            )
        };
        let my_pid = pid as u32;
        let my_procno = procno as c_int;
        w.basecx = context.cast::<HostMemCtx>();
        let mut eb = SiftErrBuf::zero();
        let Ok(shm) = ({ attach_shm(&mut eb) }) else {
            let _ = { crate::shared::externs::sift_gpu_pg_exit(1) };
            return;
        };
        if shm.is_null() {
            let _ = { crate::shared::externs::sift_gpu_pg_exit(1) };
            return;
        }
        w.shm = shm;
        WORKER_PTR.with(|c| c.set(&raw mut w));
        if !{ sift_rs_gpu_worker_claim(shm, my_pid) } {
            let _ = { crate::shared::externs::sift_gpu_pg_exit(0) };
            return;
        }
        let _ = {
            crate::shared::externs::sift_gpu_pg_on_exit(
                (worker_exit_cb as *mut u8).cast(),
                shm.cast(),
                ptr::null_mut(),
            )
        };
        {
            (*shm).worker_procno = my_procno;
            heartbeat(shm);
            worker_loop(&mut w, &extra);
        }
        let _ = { crate::shared::externs::sift_gpu_pg_exit(0) };
    }
}
