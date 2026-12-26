//! Vulkan batch submission, fence waits, buffer management, and scan loop (`agg/vk/run.c`).

use core::ffi::c_void;
use core::ptr;

#[allow(unused_imports)]
use crate::agg::exec::gpu::vk::abi::*;
use crate::agg::exec::gpu::vk::cache::{tab_store, tab_verify};
use crate::agg::exec::gpu::vk::job::{
    Batch, BuildStatus, CancelFn, Plan, batch_build, batch_check, slot_abandon,
};
use crate::agg::exec::gpu::vk::mem::{
    account_job_host, buf_free, buf_new, fail, host_alloc_fits, now_ms, sigs_block, sigs_restore,
    write_cstr,
};
use crate::agg::exec::gpu::vk::pipe::{bind_buffers, ensure_res, ensure_work};

pub(crate) const JOB_BUF_MIN: u64 = 1 << 20;
pub(crate) const FINISH_COMPACT: u32 = 0;
pub(crate) const FINISH_COUNT: u32 = 1;
pub(crate) const FINISH_DENSE_COUNT: u32 = 2;
pub(crate) const CS: u32 = VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT;
pub(crate) const TR: u32 = VK_PIPELINE_STAGE_TRANSFER_BIT;
pub(crate) const SRW: u32 = VK_ACCESS_SHADER_READ_BIT | VK_ACCESS_SHADER_WRITE_BIT;

// ---- Submission & wait (`agg/vk/run.c`) ----

pub fn wait_slot(vk: &mut SiftVk, slot_idx: usize, cancelled: CancelFn) -> bool {
    if !vk.slot[slot_idx].busy {
        return true;
    }
    let (Some(wait_f), Some(reset_f)) = (vk.fns.wait_fences, vk.fns.reset_fences) else {
        return false;
    };
    let fence = vk.slot[slot_idx].fence;
    let t0 = now_ms();
    loop {
        // SAFETY: valid device and fence handle.
        let r = unsafe { wait_f(vk.dev, 1, &fence, VK_TRUE, WAIT_SLICE_NS) };
        if r == VK_SUCCESS {
            break;
        }
        if r == VK_TIMEOUT {
            // SAFETY: invokes caller-provided cancellation callback.
            if cancelled.is_some_and(|f| unsafe { f() }) {
                vk.cancel = true;
                return false;
            }
            if now_ms() - t0 > WAIT_TOTAL_MS {
                write_cstr(
                    &mut vk.err,
                    &format!("a submission did not finish in {} ms", WAIT_TOTAL_MS as i32),
                );
                vk.usable = false;
                return false;
            }
            continue;
        }
        vk.slot[slot_idx].busy = false;
        vk.inflight = vk.slot[0].busy || vk.slot[1].busy;
        return fail(vk, "vkWaitForFences", r);
    }
    // SAFETY: resets signaled fence.
    unsafe { reset_f(vk.dev, 1, &fence) };
    vk.slot[slot_idx].busy = false;
    vk.inflight = vk.slot[0].busy || vk.slot[1].busy;
    true
}

pub fn settle_all(vk: &mut SiftVk) -> bool {
    let mut ok = true;
    for k in 0..NSLOT {
        ok = wait_slot(vk, k, None) && ok;
    }
    ok
}

pub(crate) fn barrier(vk: &SiftVk, cb: VkHandle, src: u32, sa: u32, dst: u32, da: u32) {
    let mb = VkMemoryBarrier {
        s_type: VK_STYPE_MEMORY_BARRIER,
        p_next: ptr::null(),
        src_access_mask: sa,
        dst_access_mask: da,
    };
    if let Some(f) = vk.fns.cmd_barrier {
        // SAFETY: valid command buffer and memory barrier.
        unsafe { f(cb, src, dst, 0, 1, &mb, 0, ptr::null(), 0, ptr::null()) };
    }
}

