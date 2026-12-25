//! Live C-ABI replacement for `src/agg/gpu/slot.c` (500 LOC).
//!
//! Atomic generation-tagged GPU worker slot state machine, wire job layout and
//! slice packer, and paged result streamer backed by `sift-gpu::shm` constants.

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{Ordering, fence};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::{
    SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, SIFT_GPU_STALE_US, SIFT_VK_RETRY_WORDS, slot_word_gen,
};

use crate::agg1_exec_ffi::alloc_pg_bytes;

use super::gpu_wire::{CSiftGpuShm, CSiftGpuSlot, CSiftVkJob, CSiftVkResult};

const WAIT_SLICE_MS: i32 = 5;
const SLOT_WAIT_MS: i32 = 20;

pub(crate) const SIFT_GPU_W_READY: u32 = 2;
pub(crate) const SIFT_GPU_S_FREE: u32 = 0;
const SIFT_GPU_S_CLAIMED: u32 = 1;
pub(crate) const SIFT_GPU_S_SUBMITTED: u32 = 2;
pub(crate) const SIFT_GPU_S_RUNNING: u32 = 3;
pub(crate) const SIFT_GPU_S_REQ_PAGE: u32 = 4;
pub(crate) const SIFT_GPU_S_PAGE: u32 = 5;
const SIFT_GPU_S_DONE: u32 = 6;

const SIFT_GPU_PART_ACC: u32 = 0;
const SIFT_GPU_PART_CAND: u32 = 1;
const SIFT_GPU_PART_RETRY: u32 = 2;

const SIFT_VK_UNGROUPED: u32 = 0;
const SIFT_VK_DENSE: u32 = 1;
const SIFT_VK_OK: u32 = 0;
const SIFT_VK_PARTIAL: u32 = 10;

type GpuResSink = unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void);

pub(crate) use super::leaf::sift_r3_gpu_set_latch;
use super::leaf::{
    sift_r3_gpu_call_sink, sift_r3_gpu_my_proc, sift_r3_gpu_now_us, sift_r3_gpu_pid_alive,
    sift_r3_gpu_pid_gone, sift_r3_gpu_wait_slice,
};

#[inline]
const fn slot_word(gen_id: u32, st: u32) -> u64 {
    ((gen_id as u64) << 32) | (st as u64)
}

#[inline]
const fn slot_state(word: u64) -> u32 {
    word as u32
}

#[inline]
unsafe fn slot_read(s: *const CSiftGpuSlot) -> u64 {
    // SAFETY: `s` is a valid `SiftGpuSlot`.
    unsafe { (*s).word.load(Ordering::Relaxed) }
}

#[inline]
unsafe fn slot_cancelled(s: *const CSiftGpuSlot, gen_id: u32) -> bool {
    // SAFETY: `s` is a valid `SiftGpuSlot`.
    unsafe { (*s).cancelled.load(Ordering::Relaxed) == gen_id }
}

#[inline]
const fn result_has_data(status: u32) -> bool {
    status == SIFT_VK_OK || status == SIFT_VK_PARTIAL
}

/// Returns whether the GPU worker process recorded in `shm` is alive.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub unsafe extern "C" fn sift_gpu_worker_alive(shm: *const CSiftGpuShm) -> bool {
    // SAFETY: `shm` is a valid `SiftGpuShm`.
    let pid = unsafe { (*shm).worker_pid.load(Ordering::Relaxed) };
    // SAFETY: `sift_r3_gpu_pid_alive` performs `kill(pid, 0)`.
    pid != 0 && unsafe { sift_r3_gpu_pid_alive(pid as i32) }
}

/// Returns whether the GPU worker heartbeat is fresh or the worker PID is alive.
///
/// # Safety
/// `shm` must point to a valid `SiftGpuShm`.
pub unsafe extern "C" fn sift_gpu_worker_fresh(shm: *mut CSiftGpuShm) -> bool {
    // SAFETY: `shm` is a valid `SiftGpuShm`.
    let hb = unsafe { (*shm).heartbeat_us.load(Ordering::Relaxed) };
    // SAFETY: reads PG timestamp without throwing.
    let now = unsafe { sift_r3_gpu_now_us() };
    now.wrapping_sub(hb) < SIFT_GPU_STALE_US
        // SAFETY: `shm` is valid.
        || unsafe { sift_gpu_worker_alive(shm) }
}

