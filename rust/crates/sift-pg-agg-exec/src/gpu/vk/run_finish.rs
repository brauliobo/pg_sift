//! Vulkan hash/top-K/top-N finish passes and `sift_vk_run` entrypoint (`agg/vk/run.c`).

use core::cmp::Ordering;
use core::ptr;

#[allow(unused_imports)]
use crate::gpu::vk::abi::*;
use crate::gpu::vk::cache::{job_release, job_resident, reap_tabs, revive};
use crate::gpu::vk::job::{Batch, CancelFn, Plan, plan_free, plan_job, slot_abandon};
use crate::gpu::vk::mem::{
    account_job_host, fail, host_alloc_fits, now_ms, sift_vk_sums_finite, write_cstr,
};
use crate::gpu::vk::run::{
    CS, FINISH_COMPACT, RunCtx, SRW, TR, barrier, copy_buffer, dispatch, ensure_buffers,
    publish_tab, read_result, run_scan, settle_all, submit, trim_job_buffers, wait_slot,
};

const J_TK_NCOMP: usize = 90;
const J_TK_COMP: usize = 91;
const J_TK_K: usize = 93;
const J_TK_COVER: usize = 94;
const TK_STATE_WORD: u64 = 8;
const TK_BINS: u64 = 256;

#[repr(C)]
#[derive(Copy, Clone)]
struct GpuCandidate {
    key: i64,
    tag: u64,
}

#[inline]
const fn cand_null(c: &GpuCandidate) -> bool {
    ((c.tag >> 62) & 1) != 0
}