pub(crate) fn dispatch(vk: &SiftVk, cb: VkHandle, pipe: VkHandle, x: u32, pc: &[u32; 4]) {
    if let (Some(bind), Some(push), Some(disp)) = (
        vk.fns.cmd_bind_pipe,
        vk.fns.cmd_push_const,
        vk.fns.cmd_dispatch,
    ) {
        // SAFETY: valid command buffer, pipeline, and push constants.
        unsafe {
            bind(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
            push(
                cb,
                vk.pl,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                16,
                pc.as_ptr().cast::<c_void>(),
            );
            disp(cb, x, 1, 1);
        }
    }
}

pub(crate) fn submit(vk: &mut SiftVk, slot_idx: usize, split: bool) -> bool {
    let wait = CS | TR;
    let tcb = vk.slot[slot_idx].tcb;
    let ccb = vk.slot[slot_idx].ccb;
    let sem = vk.slot[slot_idx].sem;
    let fence = vk.slot[slot_idx].fence;
    let ts = VkSubmitInfo {
        s_type: VK_STYPE_SUBMIT_INFO,
        p_next: ptr::null(),
        wait_semaphore_count: 0,
        p_wait_semaphores: ptr::null(),
        p_wait_dst_stage_mask: ptr::null(),
        command_buffer_count: 1,
        p_command_buffers: &tcb,
        signal_semaphore_count: 1,
        p_signal_semaphores: &sem,
    };
    let cs = VkSubmitInfo {
        s_type: VK_STYPE_SUBMIT_INFO,
        p_next: ptr::null(),
        wait_semaphore_count: u32::from(split),
        p_wait_semaphores: if split { &sem } else { ptr::null() },
        p_wait_dst_stage_mask: if split { &wait } else { ptr::null() },
        command_buffer_count: 1,
        p_command_buffers: &ccb,
        signal_semaphore_count: 0,
        p_signal_semaphores: ptr::null(),
    };
    let Some(qsub) = vk.fns.queue_submit else {
        return false;
    };
    let old = sigs_block();
    // SAFETY: valid queues, submit infos, and fence.
    let r = unsafe {
        let mut r = if split {
            qsub(vk.tq, 1, &ts, VK_NULL)
        } else {
            VK_SUCCESS
        };
        if r == VK_SUCCESS {
            r = qsub(vk.cq, 1, &cs, fence);
            if r != VK_SUCCESS && split {
                if let Some(wi) = vk.fns.dev_wait_idle {
                    wi(vk.dev);
                }
                vk.lost = true;
            }
        }
        r
    };
    sigs_restore(&old);
    if r != VK_SUCCESS {
        return fail(vk, "vkQueueSubmit", r);
    }
    vk.slot[slot_idx].busy = true;
    vk.inflight = true;
    true
}

pub(crate) fn one_shot_begin_info() -> VkCommandBufferBeginInfo {
    VkCommandBufferBeginInfo {
        s_type: VK_STYPE_COMMAND_BUFFER_BEGIN_INFO,
        p_next: ptr::null(),
        flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        p_inheritance_info: ptr::null(),
    }
}

pub(crate) fn one_shot_submit_info(ccb: &VkHandle) -> VkSubmitInfo {
    VkSubmitInfo {
        s_type: VK_STYPE_SUBMIT_INFO,
        p_next: ptr::null(),
        wait_semaphore_count: 0,
        p_wait_semaphores: ptr::null(),
        p_wait_dst_stage_mask: ptr::null(),
        command_buffer_count: 1,
        p_command_buffers: ccb,
        signal_semaphore_count: 0,
        p_signal_semaphores: ptr::null(),
    }
}

pub(crate) fn submit_one_shot(
    vk: &mut SiftVk,
    cancelled: CancelFn,
    record: impl FnOnce(&SiftVk, VkHandle),
) -> bool {
    let ccb = vk.slot[0].ccb;
    let fence = vk.slot[0].fence;
    let bi = one_shot_begin_info();
    let si = one_shot_submit_info(&ccb);
    let (Some(reset_cb), Some(begin_cb), Some(end_cb), Some(qsub)) = (
        vk.fns.reset_cb,
        vk.fns.begin_cb,
        vk.fns.end_cb,
        vk.fns.queue_submit,
    ) else {
        return false;
    };
    // SAFETY: valid Vulkan command buffer and queue submission.
    unsafe {
        let r = reset_cb(ccb, 0);
        if r != VK_SUCCESS {
            return fail(vk, "vkResetCommandBuffer", r);
        }
        let r = begin_cb(ccb, &bi);
        if r != VK_SUCCESS {
            return fail(vk, "vkBeginCommandBuffer", r);
        }
        record(vk, ccb);
        let r = end_cb(ccb);
        if r != VK_SUCCESS {
            return fail(vk, "vkEndCommandBuffer", r);
        }
        let old = sigs_block();
        let r = qsub(vk.cq, 1, &si, fence);
        sigs_restore(&old);
        if r != VK_SUCCESS {
            return fail(vk, "vkQueueSubmit", r);
        }
    }
    vk.slot[0].busy = true;
    vk.inflight = true;
    wait_slot(vk, 0, cancelled)
}

pub fn copy_buffer(
    vk: &mut SiftVk,
    src: &Buf,
    dst: &Buf,
    regions: &[VkBufferCopy],
    cancelled: CancelFn,
) -> bool {
    if vk.fns.cmd_copy_buf.is_none() {
        return false;
    }
    submit_one_shot(vk, cancelled, |vk, ccb| {
        if let Some(copy_cb) = vk.fns.cmd_copy_buf {
            // SAFETY: valid command buffer and buffers.
            unsafe {
                barrier(
                    vk,
                    ccb,
                    CS | TR,
                    SRW | VK_ACCESS_TRANSFER_WRITE_BIT,
                    TR,
                    VK_ACCESS_TRANSFER_READ_BIT,
                );
                copy_cb(ccb, src.b, dst.b, regions.len() as u32, regions.as_ptr());
            }
        }
    })
}

fn ensure_buf(vk: &mut SiftVk, cur: &mut Buf, bytes: u64, usage: u32, kind: i32) -> bool {
    if !cur.b.is_null() && bytes <= cur.size {
        return true;
    }
    buf_free(vk, cur);
    vk.unbound = true;
    buf_new(vk, cur, bytes.max(JOB_BUF_MIN), usage, kind)
}

pub(crate) fn ensure_buffers(vk: &mut SiftVk, p: &Plan) -> bool {
    let u = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
        | VK_BUFFER_USAGE_TRANSFER_SRC_BIT
        | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    let hout_sz = p.out_bytes.min(HOUT_CHUNK);
    let mut ht = core::mem::take(&mut vk.ht);
    let mut out = core::mem::take(&mut vk.out);
    let mut hout = core::mem::take(&mut vk.hout);
    let ok = ensure_buf(vk, &mut ht, p.ht_bytes, u, K_DEVICE)
        && ensure_buf(vk, &mut out, p.out_bytes, u, K_DEVICE)
        && ensure_buf(
            vk,
            &mut hout,
            hout_sz,
            VK_BUFFER_USAGE_TRANSFER_DST_BIT,
            K_READBACK,
        );
    vk.ht = ht;
    vk.out = out;
    vk.hout = hout;
    if !ok
        || !ensure_res(
            vk,
            u64::from(SIFT_VK_RES_ACC_OFF) + u64::from(p.acc_words) + u64::from(p.retry_words),
        )
    {
        return false;
    }
    if vk.unbound {
        bind_buffers(vk);
    }
    !vk.unbound
}

pub fn trim_job_buffers(vk: &mut SiftVk) {
    let u = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT
        | VK_BUFFER_USAGE_TRANSFER_SRC_BIT
        | VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    if vk.inflight || vk.released || vk.trimmed {
        return;
    }
    let mut ht = core::mem::take(&mut vk.ht);
    let mut out = core::mem::take(&mut vk.out);
    if ht.size > HT_RETAIN_MAX {
        buf_free(vk, &mut ht);
    }
    if out.size > OUT_RETAIN_MAX {
        buf_free(vk, &mut out);
    }
    let ok = ensure_buf(vk, &mut ht, 0, u, K_DEVICE) && ensure_buf(vk, &mut out, 0, u, K_DEVICE);
    vk.ht = ht;
    vk.out = out;
    if ok && vk.unbound {
        bind_buffers(vk);
    }
}

pub(crate) struct RunCtx<'a> {
    pub(crate) vk: &'a mut SiftVk,
    pub(crate) job: &'a SiftVkJob,
    pub(crate) plan: Plan,
    pub(crate) cancelled: CancelFn,
    pub(crate) res: &'a mut SiftVkResult,
    pub(crate) last_slot: usize,
    pub(crate) bt: [Batch; NSLOT],
}