/// Atomically moves slot `s` from `(gen, from)` to `(gen, to)`.
///
/// # Safety
/// `s` must point to a valid `SiftGpuSlot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_slot_move(
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    from: u32,
    to: u32,
) -> bool {
    let expected = slot_word(gen_id, from);
    let desired = slot_word(gen_id, to);
    // SAFETY: `s` is a valid `SiftGpuSlot`.
    unsafe {
        (*s).word
            .compare_exchange(expected, desired, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

/// Publishes state `st` for generation `gen_id` after a write barrier.
///
/// # Safety
/// `s` must point to a valid `SiftGpuSlot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_slot_set(s: *mut CSiftGpuSlot, gen_id: u32, st: u32) {
    fence(Ordering::Release);
    // SAFETY: `s` is a valid `SiftGpuSlot`.
    unsafe { (*s).word.store(slot_word(gen_id, st), Ordering::Relaxed) };
}

/// Marks slot `(gen_id, from)` done, wakes owner, and frees if owner cancelled.
///
/// # Safety
/// `s` must point to a valid `SiftGpuSlot`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_slot_finish(s: *mut CSiftGpuSlot, gen_id: u32, from: u32) {
    // SAFETY: reads `owner_procno` while worker owns the slot.
    let owner = unsafe { (*s).owner_procno };
    // SAFETY: `s` is valid.
    if !unsafe { sift_gpu_slot_move(s, gen_id, from, SIFT_GPU_S_DONE) } {
        return;
    }
    // SAFETY: wakes owner proc latch.
    unsafe { sift_r3_gpu_set_latch(owner) };
    // SAFETY: `s` is valid.
    if unsafe { slot_cancelled(s, gen_id) } {
        // SAFETY: frees cancelled slot.
        let _ = unsafe { sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_DONE, SIFT_GPU_S_FREE) };
    }
}

unsafe fn owner_gone(s: *const CSiftGpuSlot, gen_id: u32) -> bool {
    fence(Ordering::Acquire);
    // SAFETY: `s` is valid.
    if unsafe { (*s).owner_gen } != gen_id {
        return false;
    }
    fence(Ordering::Acquire);
    // SAFETY: `s` is valid.
    let pid = unsafe { (*s).owner_pid };
    // SAFETY: checks `kill(pid, 0) != 0 && errno == ESRCH`.
    pid != 0 && unsafe { sift_r3_gpu_pid_gone(pid) }
}

unsafe fn try_claim(s: *mut CSiftGpuSlot, gen_out: *mut u32) -> bool {
    // SAFETY: reads/updates `SiftGpuSlot` fields.
    unsafe {
        let mut w = slot_read(s);
        let st = slot_state(w);
        let old_gen = slot_word_gen(w);
        if (st == SIFT_GPU_S_CLAIMED || st == SIFT_GPU_S_DONE) && owner_gone(s, old_gen) {
            let _ = sift_gpu_slot_move(s, old_gen, st, SIFT_GPU_S_FREE);
        }
        w = slot_word(old_gen, SIFT_GPU_S_FREE);
        let next_gen = if old_gen.wrapping_add(1) == 0 {
            1
        } else {
            old_gen.wrapping_add(1)
        };
        *gen_out = next_gen;
        if (*s)
            .word
            .compare_exchange(
                w,
                slot_word(next_gen, SIFT_GPU_S_CLAIMED),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return false;
        }
        let mut my_pid = 0i32;
        let mut my_procno = 0i32;
        sift_r3_gpu_my_proc(&mut my_pid, &mut my_procno);
        (*s).owner_pid = my_pid;
        (*s).owner_procno = my_procno;
        fence(Ordering::Release);
        (*s).owner_gen = next_gen;
        true
    }
}