fn cand_cmp(a: &GpuCandidate, b: &GpuCandidate, desc: bool, nulls_first: bool) -> Ordering {
    let (an, bn) = (cand_null(a), cand_null(b));
    if an != bn {
        return if an == nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if !an && a.key != b.key {
        return if (a.key > b.key) == desc {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    a.tag.cmp(&b.tag)
}

fn run_slot_pass(
    rc: &mut RunCtx<'_>,
    record: impl FnOnce(&SiftVk, VkHandle, VkHandle, &SiftVkJob, &Plan),
) -> bool {
    let sidx = rc.last_slot;
    let ccb = rc.vk.slot[sidx].ccb;
    let ds = rc.vk.slot[sidx].ds;
    let bi = crate::gpu::vk::run::one_shot_begin_info();
    let cp = VkBufferCopy {
        src_offset: 0,
        dst_offset: 0,
        size: 64,
    };
    let (Some(reset_cb), Some(begin_cb), Some(copy_cb), Some(end_cb)) = (
        rc.vk.fns.reset_cb,
        rc.vk.fns.begin_cb,
        rc.vk.fns.cmd_copy_buf,
        rc.vk.fns.end_cb,
    ) else {
        return false;
    };
    if rc.vk.fns.cmd_fill_buf.is_none() || rc.vk.fns.cmd_bind_ds.is_none() {
        return false;
    }
    // SAFETY: valid device and command buffer handles.
    unsafe {
        let r = reset_cb(ccb, 0);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkResetCommandBuffer", r);
        }
        let r = begin_cb(ccb, &bi);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkBeginCommandBuffer", r);
        }
        record(rc.vk, ccb, ds, rc.job, &rc.plan);
        barrier(rc.vk, ccb, CS, SRW, TR, VK_ACCESS_TRANSFER_READ_BIT);
        copy_cb(ccb, rc.vk.res.b, rc.vk.rhost.b, 1, &cp);
        let r = end_cb(ccb);
        if r != VK_SUCCESS {
            return fail(rc.vk, "vkEndCommandBuffer", r);
        }
    }
    submit(rc.vk, sidx, false) && wait_slot(rc.vk, sidx, rc.cancelled)
}

fn topk_pass(rc: &mut RunCtx<'_>) -> bool {
    run_slot_pass(rc, |vk, ccb, ds, job, plan| {
        let groups = ((plan.ht_mask + 256) / 256).min(1024);
        let (Some(fill_cb), Some(bind_ds)) = (vk.fns.cmd_fill_buf, vk.fns.cmd_bind_ds) else {
            return;
        };
        // SAFETY: valid device and command buffer handles.
        unsafe {
            fill_cb(ccb, vk.res.b, (SIFT_VK_RES_NCAND as u64) * 8, 8, 0);
            fill_cb(ccb, vk.res.b, TK_STATE_WORD * 8, 10 * 8, 0);
            fill_cb(ccb, vk.out.b, 0, TK_BINS * 8, 0);
            barrier(vk, ccb, TR, VK_ACCESS_TRANSFER_WRITE_BIT, CS, SRW);
            bind_ds(
                ccb,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                vk.pl,
                0,
                1,
                &ds,
                0,
                ptr::null(),
            );
            dispatch(vk, ccb, vk.pipe[PL_HT_TOPK], 1, &[3, 0, 0, 0]);
            barrier(vk, ccb, CS, SRW, CS, SRW);
            for c in 0..job.topk.ncomp {
                for round in 0..=8 {
                    dispatch(vk, ccb, vk.pipe[PL_HT_TOPK], groups, &[0, c, round, 0]);
                    barrier(vk, ccb, CS, SRW, CS, SRW);
                    dispatch(vk, ccb, vk.pipe[PL_HT_TOPK], 1, &[1, c, round, 0]);
                    barrier(vk, ccb, CS, SRW, CS, SRW);
                }
            }
            dispatch(vk, ccb, vk.pipe[PL_HT_TOPK], groups, &[2, 0, 0, 0]);
        }
    })
}

fn finish_topk(rc: &mut RunCtx<'_>) -> u32 {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let (ovf, htused) = {
            let h = rc.vk.rhost.map.cast::<i64>();
            (*h.add(SIFT_VK_RES_OVF), *h.add(SIFT_VK_RES_HTUSED) as u64)
        };
        if ovf != 0 || htused > u64::from(rc.plan.ht_maxload) + 1024 {
            return SIFT_VK_OVERFLOW;
        }
        {
            let ctl = rc.vk.slot[rc.last_slot].ctl.map.cast::<u32>();
            *ctl.add(J_TK_NCOMP) = rc.job.topk.ncomp;
            *ctl.add(J_TK_COMP) = rc.job.topk.comp[0];
            *ctl.add(J_TK_COMP + 1) = rc.job.topk.comp[1];
            *ctl.add(J_TK_K) = rc.job.topk.k;
            *ctl.add(J_TK_COVER) = rc.job.topk.cover;
        }
        if !topk_pass(rc) {
            return if rc.vk.lost {
                SIFT_VK_LOST
            } else if rc.vk.usable {
                SIFT_VK_FAIL
            } else {
                SIFT_VK_TIMEOUT
            };
        }
        let n = (*rc.vk.rhost.map.cast::<i64>().add(SIFT_VK_RES_NCAND)) as u64;
        if n > u64::from(rc.plan.cand_cap) {
            return SIFT_VK_OVERFLOW;
        }
        let rec_w = rc.plan.stride - 1;
        rc.res.rec_words = rec_w;
        rc.res.ngroups = n as u32;
        rc.res.acc_words = (n * u64::from(rec_w)) as u32;
        if n != 0 {
            let p = read_result(rc, n * u64::from(rec_w) * 8);
            if p.is_null() {
                return SIFT_VK_FAIL;
            }
            rc.res.acc = p.cast::<i64>();
        }
        SIFT_VK_OK
    }
}

