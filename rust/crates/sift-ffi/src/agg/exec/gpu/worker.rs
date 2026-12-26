//! Thin C-ABI bridges for GPU background worker protocol and local host budget
//! (`src/agg/gpu/worker.c`, `src/agg/gpu/local.c`), backed by `sift_gpu::worker_proto`.

use crate::agg::exec::gpu::slot::SIFT_GPU_S_FREE;
use crate::agg::exec::gpu::slot::SIFT_GPU_S_PAGE;
use crate::agg::exec::gpu::slot::SIFT_GPU_S_REQ_PAGE;
use crate::agg::exec::gpu::slot::SIFT_GPU_S_RUNNING;
use crate::agg::exec::gpu::slot::SIFT_GPU_S_SUBMITTED;
use crate::agg::exec::gpu::slot::SIFT_GPU_W_READY;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_gpu::shm::{
    GpuSlotState, GpuWorkerState, SIFT_GPU_NOT_THERE, SIFT_GPU_SHM_VERSION, SIFT_GPU_SLOTS,
    SIFT_GPU_STAGE_BYTES, pack_slot_word, slot_word_gen, slot_word_state,
};
use sift_gpu::vk_types::SIFT_VK_MAXCOLS;
use sift_gpu::worker_proto::{
    EnsureWorkerAction, SIFT_GPU_SHM_WIRE_MAGIC, ensure_worker_action, resident_batch_cap,
    resident_out_off, result_fits_host_budget, result_total_bytes, slot_exit_should_lose,
    stage_page_len, status_has_data, worker_idle_action, worker_wire_limit,
};

use crate::agg::exec::gpu::slot::{
    sift_gpu_slot_abandon, sift_gpu_slot_finish, sift_gpu_slot_move, sift_gpu_slot_set,
    sift_gpu_worker_alive, sift_gpu_worker_fresh, sift_r3_gpu_set_latch, sift_rs_gpu_slot_handoff,
    sift_rs_gpu_slot_wait,
};
use crate::agg::exec::gpu::wire::{
    CSiftGpuShm, CSiftGpuSlot, CSiftGpuWireChunk, CSiftGpuWireGran, CSiftGpuWireJob, CSiftVkCaps,
    CSiftVkChunk, CSiftVkGranule, CSiftVkJob, CSiftVkResult, sift_gpu_wire_pack_slice,
};

const SIFT_GPU_W_STOPPED: u32 = 0;
const SIFT_GPU_W_STARTING: u32 = 1;
const SIFT_GPU_W_STOPPING: u32 = 4;

use crate::agg::exec::consts::SIFT_VK_FAIL;
use crate::agg::exec::consts::SIFT_VK_LOST;
use crate::agg::exec::consts::SIFT_VK_NEED_BYTES;
use crate::agg::exec::consts::SIFT_VK_PROG_ERROR;

#[inline]
unsafe fn write_cstr_buf(dst: *mut c_char, cap: usize, msg: &[u8]) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let n = msg.len().min(cap - 1);
    // SAFETY: caller provides writable `dst` of `cap` bytes.
    unsafe {
        ptr::copy_nonoverlapping(msg.as_ptr().cast::<c_char>(), dst, n);
        *dst.add(n) = 0;
    }
}

#[inline]
unsafe fn stage_ptr_for(shm: *mut CSiftGpuShm, slot_idx: c_int) -> *mut c_char {
    let hdr_aligned = (size_of::<CSiftGpuShm>() + 63) & !63;
    let off = hdr_aligned + (slot_idx as usize) * SIFT_GPU_STAGE_BYTES;
    // SAFETY: `shm` was allocated with `SIFT_GPU_SHM_BYTES` covering all slots.
    unsafe { shm.cast::<c_char>().add(off) }
}