fn write_init(rc: &mut RunCtx<'_>) {
    let total = SIFT_VK_RES_ACC_OFF as usize + rc.plan.acc_words as usize;
    // SAFETY: `rinit.map` holds at least `total` i64s.
    let w = unsafe { core::slice::from_raw_parts_mut(rc.vk.rinit.map.cast::<i64>(), total) };
    w.fill(0);
    w[SIFT_VK_RES_ERR] = i64::MAX;
    if rc.job.mode != SIFT_VK_UNGROUPED && rc.job.mode != SIFT_VK_DENSE {
        return;
    }
    let ng = if rc.job.mode == SIFT_VK_DENSE {
        rc.plan.groups as usize
    } else {
        1
    };
    let stride = 1 + 3 * rc.job.naggs as usize;
    for g in 0..ng {
        let base = SIFT_VK_RES_ACC_OFF as usize + g * stride;
        for i in 0..rc.job.naggs as usize {
            let k = rc.job.agg[i].kind;
            w[base + 1 + 3 * i] = match k {
                SIFT_VK_AK_MIN | SIFT_VK_AK_MIN_F => i64::MAX,
                SIFT_VK_AK_MAX | SIFT_VK_AK_MAX_F => i64::MIN,
                _ => 0,
            };
        }
    }
}