fn compact_result(rc: &mut RunCtx<'_>) -> bool {
    let mut full = Plan {
        out_bytes: u64::from(rc.plan.ht_maxload) * u64::from(rc.plan.stride - 1) * 8,
        ht_bytes: rc.plan.ht_bytes,
        acc_words: rc.plan.acc_words,
        retry_words: rc.plan.retry_words,
        ..Plan::default()
    };
    if !ensure_buffers(rc.vk, &full) {
        return false;
    }
    let _ = &mut full;
    run_slot_pass(rc, |vk, cb, ds, _, _| {
        let (Some(fill_cb), Some(bind_ds)) = (vk.fns.cmd_fill_buf, vk.fns.cmd_bind_ds) else {
            return;
        };
        // SAFETY: valid device and command buffer handles.
        unsafe {
            fill_cb(cb, vk.res.b, (SIFT_VK_RES_NCOMP as u64) * 8, 8, 0);
            barrier(vk, cb, CS | TR, SRW | VK_ACCESS_TRANSFER_WRITE_BIT, CS, SRW);
            bind_ds(
                cb,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                vk.pl,
                0,
                1,
                &ds,
                0,
                ptr::null(),
            );
            dispatch(
                vk,
                cb,
                vk.pipe[PL_COMPACT],
                AGG_WGS_MAX,
                &[FINISH_COMPACT, 0, 0, 0],
            );
        }
    })
}

fn hash_groups(rc: &mut RunCtx<'_>, overflow: bool) -> u32 {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if overflow && rc.plan.retry_words == 0 {
            return SIFT_VK_OVERFLOW;
        }
        if rc.job.finish == SIFT_VK_FIN_TOPK && !compact_result(rc) {
            return SIFT_VK_FAIL;
        }
        let n = (*rc.vk.rhost.map.cast::<i64>().add(SIFT_VK_RES_NCOMP)) as u64;
        let rec_w = rc.plan.stride - 1;
        rc.res.rec_words = rec_w;
        rc.res.ngroups = n as u32;
        rc.res.acc_words = (n * u64::from(rec_w)) as u32;
        if n != 0 {
            let p = read_result(rc, u64::from(rc.res.acc_words) * 8);
            if p.is_null() {
                return SIFT_VK_FAIL;
            }
            rc.res.acc = p.cast::<i64>();
        }
        if overflow {
            let off = u64::from(SIFT_VK_RES_ACC_OFF) * 8;
            let cp = VkBufferCopy {
                src_offset: off,
                dst_offset: off,
                size: u64::from(rc.plan.retry_words) * 8,
            };
            let res_b = rc.vk.res;
            let rhost_b = rc.vk.rhost;
            if !copy_buffer(rc.vk, &res_b, &rhost_b, &[cp], rc.cancelled) {
                return SIFT_VK_FAIL;
            }
            rc.res.retry = rc
                .vk
                .rhost
                .map
                .cast::<u64>()
                .add(SIFT_VK_RES_ACC_OFF as usize);
            rc.res.retry_words = rc.plan.retry_words;
            return SIFT_VK_PARTIAL;
        }
        SIFT_VK_OK
    }
}