/// Initializes a freshly created `SiftGpuShm` segment.
///
/// # Safety
/// `shm` must point to writable shared memory of size `sizeof(SiftGpuShm)`.
pub(crate) unsafe fn sift_rs_gpu_shm_init(shm: *mut CSiftGpuShm) {
    if shm.is_null() {
        return;
    }
    // SAFETY: caller grants exclusive init access to `shm`.
    unsafe {
        ptr::write_bytes(shm, 0, 1);
        (*shm).magic = SIFT_GPU_SHM_WIRE_MAGIC;
        (*shm).version = SIFT_GPU_SHM_VERSION;
        (*shm)
            .worker_state
            .store(SIFT_GPU_W_STOPPED, Ordering::Relaxed);
        (*shm).worker_pid.store(0, Ordering::Relaxed);
        (*shm).heartbeat_us.store(0, Ordering::Relaxed);
        (*shm).failed_at_us.store(0, Ordering::Relaxed);
        (*shm).host_bytes.store(0, Ordering::Relaxed);
        (*shm).caps_seq.store(0, Ordering::Relaxed);
        let free_word = pack_slot_word(0, GpuSlotState::Free);
        for s in &(*shm).slot {
            s.word.store(free_word, Ordering::Relaxed);
            s.cancelled.store(0, Ordering::Relaxed);
        }
    }
}

/// Unpacks a wire job from `stage` into pre-allocated `chunks`, `grans`, and `job_out`.
///
/// # Safety
/// `stage`, `wj`, `chunks`, `grans`, and `job_out` must cover their declared counts.
pub(crate) unsafe fn sift_rs_gpu_wire_unpack(
    stage: *mut c_char,
    wj: *const CSiftGpuWireJob,
    chunks: *mut CSiftVkChunk,
    grans: *mut CSiftVkGranule,
    job_out: *mut CSiftVkJob,
) {
    if stage.is_null() || wj.is_null() || chunks.is_null() || grans.is_null() || job_out.is_null() {
        return;
    }
    // SAFETY: caller provides valid wire buffer and output buffers sized to `wj.nchunks`/`wj.ngran`.
    unsafe {
        let w = &*wj;
        let wc = stage.add(w.chunk_off as usize).cast::<CSiftGpuWireChunk>();
        let wg = stage.add(w.gran_off as usize).cast::<CSiftGpuWireGran>();
        let nchunks = w.nchunks as usize;
        let ngran = w.ngran as usize;

        for k in 0..nchunks {
            let src = &*wc.add(k);
            let bytes = if src.data_off == SIFT_GPU_NOT_THERE {
                ptr::null()
            } else {
                stage.add(src.data_off as usize).cast::<c_void>()
            };
            ptr::write(
                chunks.add(k),
                CSiftVkChunk {
                    key: src.key,
                    bytes,
                    len: src.len,
                    enc: src.enc,
                    flags: src.flags,
                    nrows: src.nrows,
                    nnonnull: src.nnonnull,
                    vlen: src.vlen,
                    rawlen: src.rawlen,
                    w: src.w,
                    base: src.base,
                },
            );
        }
        for g in 0..ngran {
            let src = &*wg.add(g);
            let mut col = [ptr::null::<CSiftVkChunk>(); SIFT_VK_MAXCOLS];
            for (c, dst) in col.iter_mut().enumerate() {
                let ci = src.col[c];
                if ci != u32::MAX {
                    *dst = chunks.add(ci as usize);
                }
            }
            let dead = if src.dead_off == SIFT_GPU_NOT_THERE {
                ptr::null()
            } else {
                stage.add(src.dead_off as usize).cast::<u32>()
            };
            ptr::write(
                grans.add(g),
                CSiftVkGranule {
                    id: src.id,
                    nrows: src.nrows,
                    dead,
                    col,
                },
            );
        }
        ptr::write(
            job_out,
            CSiftVkJob {
                mode: w.mode,
                ncols: w.ncols,
                ngran: w.ngran,
                gran: grans,
                nops: w.nops,
                ops: stage.add(w.ops_off as usize).cast::<u32>(),
                npool: w.npool,
                pool: stage.add(w.pool_off as usize).cast::<u32>(),
                where_slot: w.where_slot,
                nkeys: w.nkeys,
                key_reg: w.key_reg,
                naggs: w.naggs,
                agg: w.agg,
                dense_kmin: w.dense_kmin,
                dense_span: w.dense_span,
                est_groups: w.est_groups,
                tables: w.tables,
                finish: w.finish,
                partial: w.partial,
                topk: w.topk,
                topn_k: w.topn_k,
                topn_desc: w.topn_desc,
                topn_nulls: w.topn_nulls,
                sort_float: w.sort_float,
                sort_reg: w.sort_reg,
                max_cand: w.max_cand,
                host_budget: w.host_budget,
                tab: w.tab,
            },
        );
    }
}