fn finish_hash(rc: &RunCtx<'_>, cb: VkHandle) {
    let mode = match rc.job.finish {
        SIFT_VK_FIN_GROUPS => FINISH_COMPACT,
        SIFT_VK_FIN_COUNT => FINISH_COUNT,
        _ => FINISH_DENSE_COUNT,
    };
    let pc = [mode, rc.job.nkeys - 1, 0, 0];
    if rc.job.finish == SIFT_VK_FIN_DENSE_COUNT {
        if let Some(fill) = rc.vk.fns.cmd_fill_buf {
            // SAFETY: clears dense count buffer.
            unsafe { fill(cb, rc.vk.out.b, 0, u64::from(rc.plan.groups) * 8, 0) };
        }
        barrier(rc.vk, cb, TR, VK_ACCESS_TRANSFER_WRITE_BIT, CS, SRW);
    }
    let wgs = ((rc.plan.ht_mask + 256) / 256).min(1024);
    dispatch(rc.vk, cb, rc.vk.pipe[PL_COMPACT], wgs, &pc);
    barrier(rc.vk, cb, CS, SRW, TR, VK_ACCESS_TRANSFER_READ_BIT);
}

fn record_batch(rc: &mut RunCtx<'_>, slot_idx: usize, first: bool, last: bool) -> bool {
    let b = rc.bt[slot_idx];
    let tcb = rc.vk.slot[slot_idx].tcb;
    let cb = rc.vk.slot[slot_idx].ccb;
    let ds = rc.vk.slot[slot_idx].ds;
    let qp = rc.vk.slot[slot_idx].qp;
    let stamps = rc.vk.slot[slot_idx].stamps;
    let up = rc.vk.slot[slot_idx].up;
    let stage_b = rc.vk.slot[slot_idx].stage.b;
    let work_b = rc.vk.slot[slot_idx].work.b;
    let ctl_b = rc.vk.slot[slot_idx].ctl.b;
    let rstat_b = rc.vk.slot[slot_idx].rstat.b;

    let bi = VkCommandBufferBeginInfo {
        s_type: VK_STYPE_COMMAND_BUFFER_BEGIN_INFO,
        p_next: ptr::null(),
        flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        p_inheritance_info: ptr::null(),
    };
    let scr_u64 = ((UP_CAP + UNW_CAP) / 8) as u32;
    let scr_stride = (SIFT_VK_DEC_SCR_BYTES / 8) as u32;
    let ndec = b.njobs.min(DEC_WGS);
    let pc_dec = [b.njobs, scr_u64, scr_stride, 0];
    let pc_agg = [u32::from(rc.plan.retry_words != 0), b.g0, 0, 0];
    let nagg = b.ng.min(AGG_WGS_MAX);

    let (Some(reset_cb), Some(begin_cb), Some(copy_cb), Some(fill_cb), Some(end_cb), Some(bind_ds)) = (
        rc.vk.fns.reset_cb,
        rc.vk.fns.begin_cb,
        rc.vk.fns.cmd_copy_buf,
        rc.vk.fns.cmd_fill_buf,
        rc.vk.fns.end_cb,
        rc.vk.fns.cmd_bind_ds,
    ) else {
        return false;
    };

    // SAFETY: valid Vulkan command buffers and buffer handles.
    unsafe {
        if rc.vk.split_queues {
            let r = reset_cb(tcb, 0);
            if r != VK_SUCCESS {
                return fail(rc.vk, "vkResetCommandBuffer", r);
            }
            let r = begin_cb(tcb, &bi);
            if r != VK_SUCCESS {
                return fail(rc.vk, "vkBeginCommandBuffer", r);
            }
            if up != 0 {
                let cp = VkBufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: (up + 7) & !7u64,
                };
                copy_cb(tcb, stage_b, work_b, 1, &cp);
            }
            let r = end_cb(tcb);
            if r != VK_SUCCESS {
                return fail(rc.vk, "vkEndCommandBuffer", r);
            }
        }
        let r = reset_cb(cb, 0);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkResetCommandBuffer", r);
        }
        let r = begin_cb(cb, &bi);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkBeginCommandBuffer", r);
        }
        if stamps && let Some(rq) = rc.vk.fns.cmd_reset_qp {
            rq(cb, qp, 0, 4);
        }
        if !rc.vk.split_queues && up != 0 {
            let cp = VkBufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: (up + 7) & !7u64,
            };
            copy_cb(cb, stage_b, work_b, 1, &cp);
        }
        if first {
            let n = (u64::from(SIFT_VK_RES_ACC_OFF) + u64::from(rc.plan.acc_words)) * 8;
            let cp = VkBufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: n,
            };
            copy_cb(cb, rc.vk.rinit.b, rc.vk.res.b, 1, &cp);
            if rc.job.mode == SIFT_VK_HASH {
                fill_cb(cb, rc.vk.ht.b, 0, rc.plan.ht_bytes, 0);
            }
            if rc.plan.retry_words != 0 {
                fill_cb(
                    cb,
                    rc.vk.res.b,
                    u64::from(SIFT_VK_RES_ACC_OFF) * 8,
                    u64::from(rc.plan.retry_words) * 8,
                    0,
                );
            }
            barrier(
                rc.vk,
                cb,
                TR,
                VK_ACCESS_TRANSFER_WRITE_BIT,
                TR,
                VK_ACCESS_TRANSFER_WRITE_BIT,
            );
        } else {
            barrier(
                rc.vk,
                cb,
                CS | TR,
                SRW | VK_ACCESS_TRANSFER_READ_BIT,
                TR,
                VK_ACCESS_TRANSFER_WRITE_BIT,
            );
        }
        if b.njobs != 0 {
            fill_cb(
                cb,
                rc.vk.res.b,
                u64::from(SIFT_VK_RES_DEC_OFF) * 8,
                u64::from(b.njobs) * 8,
                0,
            );
        }
        if b.tab_bytes != 0 {
            let cp = VkBufferCopy {
                src_offset: b.tab_src,
                dst_offset: b.tab_dst,
                size: b.tab_bytes,
            };
            copy_cb(cb, b.tab_buf, ctl_b, 1, &cp);
        }
        barrier(rc.vk, cb, TR, VK_ACCESS_TRANSFER_WRITE_BIT, CS, SRW);
        if stamps && let Some(wt) = rc.vk.fns.cmd_write_ts {
            wt(cb, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, qp, 0);
        }
        bind_ds(
            cb,
            VK_PIPELINE_BIND_POINT_COMPUTE,
            rc.vk.pl,
            0,
            1,
            &ds,
            0,
            ptr::null(),
        );
        if b.njobs != 0 {
            dispatch(rc.vk, cb, rc.vk.pipe[PL_LZ4], b.njobs, &pc_dec);
            barrier(rc.vk, cb, CS, SRW, CS, SRW);
            dispatch(rc.vk, cb, rc.vk.pipe[PL_DECODE], ndec, &pc_dec);
            barrier(rc.vk, cb, CS, SRW, CS, SRW);
        }
        if stamps && let Some(wt) = rc.vk.fns.cmd_write_ts {
            wt(cb, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, qp, 1);
        }
        dispatch(rc.vk, cb, rc.plan.kern, nagg, &pc_agg);
        if stamps && let Some(wt) = rc.vk.fns.cmd_write_ts {
            wt(cb, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, qp, 2);
        }
        barrier(
            rc.vk,
            cb,
            CS,
            SRW,
            CS | TR,
            SRW | VK_ACCESS_TRANSFER_READ_BIT,
        );
        if b.njobs != 0 {
            let cp = VkBufferCopy {
                src_offset: u64::from(SIFT_VK_RES_DEC_OFF) * 8,
                dst_offset: 0,
                size: u64::from(b.njobs) * 8,
            };
            copy_cb(cb, rc.vk.res.b, rstat_b, 1, &cp);
        }
        if last {
            rc.last_slot = slot_idx;
            if rc.job.mode == SIFT_VK_HASH && rc.job.finish != SIFT_VK_FIN_TOPK {
                finish_hash(rc, cb);
            } else if rc.job.mode == SIFT_VK_HASH {
                barrier(rc.vk, cb, CS, SRW, TR, VK_ACCESS_TRANSFER_READ_BIT);
            }
            let cp0 = VkBufferCopy {
                src_offset: 0,
                dst_offset: 0,
                size: 64,
            };
            copy_cb(cb, rc.vk.res.b, rc.vk.rhost.b, 1, &cp0);
            if rc.plan.acc_words != 0 {
                let cp1 = VkBufferCopy {
                    src_offset: u64::from(SIFT_VK_RES_ACC_OFF) * 8,
                    dst_offset: 64,
                    size: u64::from(rc.plan.acc_words) * 8,
                };
                copy_cb(cb, rc.vk.res.b, rc.vk.rhost.b, 1, &cp1);
            }
        }
        if stamps && let Some(wt) = rc.vk.fns.cmd_write_ts {
            wt(cb, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, qp, 3);
        }
        let r = end_cb(cb);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkEndCommandBuffer", r);
        }
    }
    let split = rc.vk.split_queues;
    submit(rc.vk, slot_idx, split)
}