fn finish_result(rc: &mut RunCtx<'_>) -> u32 {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let h = rc.vk.rhost.map.cast::<i64>();
        let (err_word, ovf, htused, ncand, ncomp) = (
            *h.add(SIFT_VK_RES_ERR),
            *h.add(SIFT_VK_RES_OVF),
            *h.add(SIFT_VK_RES_HTUSED) as u64,
            *h.add(SIFT_VK_RES_NCAND) as u64,
            *h.add(SIFT_VK_RES_NCOMP) as u64,
        );
        if err_word != i64::MAX {
            let e = err_word as u64;
            rc.res.has_err = true;
            rc.res.err_gran = (e >> 40) as u32;
            rc.res.err_row = ((e >> 24) & 0xFFFF) as u32;
            rc.res.err_op = ((e >> 16) & 0xFF) as u32;
            rc.res.err_code = (e & 0xFFFF) as u32;
            return SIFT_VK_PROG_ERROR;
        }
        if rc.job.mode == SIFT_VK_UNGROUPED || rc.job.mode == SIFT_VK_DENSE {
            rc.res.acc = h.add(8);
            rc.res.acc_words = rc.plan.acc_words;
            rc.res.ngroups = if rc.job.mode == SIFT_VK_DENSE {
                rc.plan.groups
            } else {
                1
            };
            return SIFT_VK_OK;
        }
        if rc.job.mode == SIFT_VK_HASH && rc.job.finish == SIFT_VK_FIN_TOPK {
            if ovf == 0 {
                let st = finish_topk(rc);
                if st != SIFT_VK_OVERFLOW {
                    return st;
                }
            }
            return hash_groups(rc, ovf != 0);
        }
        if rc.job.mode == SIFT_VK_HASH && rc.job.finish != SIFT_VK_FIN_GROUPS {
            if ovf != 0 || htused > u64::from(rc.plan.ht_maxload) + 1024 {
                return SIFT_VK_OVERFLOW;
            }
            if rc.job.finish == SIFT_VK_FIN_COUNT {
                rc.res.distinct = ncomp;
                return SIFT_VK_OK;
            }
            rc.res.ngroups = rc.plan.groups;
            rc.res.acc_words = rc.plan.groups;
            let p = read_result(rc, u64::from(rc.plan.groups) * 8);
            if p.is_null() {
                return SIFT_VK_FAIL;
            }
            rc.res.acc = p.cast::<i64>();
            return SIFT_VK_OK;
        }
        if rc.job.mode == SIFT_VK_HASH {
            return hash_groups(rc, ovf != 0);
        }
        if ncand > u64::from(rc.plan.cand_cap) {
            return SIFT_VK_OVERFLOW;
        }
        if ncand != 0 {
            let p = read_result(rc, ncand * 16);
            if p.is_null() {
                return SIFT_VK_FAIL;
            }
            rc.res.cand = p.cast::<i64>();
        }
        rc.res.ncand = ncand as u32;
        SIFT_VK_OK
    }
}

fn keep_best(c: &mut [GpuCandidate], k: usize, desc: bool, nulls_first: bool) -> usize {
    if c.len() <= k {
        return c.len();
    }
    if k > 0 {
        c.select_nth_unstable_by(k - 1, |a, b| cand_cmp(a, b, desc, nulls_first));
    }
    k
}

fn stash_cands(vk: &mut SiftVk, job: &SiftVkJob, keep: usize, src: &[GpuCandidate]) -> bool {
    let cap = keep + src.len();
    let need = (cap * 16) as u64;
    let prev = (vk.topn_buf.len() * 8) as u64;
    if (vk.topn_buf.len() / 2) < cap {
        if !host_alloc_fits(vk, Some(job), need, prev) {
            write_cstr(
                &mut vk.err,
                "the top-N candidates exceed the host memory budget",
            );
            return false;
        }
        vk.topn_buf.resize(cap * 2, 0);
        account_job_host(vk, (need as i64) - (prev as i64));
    }
    // SAFETY: `topn_buf` has `cap * 2` u64s = `cap` `GpuCandidate`s.
    let dst = unsafe {
        core::slice::from_raw_parts_mut(vk.topn_buf.as_mut_ptr().cast::<GpuCandidate>(), cap)
    };
    dst[keep..keep + src.len()].copy_from_slice(src);
    true
}

