use crate::common::alloc_pg_bytes;
use crate::consts::WAIT_SLICE_MS;
use crate::gpu::wire::{CSiftGpuShm, CSiftGpuSlot, CSiftVkJob, CSiftVkResult};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{Ordering, fence};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_gpu::{
    SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, SIFT_GPU_STALE_US, SIFT_VK_RETRY_WORDS, slot_word_gen,
};
const SLOT_WAIT_MS: i32 = 20;
pub use crate::consts::SIFT_GPU_W_READY;
pub const SIFT_GPU_S_FREE: u32 = 0;
const SIFT_GPU_S_CLAIMED: u32 = 1;
pub const SIFT_GPU_S_SUBMITTED: u32 = 2;
pub const SIFT_GPU_S_RUNNING: u32 = 3;
pub const SIFT_GPU_S_REQ_PAGE: u32 = 4;
pub const SIFT_GPU_S_PAGE: u32 = 5;
const SIFT_GPU_S_DONE: u32 = 6;
use crate::consts::SIFT_GPU_PART_ACC;
const SIFT_GPU_PART_CAND: u32 = 1;
const SIFT_GPU_PART_RETRY: u32 = 2;
use crate::consts::{SIFT_VK_DENSE, SIFT_VK_OK, SIFT_VK_PARTIAL, SIFT_VK_UNGROUPED};
type GpuResSink = unsafe extern "C" fn(u32, *const c_void, u32, u64, *mut c_void);
pub use crate::leaf::sift_r3_gpu_set_latch;
use crate::leaf::{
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
    unsafe { (*s).word.load(Ordering::Relaxed) }
}
#[inline]
fn slot_cancelled(s: &CSiftGpuSlot, gen_id: u32) -> bool {
    s.cancelled.load(Ordering::Relaxed) == gen_id
}
#[inline]
const fn result_has_data(status: u32) -> bool {
    status == SIFT_VK_OK || status == SIFT_VK_PARTIAL
}
pub unsafe fn sift_gpu_worker_alive(shm: *const CSiftGpuShm) -> bool {
    unsafe {
        let pid = (*shm).worker_pid.load(Ordering::Relaxed);
        pid != 0 && sift_r3_gpu_pid_alive(pid as i32)
    }
}
pub unsafe fn sift_gpu_worker_fresh(shm: *mut CSiftGpuShm) -> bool {
    unsafe {
        let hb = (*shm).heartbeat_us.load(Ordering::Relaxed);
        let now = sift_r3_gpu_now_us();
        now.wrapping_sub(hb) < SIFT_GPU_STALE_US || sift_gpu_worker_alive(shm)
    }
}
pub unsafe fn sift_gpu_slot_move(s: *mut CSiftGpuSlot, gen_id: u32, from: u32, to: u32) -> bool {
    let expected = slot_word(gen_id, from);
    let desired = slot_word(gen_id, to);
    unsafe {
        (*s).word
            .compare_exchange(expected, desired, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}
pub unsafe fn sift_gpu_slot_set(s: *mut CSiftGpuSlot, gen_id: u32, st: u32) {
    fence(Ordering::Release);
    unsafe { (*s).word.store(slot_word(gen_id, st), Ordering::Relaxed) };
}
pub unsafe fn sift_gpu_slot_finish(s: *mut CSiftGpuSlot, gen_id: u32, from: u32) {
    unsafe {
        let owner = (*s).owner_procno;
        if !sift_gpu_slot_move(s, gen_id, from, SIFT_GPU_S_DONE) {
            return;
        }
        sift_r3_gpu_set_latch(owner);
        if slot_cancelled(&*s, gen_id) {
            let _ = sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_DONE, SIFT_GPU_S_FREE);
        }
    }
}
unsafe fn owner_gone(s: *const CSiftGpuSlot, gen_id: u32) -> bool {
    unsafe {
        fence(Ordering::Acquire);
        if (*s).owner_gen != gen_id {
            return false;
        }
        fence(Ordering::Acquire);
        let pid = (*s).owner_pid;
        pid != 0 && sift_r3_gpu_pid_gone(pid)
    }
}
unsafe fn try_claim(s: *mut CSiftGpuSlot, gen_out: &mut u32) -> bool {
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
        let (mut my_pid, mut my_procno) = (0i32, 0i32);
        sift_r3_gpu_my_proc(&mut my_pid, &mut my_procno);
        (*s).owner_pid = my_pid;
        (*s).owner_procno = my_procno;
        fence(Ordering::Release);
        (*s).owner_gen = next_gen;
        true
    }
}
pub unsafe fn sift_rs_gpu_slot_claim(
    shm: *mut CSiftGpuShm,
    gen_out: &mut u32,
    idx_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut waited = 0;
        while waited < SLOT_WAIT_MS {
            for i in 0..SIFT_GPU_SLOTS {
                let slot = &raw mut (*shm).slot[i];
                if try_claim(slot, gen_out) {
                    *idx_out = i as i32;
                    return SiftStatus::Ok;
                }
            }
            crate::try_status!(sift_r3_gpu_wait_slice(WAIT_SLICE_MS, false, err));
            waited += WAIT_SLICE_MS;
        }
        *idx_out = -1;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_gpu_slot_wait(
    shm: *mut CSiftGpuShm,
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    state_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        loop {
            let word = slot_read(s);
            let st = slot_state(word);
            if slot_word_gen(word) == gen_id
                && (st == SIFT_GPU_S_REQ_PAGE || st == SIFT_GPU_S_PAGE || st == SIFT_GPU_S_DONE)
            {
                fence(Ordering::Acquire);
                *state_out = st;
                return SiftStatus::Ok;
            }
            let wstate = (*shm).worker_state.load(Ordering::Relaxed);
            if wstate != SIFT_GPU_W_READY || !sift_gpu_worker_fresh(shm) {
                *state_out = SIFT_GPU_S_FREE;
                return SiftStatus::Ok;
            }
            crate::try_status!(sift_r3_gpu_wait_slice(WAIT_SLICE_MS, false, err));
        }
    }
}
pub unsafe fn sift_rs_gpu_slot_handoff(
    s: *mut CSiftGpuSlot,
    gen_id: u32,
    target_state: u32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_gpu_slot_set(s, gen_id, target_state);
        sift_r3_gpu_set_latch((*s).owner_procno);
        loop {
            if slot_cancelled(&*s, gen_id) || owner_gone(s, gen_id) {
                (*s).cancelled.store(gen_id, Ordering::Relaxed);
                sift_gpu_slot_set(s, gen_id, SIFT_GPU_S_RUNNING);
                *ok_out = false;
                return SiftStatus::Ok;
            }
            if slot_read(s) == slot_word(gen_id, SIFT_GPU_S_RUNNING) {
                *ok_out = true;
                return SiftStatus::Ok;
            }
            crate::try_status!(sift_r3_gpu_wait_slice(WAIT_SLICE_MS, true, err));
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let rb = u64::from(sp.rec_bytes);
        if sp.carry > 0 {
            let take = len.min(rb - u64::from(sp.carry)) as usize;
            ptr::copy_nonoverlapping(src, sp.spill.as_mut_ptr().add(sp.carry as usize), take);
            sp.carry += take as u32;
            src = src.add(take);
            len -= take as u64;
            if sp.carry == sp.rec_bytes {
                crate::try_status!(sift_r3_gpu_call_sink(
                    sink,
                    sp.kind,
                    sp.spill.as_ptr().cast(),
                    1,
                    sp.rec_idx,
                    arg.cast(),
                    err,
                ));
                sp.rec_idx += 1;
                sp.carry = 0;
            }
        }
        if len >= rb {
            let nrec = (len / rb) as u32;
            let nbytes = u64::from(nrec) * rb;
            crate::try_status!(sift_r3_gpu_call_sink(
                sink,
                sp.kind,
                src.cast(),
                nrec,
                sp.rec_idx,
                arg.cast(),
                err
            ));
            sp.rec_idx += u64::from(nrec);
            src = src.add(nbytes as usize);
            len -= nbytes;
        }
        if len > 0 {
            ptr::copy_nonoverlapping(src, sp.spill.as_mut_ptr(), len as usize);
            sp.carry = len as u32;
        }
        SiftStatus::Ok
    }
}
#[derive(Debug)]
pub struct SiftRsGpuSlotStreamArgs<'a0, 'a1> {
    pub shm: *mut CSiftGpuShm,
    pub s: *mut CSiftGpuSlot,
    pub gen_id: u32,
    pub stage: *const u8,
    pub res: *mut CSiftVkResult,
    pub sink: Option<GpuResSink>,
    pub arg: *mut c_void,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_gpu_slot_stream(
    SiftRsGpuSlotStreamArgs {
        shm,
        s,
        gen_id,
        stage,
        res,
        sink,
        arg,
        ok_out,
        err,
    }: SiftRsGpuSlotStreamArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (acc_bytes, cand_bytes, retry_words, mode, naggs, rec_words) = {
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
        let (mut pi, mut off) = (0usize, 0u64);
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
                    crate::try_status!(stream_part_feed(
                        &mut parts[pi],
                        stage.add(pos as usize),
                        chunk,
                        sink_fn,
                        arg,
                        err,
                    ));
                }
                pos += chunk;
                part_rem -= chunk;
            }
            off += n;
            if off < bytes {
                if !sift_gpu_slot_move(s, gen_id, SIFT_GPU_S_PAGE, SIFT_GPU_S_RUNNING) {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
                sift_r3_gpu_set_latch((*shm).worker_procno);
                let mut wstate = 0u32;
                crate::try_status!(sift_rs_gpu_slot_wait(shm, s, gen_id, &mut wstate, err));
                let slot_status = (*s).status;
                if wstate == SIFT_GPU_S_FREE || !result_has_data(slot_status) {
                    *ok_out = false;
                    return SiftStatus::Ok;
                }
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_gpu_result_feed(
    job: *const CSiftVkJob,
    res: *const CSiftVkResult,
    sink: GpuResSink,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (job, res) = (&*job, &*res);
        let acc_cnt = if !res.acc.is_null() && res.acc_words > 0 {
            let rb = acc_rec_bytes(job.mode, job.naggs, res.rec_words);
            ((u64::from(res.acc_words) * 8) / u64::from(rb)) as u32
        } else {
            0
        };
        let parts: [(u32, *const u8, u32); 3] = [
            (SIFT_GPU_PART_ACC, res.acc.cast(), acc_cnt),
            (SIFT_GPU_PART_CAND, res.cand.cast(), res.ncand),
            (
                SIFT_GPU_PART_RETRY,
                res.retry.cast(),
                res.retry_words / (SIFT_VK_RETRY_WORDS as u32),
            ),
        ];
        for (kind, ptr_part, cnt) in parts {
            if !ptr_part.is_null() && cnt > 0 {
                crate::try_status!(sift_r3_gpu_call_sink(
                    sink,
                    kind,
                    ptr_part.cast(),
                    cnt,
                    0,
                    arg.cast(),
                    err
                ));
            }
        }
    }
    SiftStatus::Ok
}
#[derive(Debug)]
pub struct SiftRsGpuSlotResultArgs<'a0, 'a1> {
    pub shm: *mut CSiftGpuShm,
    pub s: *mut CSiftGpuSlot,
    pub gen_id: u32,
    pub stage: *const u8,
    pub cx: *mut HostMemCtx,
    pub res: *mut CSiftVkResult,
    pub ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_gpu_slot_result(
    SiftRsGpuSlotResultArgs {
        shm,
        s,
        gen_id,
        stage,
        cx,
        res,
        ok_out,
        err,
    }: SiftRsGpuSlotResultArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (acc, cand, retry_words) = ((*s).acc_bytes, (*s).cand_bytes, (*s).res.retry_words);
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
                crate::try_status!(sift_rs_gpu_slot_wait(shm, s, gen_id, &mut wstate, err));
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
pub unsafe fn sift_gpu_slot_abandon(shm: *mut CSiftGpuShm, s: *mut CSiftGpuSlot, gen_id: u32) {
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