/// Rust entrypoint for `sift_gpu_slot_claim`.
///
/// # Safety
/// `shm`, `gen_out`, `idx_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_slot_claim(
    shm: *mut CSiftGpuShm,
    gen_out: *mut u32,
    idx_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut waited = 0;
    while waited < SLOT_WAIT_MS {
        for i in 0..SIFT_GPU_SLOTS {
            // SAFETY: `i < SIFT_GPU_SLOTS` and `shm` is valid.
            let slot = unsafe { &raw mut (*shm).slot[i] };
            // SAFETY: `slot` and `gen_out` are valid.
            if unsafe { try_claim(slot, gen_out) } {
                // SAFETY: `idx_out` is valid.
                unsafe { *idx_out = i as i32 };
                return SiftStatus::Ok;
            }
        }
        // SAFETY: trampoline wraps `WaitLatch` + `ResetLatch` + `CHECK_FOR_INTERRUPTS`.
        let st = unsafe { sift_r3_gpu_wait_slice(WAIT_SLICE_MS, false, err) };
        if !st.is_ok() {
            return st;
        }
        waited += WAIT_SLICE_MS;
    }
    // SAFETY: `idx_out` is valid.
    unsafe { *idx_out = -1 };
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_gpu_slot_wait`.
///
/// # Safety
/// `shm`, `s`, `state_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_slot_wait(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    state_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    loop {
        // SAFETY: `s` is valid.
        let word = unsafe { slot_read(s) };
        let st = slot_state(word);
        if slot_word_gen(word) == gen_id
            && (st == SIFT_GPU_S_REQ_PAGE || st == SIFT_GPU_S_PAGE || st == SIFT_GPU_S_DONE)
        {
            fence(Ordering::Acquire);
            // SAFETY: `state_out` is valid.
            unsafe { *state_out = st };
            return SiftStatus::Ok;
        }
        // SAFETY: `shm` is a valid `SiftGpuShm`.
        let wstate = unsafe { (*shm).worker_state.load(Ordering::Relaxed) };
        // SAFETY: `shm` is valid.
        if wstate != SIFT_GPU_W_READY || !unsafe { sift_gpu_worker_fresh(shm) } {
            // SAFETY: `state_out` is valid.
            unsafe { *state_out = SIFT_GPU_S_FREE };
            return SiftStatus::Ok;
        }
        // SAFETY: trampoline wraps `WaitLatch` + `ResetLatch` + `CHECK_FOR_INTERRUPTS`.
        let wst = unsafe { sift_r3_gpu_wait_slice(WAIT_SLICE_MS, false, err) };
        if !wst.is_ok() {
            return wst;
        }
    }
}

/// Rust entrypoint for `sift_gpu_slot_page` / `sift_gpu_slot_req_page`.
///
/// # Safety
/// `s`, `ok_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_slot_handoff(
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    target_state: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: publishes state and wakes owner latch.
    unsafe {
        sift_gpu_slot_set(s, gen_id, target_state);
        sift_r3_gpu_set_latch((*s).owner_procno);
    }
    loop {
        // SAFETY: `s` is valid.
        if unsafe { slot_cancelled(s, gen_id) || owner_gone(s, gen_id) } {
            // SAFETY: marks cancelled and restores RUNNING.
            unsafe {
                (*s).cancelled.store(gen_id, Ordering::Relaxed);
                sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_RUNNING);
                *ok_out = false;
            }
            return SiftStatus::Ok;
        }
        // SAFETY: `s` is valid.
        if unsafe { slot_read(s) } == slot_word(gen_id, SIFT_GPU_S_RUNNING) {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = true };
            return SiftStatus::Ok;
        }
        // SAFETY: trampoline resets latch, waits slice, checks interrupts.
        let st = unsafe { sift_r3_gpu_wait_slice(WAIT_SLICE_MS, true, err) };
        if !st.is_ok() {
            return st;
        }
    }
}

#[inline]
const fn acc_rec_bytes(mode: u32, naggs: u32, rec_words: u32) -> u32 {
    if rec_words > 0 {
        rec_words * 8
    } else if mode == SIFT_VK_DENSE || mode == SIFT_VK_UNGROUPED {
        (1 + 3 * naggs) * 8
    } else {
        8
    }
}

struct StreamPart {
    kind: u32,
    total: u64,
    rec_idx: u64,
    rec_bytes: u32,
    carry: u32,
    spill: [u8; SIFT_VK_RETRY_WORDS * 8],
}