fn run_topn(rc: &mut RunCtx<'_>) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let desc = rc.job.topn_desc;
        let nulls_first = rc.job.topn_nulls;
        let k = rc.job.topn_k as usize;
        let sample = rc.job.ngran.min(8);
        let mut kept = 0usize;
        let mut from = 0u32;

        if sample < rc.job.ngran {
            from = sample;
            let mut st = run_scan(rc, 0, sample);
            if st == SIFT_VK_OK {
                st = finish_result(rc);
            }
            if st != SIFT_VK_OK {
                return st;
            }
            let mut cands = if rc.res.ncand > 0 {
                core::slice::from_raw_parts(
                    rc.res.cand.cast::<GpuCandidate>(),
                    rc.res.ncand as usize,
                )
                .to_vec()
            } else {
                Vec::new()
            };
            kept = keep_best(&mut cands, k, desc, nulls_first);
            if !stash_cands(rc.vk, rc.job, 0, &cands[..kept]) {
                return SIFT_VK_FAIL;
            }
            if !nulls_first && k > 0 && kept == k && !cand_null(&cands[k - 1]) {
                rc.plan.theta = cands[k - 1].key;
                rc.plan.have_theta = true;
            }
        }
        let mut st = run_scan(rc, from, rc.job.ngran);
        if st == SIFT_VK_OK {
            st = finish_result(rc);
        }
        if st == SIFT_VK_OK {
            st = publish_tab(rc);
        }
        if st != SIFT_VK_OK {
            return st;
        }
        let second = if rc.res.ncand > 0 {
            core::slice::from_raw_parts(rc.res.cand.cast::<GpuCandidate>(), rc.res.ncand as usize)
        } else {
            &[]
        };
        if !stash_cands(rc.vk, rc.job, kept, second) {
            return SIFT_VK_FAIL;
        }
        let total = kept + second.len();
        let slice = core::slice::from_raw_parts_mut(
            rc.vk.topn_buf.as_mut_ptr().cast::<GpuCandidate>(),
            total,
        );
        let nbest = keep_best(slice, k, desc, nulls_first);
        slice[..nbest].sort_unstable_by(|a, b| cand_cmp(a, b, desc, nulls_first));
        rc.res.ncand = nbest as u32;
        rc.res.cand = rc.vk.topn_buf.as_ptr().cast::<i64>();
        SIFT_VK_OK
    }
}

fn run_status(rc: &mut RunCtx<'_>, mut st: u32) -> u32 {
    // SAFETY: `rc.job` and `rc.res` are valid.
    if (st == SIFT_VK_OK || st == SIFT_VK_PARTIAL)
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && !unsafe { sift_vk_sums_finite(rc.job, rc.res) }
    {
        write_cstr(&mut rc.vk.err, "a sum of floats is not finite");
        st = SIFT_VK_NONFINITE;
    }
    if st == SIFT_VK_OK && rc.vk.test_lost {
        rc.vk.lost = true;
        write_cstr(&mut rc.vk.err, "the device was lost (injected)");
        st = SIFT_VK_LOST;
    }
    if st == SIFT_VK_OK && rc.vk.test_timeout {
        rc.vk.usable = false;
        write_cstr(
            &mut rc.vk.err,
            "a submission did not finish in time (injected)",
        );
        st = SIFT_VK_TIMEOUT;
    }
    if st != SIFT_VK_OK {
        for k in 0..NSLOT {
            slot_abandon(rc.vk, k);
        }
    }
    if st != SIFT_VK_OK && rc.vk.cancel {
        write_cstr(&mut rc.vk.err, "the query was cancelled");
        st = SIFT_VK_CANCELLED;
    }
    if st != SIFT_VK_OK && st != SIFT_VK_PARTIAL && st != SIFT_VK_PROG_ERROR {
        rc.res.acc = ptr::null();
        rc.res.cand = ptr::null();
        rc.res.retry = ptr::null();
        rc.res.retry_words = 0;
    }
    st
}