fn finish_batch(rc: &mut RunCtx<'_>, slot_idx: usize) -> bool {
    let b = rc.bt[slot_idx];
    rc.vk.done_batch = b.id;
    rc.res.chunks_resident += b.chunks_resident;
    rc.res.chunks_uploaded += b.chunks_uploaded;
    rc.res.bytes_uploaded += b.bytes_uploaded;
    rc.res.bytes_lz4 += b.bytes_lz4;
    rc.res.batches += 1;
    rc.res.times.stage_ms += b.stage_ms;
    if rc.vk.slot[slot_idx].stamps
        && let Some(get_qp) = rc.vk.fns.get_qp_res
    {
        let mut ts = [0u64; 4];
        // SAFETY: reads 4 u64 timestamps from query pool.
        let r = unsafe {
            get_qp(
                rc.vk.dev,
                rc.vk.slot[slot_idx].qp,
                0,
                4,
                core::mem::size_of_val(&ts),
                ts.as_mut_ptr().cast::<c_void>(),
                8,
                VK_QUERY_RESULT_64_BIT,
            )
        };
        if r == VK_SUCCESS {
            let per = f64::from(rc.vk.props.timestamp_period()) / 1e6;
            rc.res.times.decode_ms += (ts[1].wrapping_sub(ts[0]) as f64) * per;
            rc.res.times.kernel_ms += (ts[2].wrapping_sub(ts[1]) as f64) * per;
        }
    }
    batch_check(rc.vk, &b)
}