unsafe fn stream_part_feed(
    sp: &mut StreamPart,
    mut src: *const u8,
    mut len: u64,
    sink: GpuResSink,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rb = u64::from(sp.rec_bytes);
    if sp.carry > 0 {
        let take = len.min(rb - u64::from(sp.carry)) as usize;
        // SAFETY: `src` covers `take`, `sp.carry + take <= sp.rec_bytes <= sp.spill.len()`.
        unsafe {
            ptr::copy_nonoverlapping(src, sp.spill.as_mut_ptr().add(sp.carry as usize), take)
        };
        sp.carry += take as u32;
        // SAFETY: `src` advances by `take <= len`.
        src = unsafe { src.add(take) };
        len -= take as u64;
        if sp.carry == sp.rec_bytes {
            // SAFETY: trampoline wraps `sink` in `SIFT_HOST_TRY`.
            let st = unsafe {
                sift_r3_gpu_call_sink(
                    sink,
                    sp.kind,
                    sp.spill.as_ptr().cast(),
                    1,
                    sp.rec_idx,
                    arg,
                    err,
                )
            };
            if !st.is_ok() {
                return st;
            }
            sp.rec_idx += 1;
            sp.carry = 0;
        }
    }
    if len >= rb {
        let nrec = (len / rb) as u32;
        let nbytes = u64::from(nrec) * rb;
        // SAFETY: trampoline wraps `sink` in `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_r3_gpu_call_sink(sink, sp.kind, src.cast(), nrec, sp.rec_idx, arg, err) };
        if !st.is_ok() {
            return st;
        }
        sp.rec_idx += u64::from(nrec);
        // SAFETY: `nbytes <= len`.
        src = unsafe { src.add(nbytes as usize) };
        len -= nbytes;
    }
    if len > 0 {
        // SAFETY: `len < rb <= sp.spill.len()`.
        unsafe { ptr::copy_nonoverlapping(src, sp.spill.as_mut_ptr(), len as usize) };
        sp.carry = len as u32;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_gpu_slot_stream`.
///
/// # Safety
/// `shm`, `s`, `stage`, `res`, `ok_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_gpu_slot_stream(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    stage: *const u8,
    res: *mut CSiftVkResult,
    sink: Option<GpuResSink>,
    arg: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftGpuSlot` fields and copies `s->res` into `res`.
    let (acc_bytes, cand_bytes, retry_words, mode, naggs, rec_words) = unsafe {
        let slot = &*s;
        *res = slot.res;
        (*res).acc = ptr::null();
        (*res).cand = ptr::null();
        (*res).retry = ptr::null();
        (
            slot.acc_bytes,
            slot.cand_bytes,
            slot.res.retry_words,
            slot.job.mode,
            slot.job.naggs,
            slot.res.rec_words,
        )
    };
    let mut parts = [
        StreamPart {
            kind: SIFT_GPU_PART_ACC,
            total: acc_bytes,
            rec_idx: 0,
            rec_bytes: acc_rec_bytes(mode, naggs, rec_words),
            carry: 0,
            spill: [0u8; SIFT_VK_RETRY_WORDS * 8],
        },
        StreamPart {
            kind: SIFT_GPU_PART_CAND,
            total: cand_bytes,
            rec_idx: 0,
            rec_bytes: 16,
            carry: 0,
            spill: [0u8; SIFT_VK_RETRY_WORDS * 8],
        },
        StreamPart {
            kind: SIFT_GPU_PART_RETRY,
            total: u64::from(retry_words) * 8,
            rec_idx: 0,
            rec_bytes: (SIFT_VK_RETRY_WORDS * 8) as u32,
            carry: 0,
            spill: [0u8; SIFT_VK_RETRY_WORDS * 8],
        },
    ];
    for p in &mut parts {
        if p.rec_bytes == 0
            || (p.rec_bytes as usize) > p.spill.len()
            || !p.total.is_multiple_of(u64::from(p.rec_bytes))
        {
            p.rec_bytes = 1;
        }
    }
    let bytes = parts[0].total + parts[1].total + parts[2].total;
    let mut part_rem = parts[0].total;
    let mut pi = 0usize;
    let mut off = 0u64;

    while off < bytes {
        let n = (bytes - off).min(SIFT_GPU_STAGE_BYTES as u64);
        let mut pos = 0u64;
        while pos < n && pi < 3 {
            if part_rem == 0 {
                pi += 1;
                if pi < 3 {
                    part_rem = parts[pi].total;
                }
                continue;
            }
            let chunk = (n - pos).min(part_rem);
            if let Some(sink_fn) = sink {
                // SAFETY: `stage + pos` covers `chunk` bytes.
                let st = unsafe {
                    stream_part_feed(
                        &mut parts[pi],
                        stage.add(pos as usize),
                        chunk,
                        sink_fn,
                        arg,
                        err,
                    )
                };
                if !st.is_ok() {
                    return st;
                }
            }
            pos += chunk;
            part_rem -= chunk;
        }
        off += n;
        if off < bytes {
            // SAFETY: requests next result page from worker.
            if !unsafe { sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING) } {
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
            // SAFETY: wakes worker latch.
            unsafe { sift_r3_gpu_set_latch((*shm).worker_procno) };
            let mut wstate = 0u32;
            // SAFETY: waits for worker response page.
            let st = unsafe { sift_rs_gpu_slot_wait(shm, s, gen_id, &mut wstate, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: reads `s->status`.
            let slot_status = unsafe { (*s).status };
            if wstate == SIFT_GPU_S_FREE || !result_has_data(slot_status) {
                // SAFETY: `ok_out` is valid.
                unsafe { *ok_out = false };
                return SiftStatus::Ok;
            }
        }
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_gpu_result_feed`.
///
/// # Safety
/// `job`, `res` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gpu_result_feed(
    job: *const CSiftVkJob,
    res: *const CSiftVkResult,
    sink: GpuResSink,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `SiftVkJob` and `SiftVkResult` fields.
    unsafe {
        let job = &*job;
        let res = &*res;
        let acc_cnt = if !res.acc.is_null() && res.acc_words > 0 {
            let rb = acc_rec_bytes(job.mode, job.naggs, res.rec_words);
            ((u64::from(res.acc_words) * 8) / u64::from(rb)) as u32
        } else {
            0
        };
        let parts = [
            (SIFT_GPU_PART_ACC, res.acc.cast::<c_void>(), acc_cnt),
            (SIFT_GPU_PART_CAND, res.cand.cast::<c_void>(), res.ncand),
            (
                SIFT_GPU_PART_RETRY,
                res.retry.cast::<c_void>(),
                res.retry_words / (SIFT_VK_RETRY_WORDS as u32),
            ),
        ];
        for (kind, ptr_part, cnt) in parts {
            if !ptr_part.is_null() && cnt > 0 {
                let st = sift_r3_gpu_call_sink(sink, kind, ptr_part, cnt, 0, arg, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_gpu_slot_result`.
///
/// # Safety
/// `shm`, `s`, `stage`, `res`, `ok_out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_gpu_slot_result(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    stage: *const u8,
    cx: *mut HostMemCtx,
    res: *mut CSiftVkResult,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads slot metadata and allocates contiguous result buffer in `cx`.
    unsafe {
        let acc = (*s).acc_bytes;
        let cand = (*s).cand_bytes;
        let retry_words = (*s).res.retry_words;
        let bytes = acc + cand + u64::from(retry_words) * 8;
        let data = if bytes > 0 {
            let p = alloc_pg_bytes(cx, bytes as usize, 8, false, err).cast::<u8>();
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            p
        } else {
            ptr::null_mut()
        };
        *res = (*s).res;
        (*res).acc = if acc > 0 { data.cast() } else { ptr::null() };
        (*res).cand = if cand > 0 {
            data.add(acc as usize).cast()
        } else {
            ptr::null()
        };
        (*res).retry = if retry_words > 0 {
            data.add((acc + cand) as usize).cast()
        } else {
            ptr::null()
        };
        let mut off = 0u64;
        while off < bytes {
            let n = (bytes - off).min(SIFT_GPU_STAGE_BYTES as u64);
            ptr::copy_nonoverlapping(stage, data.add(off as usize), n as usize);
            off += n;
            if off < bytes {
                if !sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING) {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                sift_r3_gpu_set_latch((*shm).worker_procno);
                let mut wstate = 0u32;
                let st = sift_rs_gpu_slot_wait(shm, s, gen_id, &mut wstate, err);
                if !st.is_ok() {
                    return st;
                }
                if wstate == SIFT_GPU_S_FREE || !result_has_data((*s).status) {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
            }
        }
        *ok_out = true;
    }
    SiftStatus::Ok
}

/// Abandons a slot generation on backend error/cancel.
///
/// # Safety
/// `shm` and `s` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_slot_abandon(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    gen_id: u32,
) {
    // SAFETY: atomically records cancellation and frees or wakes worker.
    unsafe {
        let _ = (*s).cancelled.swap(gen_id, Ordering::SeqCst);
        let w = slot_read(s);
        let st = slot_state(w);
        if slot_word_gen(w) != gen_id {
            return;
        }
        if st == SIFT_GPU_S_CLAIMED
            || st == SIFT_GPU_S_DONE
            || (st == SIFT_GPU_S_SUBMITTED && !sift_gpu_worker_alive(shm))
        {
            let _ = sift_gpu_slot_move(s, gen_id, st, SIFT_GPU_S_FREE);
        } else {
            sift_r3_gpu_set_latch((*shm).worker_procno);
        }
    }
}