/// Attempts to claim ownership of the worker PID slot in `shm`.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub(crate) unsafe fn sift_rs_gpu_worker_claim(shm: *mut CSiftGpuShm, my_pid: u32) -> bool {
    if shm.is_null() {
        return false;
    }
    // SAFETY: `shm` is valid shared memory.
    unsafe {
        let pid = (*shm).worker_pid.load(Ordering::Relaxed);
        (pid == 0 || !sift_gpu_worker_alive(shm))
            && (*shm)
                .worker_pid
                .compare_exchange(pid, my_pid, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
    }
}

/// Transitions `worker_state` from `STARTING` to `to` after a release fence.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub(crate) unsafe fn sift_rs_gpu_worker_settle(shm: *mut CSiftGpuShm, to: u32) -> bool {
    if shm.is_null() {
        return false;
    }
    fence(Ordering::Release);
    // SAFETY: `shm` is valid shared memory.
    unsafe {
        (*shm)
            .worker_state
            .compare_exchange(SIFT_GPU_W_STARTING, to, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// Abandons a `STARTING` worker state when no worker process is alive.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub(crate) unsafe fn sift_rs_gpu_worker_abandon_start(shm: *mut CSiftGpuShm) -> bool {
    if shm.is_null() {
        return false;
    }
    // SAFETY: `shm` is valid shared memory.
    unsafe {
        !sift_gpu_worker_alive(shm)
            && (*shm)
                .worker_state
                .compare_exchange(
                    SIFT_GPU_W_STARTING,
                    SIFT_GPU_W_STOPPED,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok()
    }
}

/// Marks in-flight and queued slots lost when the GPU worker exits, and settles state.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`; `cur_slot` is null or points into `shm.slot`.
pub(crate) unsafe fn sift_rs_gpu_worker_exit_cleanup(
    shm: *mut CSiftGpuShm,
    my_pid: u32,
    cur_slot: *const CSiftGpuSlot,
    cur_gen: u32,
) {
    if shm.is_null() {
        return;
    }
    // SAFETY: `shm` is valid shared memory.
    unsafe {
        let owner = (*shm)
            .worker_pid
            .compare_exchange(my_pid, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        let stopping = owner
            && (*shm)
                .worker_state
                .compare_exchange(
                    SIFT_GPU_W_READY,
                    SIFT_GPU_W_STOPPING,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok();

        for i in 0..SIFT_GPU_SLOTS {
            let s = ptr::addr_of_mut!((*shm).slot[i]);
            let w = (*s).word.load(Ordering::Relaxed);
            let g = slot_word_gen(w);
            let sst = slot_word_state(w);
            let is_cur = s.cast_const() == cur_slot && g == cur_gen;
            if slot_exit_should_lose(sst, is_cur, stopping) {
                if matches!(sst, GpuSlotState::Submitted)
                    && !sift_gpu_slot_move(s, g, SIFT_GPU_S_SUBMITTED, SIFT_GPU_S_RUNNING)
                {
                    continue;
                }
                (*s).status = SIFT_VK_LOST;
                write_cstr_buf(
                    (*s).error.as_mut_ptr(),
                    (*s).error.len(),
                    b"the GPU worker ended",
                );
                let _ = sift_gpu_slot_move(s, g, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING);
                let _ = sift_gpu_slot_move(s, g, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING);
                sift_gpu_slot_finish(s, g, SIFT_GPU_S_RUNNING);
            }
        }
        if stopping {
            fence(Ordering::Release);
            (*shm)
                .worker_state
                .store(SIFT_GPU_W_STOPPED, Ordering::Relaxed);
        } else if owner {
            let _ = sift_rs_gpu_worker_settle(shm, SIFT_GPU_W_STOPPED);
        }
    }
}

/// Publishes device capabilities into `shm` under the seqlock.
///
/// # Safety
/// `shm` and `caps` must be valid.
pub(crate) unsafe fn sift_rs_gpu_caps_publish(shm: *mut CSiftGpuShm, caps: *const CSiftVkCaps) {
    if shm.is_null() || caps.is_null() {
        return;
    }
    // SAFETY: worker is the single writer of `caps`.
    unsafe {
        (*shm).caps_seq.fetch_add(1, Ordering::SeqCst);
        ptr::write(ptr::addr_of_mut!((*shm).caps), ptr::read(caps));
        (*shm).caps_seq.fetch_add(1, Ordering::SeqCst);
    }
}

/// Reads device capabilities from `shm` consistently via the seqlock.
///
/// # Safety
/// `shm` and `caps_out` must be valid.
pub(crate) unsafe fn sift_rs_gpu_caps_read(shm: *mut CSiftGpuShm, caps_out: *mut CSiftVkCaps) {
    if shm.is_null() || caps_out.is_null() {
        return;
    }
    // SAFETY: seqlock loop retries until an even, unchanged sequence is observed.
    unsafe {
        loop {
            let seq = (*shm).caps_seq.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let copy = ptr::read(ptr::addr_of!((*shm).caps));
            fence(Ordering::Acquire);
            if (seq & 1) == 0 && (*shm).caps_seq.load(Ordering::Relaxed) == seq {
                ptr::write(caps_out, copy);
                return;
            }
        }
    }
}

/// Returns the maximum wire payload accepted for `host_budget` and `max_alloc`.
pub(crate) fn sift_rs_gpu_worker_wire_limit(host_budget: u64, max_alloc: u64) -> u64 {
    worker_wire_limit(host_budget, max_alloc)
}

/// Reassembles a multi-page wire request from `stage` into `dst_buf`.
///
/// # Safety
/// `s`, `stage`, `dst_buf`, `ok_out` must be valid (`dst_buf` >= `s.job.wire_bytes`).
pub(crate) unsafe fn sift_rs_gpu_worker_read_wire(
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    stage: *const c_char,
    dst_buf: *mut c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if s.is_null() || stage.is_null() || dst_buf.is_null() || ok_out.is_null() {
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: `dst_buf` covers `wire_bytes` and `stage` covers `SIFT_GPU_STAGE_BYTES`.
    unsafe {
        let total = (*s).job.wire_bytes;
        let stage_cap = SIFT_GPU_STAGE_BYTES as u64;
        let first = stage_page_len(0, total, 0, stage_cap) as usize;
        ptr::copy_nonoverlapping(stage, dst_buf, first);
        let mut off = first as u64;
        while off < total {
            let mut handed = false;
            let st = sift_rs_gpu_slot_handoff(s, gen_id, SIFT_GPU_S_REQ_PAGE, &mut handed, err);
            if !st.is_ok() {
                return st;
            }
            if !handed {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            let n = stage_page_len(off, total, 0, stage_cap) as usize;
            ptr::copy_nonoverlapping(stage, dst_buf.add(off as usize), n);
            off += n as u64;
        }
        *ok_out = true;
    }
    SiftStatus::Ok
}

/// Writes `SiftVkResult` payload (`acc`, `cand`, `retry`) into `stage` pages and sets slot fields.
///
/// # Safety
/// `s`, `stage`, `res` must be valid; `vk_err` is null or NUL-terminated.
pub(crate) unsafe fn sift_rs_gpu_worker_write_result(
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    stage: *mut c_char,
    res: *const CSiftVkResult,
    status: u32,
    vk_err: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if s.is_null() || stage.is_null() || res.is_null() {
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: `s`, `stage`, and `res` pointers are valid for their declared byte lengths.
    unsafe {
        let r = &*res;
        let acc = (r.acc_words as u64) * 8;
        let cand = (r.ncand as u64) * 16;
        let retry = (r.retry_words as u64) * 8;
        (*s).acc_bytes = acc;
        (*s).cand_bytes = cand;
        (*s).res = *r;
        (*s).status = status;

        if status_has_data(status) {
            let srcs = [
                (r.acc.cast::<c_char>(), acc),
                (r.cand.cast::<c_char>(), cand),
                (r.retry.cast::<c_char>(), retry),
            ];
            let stage_cap = SIFT_GPU_STAGE_BYTES as u64;
            let mut left = acc + cand + retry;
            let mut used = 0u64;
            for (src, total) in srcs {
                let mut off = 0u64;
                while off < total {
                    let n = stage_page_len(off, total, used, stage_cap);
                    ptr::copy_nonoverlapping(
                        src.add(off as usize),
                        stage.add(used as usize),
                        n as usize,
                    );
                    off += n;
                    left -= n;
                    used += n;
                    if used == stage_cap && left > 0 {
                        let mut handed = false;
                        let st =
                            sift_rs_gpu_slot_handoff(s, gen_id, SIFT_GPU_S_PAGE, &mut handed, err);
                        if !st.is_ok() {
                            return st;
                        }
                        if !handed {
                            return SiftStatus::Ok;
                        }
                        used = 0;
                    }
                }
            }
        } else if status != SIFT_VK_PROG_ERROR && status != SIFT_VK_NEED_BYTES && !vk_err.is_null()
        {
            let bytes = CStr::from_ptr(vk_err).to_bytes();
            write_cstr_buf((*s).error.as_mut_ptr(), (*s).error.len(), bytes);
        }
    }
    SiftStatus::Ok
}

/// Evaluates the worker idle loop action (`0=Wait, 1=ReleaseDevice, 2=Exit`).
pub(crate) fn sift_rs_gpu_worker_idle_action(now_us: i64, last_job_us: i64, released: bool) -> u32 {
    worker_idle_action(now_us, last_job_us, released) as u32
}

/// Polls one slot in the worker loop: `0=skip, 1=cancelled_freed, 2=serve`.
///
/// # Safety
/// `shm` and `gen_out` must be valid.
pub(crate) unsafe fn sift_rs_gpu_worker_poll_slot(
    shm: *mut CSiftGpuShm,
    slot_idx: c_int,
    gen_out: *mut u32,
) -> u32 {
    if shm.is_null() || gen_out.is_null() || slot_idx < 0 || (slot_idx as usize) >= SIFT_GPU_SLOTS {
        return 0;
    }
    // SAFETY: `slot_idx` is in bounds of `shm.slot`.
    unsafe {
        let s = ptr::addr_of_mut!((*shm).slot[slot_idx as usize]);
        let g = slot_word_gen((*s).word.load(Ordering::Relaxed));
        if !sift_gpu_slot_move(s, g, SIFT_GPU_S_SUBMITTED, SIFT_GPU_S_RUNNING) {
            return 0;
        }
        *gen_out = g;
        if (*s).cancelled.load(Ordering::Relaxed) == g {
            let _ = sift_gpu_slot_move(s, g, SIFT_GPU_S_RUNNING, SIFT_GPU_S_FREE);
            return 1;
        }
        2
    }
}

/// Evaluates one iteration of `ensure_worker` (`0=Ready, 1=Failed, 2=Claim, 3=Wait, 4=Timeout`).
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub(crate) unsafe fn sift_rs_gpu_ensure_worker_step(
    shm: *mut CSiftGpuShm,
    now_us: u64,
    waited_ms: c_int,
) -> u32 {
    if shm.is_null() {
        return EnsureWorkerAction::Timeout as u32;
    }
    // SAFETY: `shm` is valid shared memory.
    unsafe {
        let raw_st = (*shm).worker_state.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let st = GpuWorkerState::from_u32(raw_st);
        let fresh = if matches!(st, GpuWorkerState::Ready) {
            sift_gpu_worker_fresh(shm)
        } else {
            false
        };
        let failed_at = (*shm).failed_at_us.load(Ordering::Relaxed);
        let act = ensure_worker_action(st, fresh, failed_at, now_us, waited_ms);
        if matches!(act, EnsureWorkerAction::ClaimAndRegister) {
            let claimed = (*shm)
                .worker_state
                .compare_exchange(
                    raw_st,
                    SIFT_GPU_W_STARTING,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                )
                .is_ok();
            return if claimed {
                EnsureWorkerAction::ClaimAndRegister as u32
            } else {
                EnsureWorkerAction::WaitSlice as u32
            };
        }
        act as u32
    }
}

/// Fills common request metadata into a claimed slot.
///
/// # Safety
/// `s` must be valid; `device` is null or NUL-terminated.
pub(crate) unsafe fn sift_rs_gpu_fill_request(
    s: *mut CSiftGpuSlot,
    kind: u32,
    cache_mb: u32,
    software: bool,
    device: *const c_char,
) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is owned by the calling backend; `device` is NUL-terminated when non-null.
    unsafe {
        (*s).kind = kind;
        (*s).cache_mb = cache_mb;
        (*s).software = software;
        let bytes = if device.is_null() {
            &[][..]
        } else {
            CStr::from_ptr(device).to_bytes()
        };
        write_cstr_buf((*s).device.as_mut_ptr(), (*s).device.len(), bytes);
    }
}

/// Submits a single-stage request (e.g. `REQ_RESIDENT`) and waits for completion.
///
/// # Safety
/// `shm`, `err_buf`, `ok_out` must be valid.
pub(crate) unsafe fn sift_rs_gpu_submit(
    shm: *mut CSiftGpuShm,
    slot_idx: c_int,
    gen_id: u32,
    err_buf: *mut c_char,
    err_cap: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if shm.is_null() || ok_out.is_null() || slot_idx < 0 || (slot_idx as usize) >= SIFT_GPU_SLOTS {
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: `slot_idx` is in bounds and `shm` is valid.
    unsafe {
        let s = ptr::addr_of_mut!((*shm).slot[slot_idx as usize]);
        sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_SUBMITTED);
        sift_r3_gpu_set_latch((*shm).worker_procno);
        let mut st_out = 0u32;
        let wst = sift_rs_gpu_slot_wait(shm, s, gen_id, &mut st_out, err);
        if !wst.is_ok() {
            return wst;
        }
        if st_out != SIFT_GPU_S_FREE {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        write_cstr_buf(err_buf, err_cap, b"the GPU worker is gone");
        sift_gpu_slot_abandon(shm, s, gen_id);
        *ok_out = false;
    }
    SiftStatus::Ok
}

/// Submits a possibly multi-page wire job to the GPU worker and waits until execution completes.
///
/// # Safety
/// `shm`, `job`, `err_buf`, `ok_out` must be valid.
pub(crate) unsafe fn sift_rs_gpu_submit_paged(
    shm: *mut CSiftGpuShm,
    slot_idx: c_int,
    gen_id: u32,
    job: *const CSiftVkJob,
    err_buf: *mut c_char,
    err_cap: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if shm.is_null()
        || job.is_null()
        || ok_out.is_null()
        || slot_idx < 0
        || (slot_idx as usize) >= SIFT_GPU_SLOTS
    {
        return SiftStatus::ErrInvalidParam;
    }
    // SAFETY: `slot_idx` is in bounds and `shm`/`job` are valid.
    unsafe {
        let s = ptr::addr_of_mut!((*shm).slot[slot_idx as usize]);
        let stage = stage_ptr_for(shm, slot_idx);
        let total = (*s).job.wire_bytes;
        let stage_cap = SIFT_GPU_STAGE_BYTES as u64;
        let mut off = stage_page_len(0, total, 0, stage_cap);

        sift_gpu_wire_pack_slice(stage.cast::<u8>(), 0, off, ptr::addr_of!((*s).job), job);
        sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_SUBMITTED);
        sift_r3_gpu_set_latch((*shm).worker_procno);

        loop {
            let mut st_out = 0u32;
            let wst = sift_rs_gpu_slot_wait(shm, s, gen_id, &mut st_out, err);
            if !wst.is_ok() {
                return wst;
            }
            if st_out == SIFT_GPU_S_FREE {
                write_cstr_buf(err_buf, err_cap, b"the GPU worker is gone");
                *ok_out = false;
                return SiftStatus::Ok;
            }
            if st_out != SIFT_GPU_S_REQ_PAGE {
                *ok_out = true;
                return SiftStatus::Ok;
            }
            if off >= total {
                write_cstr_buf(
                    err_buf,
                    err_cap,
                    b"the GPU worker asked for a page past the end of the job",
                );
                *ok_out = false;
                return SiftStatus::Ok;
            }
            let n = stage_page_len(off, total, 0, stage_cap);
            sift_gpu_wire_pack_slice(
                stage.cast::<u8>(),
                off,
                off + n,
                ptr::addr_of!((*s).job),
                job,
            );
            off += n;
            if !sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_REQ_PAGE, SIFT_GPU_S_RUNNING) {
                write_cstr_buf(
                    err_buf,
                    err_cap,
                    b"the GPU worker dropped the job while it was paged",
                );
                *ok_out = false;
                return SiftStatus::Ok;
            }
            sift_r3_gpu_set_latch((*shm).worker_procno);
        }
    }
}

/// Checks whether a remote result fits `host_budget` when not streaming.
pub(crate) fn sift_rs_gpu_result_fits_budget(
    has_sink: bool,
    host_budget: u64,
    acc_bytes: u64,
    cand_bytes: u64,
    retry_words: u32,
) -> bool {
    let total = result_total_bytes(acc_bytes, cand_bytes, retry_words);
    result_fits_host_budget(has_sink, host_budget, total)
}

/// Returns how many `SiftVkKey` entries fit into one `REQ_RESIDENT` staging batch.
pub(crate) fn sift_rs_gpu_resident_batch_cap(key_size: usize) -> u32 {
    resident_batch_cap(key_size)
}

/// Returns the 8-byte aligned output offset for `nkeys` resident flags in staging.
pub(crate) fn sift_rs_gpu_resident_out_off(nkeys: u32, key_size: usize) -> usize {
    resident_out_off(nkeys, key_size)
}

/// Marks a slot failed with a static wire-limit error message and frees nothing (worker side).
///
/// # Safety
/// `s` must be valid.
pub(crate) unsafe fn sift_rs_gpu_slot_fail_wire_limit(s: *mut CSiftGpuSlot) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is owned by the calling worker.
    unsafe {
        (*s).status = SIFT_VK_FAIL;
        write_cstr_buf(
            (*s).error.as_mut_ptr(),
            (*s).error.len(),
            b"the job exceeds the wire transfer limit",
        );
    }
}