pub(crate) unsafe fn publish_tab(rc: &mut RunCtx<'_>) -> u32 {
    if let Some(tidx) = rc.plan.tab
        && rc.vk.verify_tabs
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        && !unsafe { tab_verify(rc.vk, rc.job, tidx) }
    {
        return SIFT_VK_FAIL;
    }
    if !rc.plan.tab_host.is_empty()
        && rc.vk.evict_gen == rc.plan.gen0
        && !tab_store(rc.vk, rc.job, &rc.plan.tab_host, rc.plan.gen0)
        && (rc.vk.lost || !rc.vk.usable)
    {
        return if rc.vk.lost {
            SIFT_VK_LOST
        } else {
            SIFT_VK_TIMEOUT
        };
    }
    SIFT_VK_OK
}

pub(crate) unsafe fn run_scan(rc: &mut RunCtx<'_>, g0: u32, g1: u32) -> u32 {
    if !ensure_buffers(rc.vk, &rc.plan) {
        return SIFT_VK_FAIL;
    }
    let drain_slot = |rc: &mut RunCtx<'_>, slot: usize| -> Result<(), u32> {
        if !rc.vk.slot[slot].busy {
            return Ok(());
        }
        if !wait_slot(rc.vk, slot, rc.cancelled) {
            return Err(if rc.vk.lost {
                SIFT_VK_LOST
            } else {
                SIFT_VK_TIMEOUT
            });
        }
        if !finish_batch(rc, slot) {
            return Err(SIFT_VK_DECODE);
        }
        Ok(())
    };
    write_init(rc);
    let mut k = 0usize;
    let mut g = g0;
    let mut first = true;
    while g < g1 {
        if let Err(code) = drain_slot(rc, k) {
            return code;
        }
        if !ensure_work(rc.vk, k) {
            return SIFT_VK_FAIL;
        }
        rc.vk.batch += 1;
        // SAFETY: `rc.job` is valid for `[g, g1)`.
        let mut bs = unsafe { batch_build(rc.vk, k, rc.job, &mut rc.plan, g, g1, &mut rc.bt[k]) };
        if bs == BuildStatus::NoRoom && rc.vk.slot[k ^ 1].busy {
            if let Err(code) = drain_slot(rc, k ^ 1) {
                return code;
            }
            // SAFETY: retries batch build after freeing other slot's pins.
            bs = unsafe { batch_build(rc.vk, k, rc.job, &mut rc.plan, g, g1, &mut rc.bt[k]) };
        }
        if bs != BuildStatus::Ok {
            return if bs == BuildStatus::NeedBytes {
                SIFT_VK_NEED_BYTES
            } else {
                SIFT_VK_FAIL
            };
        }
        let last = rc.bt[k].g0 + rc.bt[k].ng >= g1;
        if !record_batch(rc, k, first, last) {
            slot_abandon(rc.vk, k);
            return if rc.vk.lost {
                SIFT_VK_LOST
            } else {
                SIFT_VK_FAIL
            };
        }
        first = false;
        g += rc.bt[k].ng;
        k ^= 1;
    }
    for _ in 0..NSLOT {
        if let Err(code) = drain_slot(rc, k) {
            return code;
        }
        k ^= 1;
    }
    SIFT_VK_OK
}