/// Executes a Vulkan compute job (`sift_vk_run`).
///
/// # Safety
/// `vk`, `job`, and `res` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vk_run(
    vk: *mut SiftVk,
    job: *const SiftVkJob,
    cancelled: CancelFn,
    res: *mut SiftVkResult,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let t0 = now_ms();
        ptr::write_bytes(res, 0, 1);
        let Some(v) = vk.as_mut() else {
            return SIFT_VK_FAIL;
        };
        if v.lost || !v.usable {
            return if v.lost { SIFT_VK_LOST } else { SIFT_VK_FAIL };
        }
        v.cancel = false;
        if v.inflight && !settle_all(v) {
            return if v.lost {
                SIFT_VK_LOST
            } else {
                SIFT_VK_TIMEOUT
            };
        }
        v.done_batch = v.batch;
        let mut rbuf = core::mem::take(&mut v.rbuf);
        crate::gpu::vk::pipe::release_host_vec(v, &mut rbuf);
        let mut topn = core::mem::take(&mut v.topn_buf);
        crate::gpu::vk::pipe::release_host_vec(v, &mut topn);
        if (v.released || v.trimmed) && !revive(v) {
            return SIFT_VK_FAIL;
        }
        reap_tabs(v);

        let (orig_job, res_ref) = (&*job, &mut *res);

        let mut sample_vec: Vec<SiftVkGranule> = Vec::new();
        let mut sample_bytes = 0u64;
        let mut ordered_job = *orig_job;
        if orig_job.mode == SIFT_VK_TOPN && orig_job.ngran > 8 {
            let n = orig_job.ngran as usize;
            let need = (n * core::mem::size_of::<SiftVkGranule>()) as u64;
            if !host_alloc_fits(v, Some(orig_job), need, 0) {
                write_cstr(
                    &mut v.err,
                    "the sampled granule array exceeds the host memory budget",
                );
                return SIFT_VK_FAIL;
            }
            let src = core::slice::from_raw_parts(orig_job.gran, n);
            sample_vec = vec![src[0]; n];
            let sample = 8usize;
            let mut next = 0usize;
            let mut other = sample;
            for (g, &gr) in src.iter().enumerate() {
                if next < sample && g == next * n / sample {
                    sample_vec[next] = gr;
                    next += 1;
                } else {
                    sample_vec[other] = gr;
                    other += 1;
                }
            }
            sample_bytes = need;
            account_job_host(v, need as i64);
            ordered_job.gran = sample_vec.as_ptr();
            ordered_job.tab.strided = 1;
        }
        let active_job = if !sample_vec.is_empty() {
            &ordered_job
        } else {
            orig_job
        };

        let mut plan = Plan::default();
        if !plan_job(v, active_job, &mut plan) {
            plan_free(v, &mut plan);
            if sample_bytes != 0 {
                account_job_host(v, -(sample_bytes as i64));
            }
            return SIFT_VK_FAIL;
        }
        if !job_resident(v, active_job) {
            plan_free(v, &mut plan);
            if sample_bytes != 0 {
                account_job_host(v, -(sample_bytes as i64));
            }
            return SIFT_VK_NEED_BYTES;
        }

        let mut rc = RunCtx {
            vk: v,
            job: active_job,
            plan,
            cancelled,
            res: res_ref,
            last_slot: 0,
            bt: [Batch::default(); NSLOT],
        };
        let mut st = if active_job.mode == SIFT_VK_TOPN {
            run_topn(&mut rc)
        } else {
            let mut s = run_scan(&mut rc, 0, active_job.ngran);
            if s == SIFT_VK_OK {
                s = finish_result(&mut rc);
            }
            if s == SIFT_VK_OK {
                s = publish_tab(&mut rc);
            }
            s
        };
        st = run_status(&mut rc, st);
        job_release(rc.vk);
        rc.res.fast = rc.plan.fast;
        rc.res.tab_hit = rc.plan.tab.is_some();
        let compile_ms = rc.plan.compile_ms;
        plan_free(rc.vk, &mut rc.plan);
        reap_tabs(rc.vk);
        trim_job_buffers(rc.vk);
        rc.res.times.compile_ms = compile_ms;
        rc.res.times.wall_ms = now_ms() - t0;
        if sample_bytes != 0 {
            account_job_host(rc.vk, -(sample_bytes as i64));
        }
        st
    }
}