fn read_out(rc: &mut RunCtx<'_>, from: u64, bytes: u64) -> bool {
    let cp = VkBufferCopy {
        src_offset: from,
        dst_offset: 0,
        size: bytes,
    };
    let out = rc.vk.out;
    let hout = rc.vk.hout;
    copy_buffer(rc.vk, &out, &hout, &[cp], rc.cancelled)
}

pub(crate) fn read_result(rc: &mut RunCtx<'_>, bytes: u64) -> *const c_void {
    if bytes <= rc.vk.hout.size {
        return if read_out(rc, 0, bytes) {
            rc.vk.hout.map
        } else {
            ptr::null()
        };
    }
    if (rc.vk.rbuf.len() as u64) < bytes {
        let prev = rc.vk.rbuf.len() as u64;
        if !host_alloc_fits(rc.vk, Some(rc.job), bytes, prev) {
            write_cstr(
                &mut rc.vk.err,
                "the device result exceeds the host memory budget",
            );
            return ptr::null();
        }
        rc.vk.rbuf.resize(bytes as usize, 0);
        account_job_host(rc.vk, (bytes as i64) - (prev as i64));
    }
    let mut off = 0u64;
    while off < bytes {
        let n = (bytes - off).min(rc.vk.hout.size);
        if !read_out(rc, off, n) {
            return ptr::null();
        }
        // SAFETY: `hout.map` holds `n` readable bytes; `rbuf` holds `bytes` bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                rc.vk.hout.map.cast::<u8>(),
                rc.vk.rbuf.as_mut_ptr().add(off as usize),
                n as usize,
            );
        }
        off += n;
    }
    rc.vk.rbuf.as_ptr().cast::<c_void>()
}
