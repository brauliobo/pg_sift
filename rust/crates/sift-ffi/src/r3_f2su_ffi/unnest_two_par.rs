//! Live C-ABI FFI entrypoints for `sift_two_stream_par_{new,batch,flush,close,batches}` (`two_stream_par.c`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

use crate::f2f_scope_unnest_ffi::unnest_two_stream::sift_rs_two_stream_par_arm_cap as two_stream_par_arm_cap;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::r3_exec::two_stream_par_budget;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_F64};
use crate::r3_f2su_ffi::unnest_two_outer::{
    CStreamParResult, STREAM_MAX_AGGS, sift_two_stream_outer_free, sift_two_stream_outer_new,
    sift_two_stream_outer_size,
};
use crate::r3_f2su_ffi::unnest_two_par_fold::{
    CStreamParPlanInfo, ContInner, ContKind, ParArmCells, ParBatch, ParCell, ParContArm,
    ParContCell, ParWorker, QueueState, SIFT_VEC_LEN, SIFT_VEC_WORDS, STREAM_INIT_CELLS,
    STREAM_PAR_FLUSH_MIN_ROWS, STREAM_PAR_MAX_SLOTS, STREAM_PAR_TARGET_ROWS, SlotState,
    StreamParState, r3_pg_two_par_call_serial, r3_pg_two_par_clone_outer_plan,
    r3_pg_two_par_eval_filters, r3_pg_two_par_fold_partials, r3_pg_two_par_plan_info,
    r3_pg_two_par_pool_drain, word_type,
};
use crate::r3_f2su_ffi::unnest_two_par_stage::stream_stop_cb;

/// Rust-internal `sift_rs_two_stream_par_new`.
///
/// # Safety
/// All pointers must be valid (`outer_plan` may be null).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_two_stream_par_new(
    plan: *const c_void,
    codes: *mut c_void,
    coded: u32,
    serial_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; SIFT_VEC_WORDS],
    ),
    finish_fact_cb: unsafe extern "C" fn(*mut c_void),
    emit_cb: unsafe extern "C" fn(
        *mut c_void,
        i32,
        u16,
        *const *mut CSiftVec,
        u32,
        *const usize,
        u32,
    ),
    emit_words_cb: unsafe extern "C" fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
    arg: *mut c_void,
    rejected_ptr: *mut bool,
    fold: *mut c_void,
    outer_plan: *const c_void,
    out_par: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = CStreamParPlanInfo::default();
    // SAFETY: reads scalar metadata from `plan` and optional `outer_plan`.
    unsafe { r3_pg_two_par_plan_info(plan, outer_plan, &mut info) };
    if info.available_threads < 2 || info.exact_float || !info.outer_aggs_ok {
        // SAFETY: `out_par` is writable.
        unsafe {
            *out_par = ptr::null_mut();
        }
        return SiftStatus::Ok;
    }
    let narms = info.narms as usize;
    let nkeys = info.nkeys as usize;
    let naggs = info.naggs as usize;
    let worker_bytes = (narms * STREAM_INIT_CELLS * size_of::<ParCell>()) as u64;
    let results_bytes = (narms * SIFT_VEC_LEN * size_of::<CStreamParResult>()) as u64;
    let per_batch_base = (size_of::<ParBatch>() as u64)
        + results_bytes
        + (SIFT_VEC_LEN as u64) * ((nkeys * 8 + naggs * 8) as u64)
        + ((nkeys + naggs) as u64) * ((SIFT_VEC_WORDS * 8 + 128) as u64);
    let partial_bytes = if outer_plan.is_null() {
        0
    } else {
        // SAFETY: `outer_plan` is valid.
        unsafe { sift_two_stream_outer_size(outer_plan) as u64 }
    };
    let Some((slots_i, threads_i, use_partial)) = two_stream_par_budget(
        info.available_threads,
        info.work_mem_bytes,
        size_of::<StreamParState>() as u64,
        per_batch_base,
        worker_bytes,
        partial_bytes,
        STREAM_PAR_MAX_SLOTS,
    ) else {
        // SAFETY: `out_par` is writable.
        unsafe {
            *out_par = ptr::null_mut();
        }
        return SiftStatus::Ok;
    };
    let slots = slots_i as usize;
    let threads = threads_i as usize;
    let worker_budget = worker_bytes.max((info.hash_mem_bytes / 2) / (threads as u64));
    let cont_budget = worker_bytes.max(info.hash_mem_bytes / 2);
    let outer_budget = (partial_bytes * 4).max(info.hash_mem_bytes / ((slots + 1) as u64));

    let w_cap =
        two_stream_par_arm_cap(worker_budget, info.narms, size_of::<ParCell>(), 512) as usize;
    let c_cap =
        two_stream_par_arm_cap(cont_budget, info.narms, size_of::<ParContCell>(), 1024) as usize;

    let mut outer_plan_box = ptr::null_mut();
    if use_partial {
        // SAFETY: clones `StreamOuterPlan` into PG memory context under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            r3_pg_two_par_clone_outer_plan(outer_plan, &mut outer_plan_box, err)
        });
        // SAFETY: marks `fold` partials under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe { r3_pg_two_par_fold_partials(fold, info.outer_disjoint, err) });
    }

    let mut workers = Vec::with_capacity(threads);
    for _ in 0..threads {
        let arms = (0..narms).map(|_| ParArmCells::new(w_cap)).collect();
        workers.push(Mutex::new(ParWorker { arms }));
    }
    let cont_arms: Vec<ParContArm> = (0..narms).map(|_| ParContArm::new(c_cap)).collect();
    let cont_cap = narms * c_cap;
    let mut pool = Vec::with_capacity(slots + 1);
    for _ in 0..=slots {
        let outer = if use_partial {
            // SAFETY: allocates Rust-owned `StreamOuterBatch`.
            unsafe { sift_two_stream_outer_new(outer_plan_box, outer_budget) }
        } else {
            ptr::null_mut()
        };
        pool.push(ParBatch::new(
            nkeys,
            naggs,
            narms,
            info.averages,
            cont_cap,
            outer,
        ));
    }

    let state = Box::new(StreamParState {
        plan,
        info,
        codes,
        coded,
        threads,
        nslots: slots,
        started: false,
        batches: 0,
        next_cont_seq: 0,
        queue_mu: Mutex::new(QueueState {
            q: VecDeque::with_capacity(slots + 1),
            inflight: 0,
            stopped: false,
            slot_states: vec![SlotState::Free; slots + 1],
        }),
        work_cv: Condvar::new(),
        ready_cv: Condvar::new(),
        cont_mu: Mutex::new(ContInner {
            done_seq: 0,
            arms: cont_arms,
            failed: false,
        }),
        cont_cv: Condvar::new(),
        workers,
        pool,
        stage_idx: slots,
        fold,
        outer_plan_box,
        serial_cb,
        finish_fact_cb,
        emit_cb,
        emit_words_cb,
        arg,
        rejected_ptr,
    });
    // SAFETY: `out_par` is writable.
    unsafe {
        *out_par = Box::into_raw(state).cast::<c_void>();
    }
    SiftStatus::Ok
}

/// Rust-internal `sift_rs_two_stream_par_batch`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_two_stream_par_batch(
    par: *mut c_void,
    bs: *const c_void,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `par` is a live `StreamParState`.
    let p = unsafe { &mut *par.cast::<StreamParState>() };
    let nkeys = p.info.nkeys as usize;
    let naggs = p.info.naggs as usize;
    for k in 0..nkeys {
        // SAFETY: `keys[k]` is valid.
        let kv = unsafe { &**keys.add(k) };
        if !kv.dense || !word_type(kv.r#type) {
            // SAFETY: `handled_out` is writable.
            unsafe {
                *handled_out = false;
            }
            return SiftStatus::Ok;
        }
    }
    for j in 0..naggs {
        // SAFETY: `args[j]` is null or valid.
        let ap = unsafe { *args.add(j) };
        if !ap.is_null() {
            // SAFETY: `ap` is non-null.
            let av = unsafe { &*ap };
            if !av.dense || (((p.info.averages >> j) & 1) != 0 && av.r#type != SVEC_F64) {
                // SAFETY: `handled_out` is writable.
                unsafe {
                    *handled_out = false;
                }
                return SiftStatus::Ok;
            }
        }
    }
    crate::try_status!(p.retire_ready(err));
    // SAFETY: `p.rejected_ptr` is valid.
    if unsafe { *p.rejected_ptr } {
        // SAFETY: `handled_out` is writable.
        unsafe {
            *handled_out = true;
        }
        return SiftStatus::Ok;
    }

    let mut in_keep = [[0u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS];
    let mut nraw = 0u16;
    let mut rows = [0u16; SIFT_VEC_LEN];
    let mut fstart = [0u16; SIFT_VEC_LEN + 1];
    let mut fid = [0i64; SIFT_VEC_LEN];
    let mut fvalid = [false; SIFT_VEC_LEN];
    let mut n = 0u16;
    let mut nf = 0u16;
    // SAFETY: evaluates filter clauses and groups active rows by fact ID under `SIFT_HOST_TRY`.
    crate::try_status!(unsafe {
        r3_pg_two_par_eval_filters(
            p.plan,
            bs,
            args,
            in_keep.as_mut_ptr().cast::<u64>(),
            &mut nraw,
            rows.as_mut_ptr(),
            fstart.as_mut_ptr(),
            fid.as_mut_ptr(),
            fvalid.as_mut_ptr(),
            p.coded,
            keys,
            &mut n,
            &mut nf,
            err,
        )
    });
    let nf_u = usize::from(nf);
    if nf_u == 0 {
        // SAFETY: `handled_out` is writable.
        unsafe {
            *handled_out = true;
        }
        return SiftStatus::Ok;
    }

    if p.pool[p.stage_idx].nrows == 0
        && p.pool[p.stage_idx].cont_kind == ContKind::None
        && nf_u >= 2
        && fstart[nf_u - 1] >= STREAM_PAR_TARGET_ROWS
    {
        p.bulk_load_stage(
            nraw, keys, args, &in_keep, &rows, &fstart, &fid, &fvalid, 0, nf_u,
        );
        crate::try_status!(p.publish_stage(true, err));
        // SAFETY: `handled_out` is writable.
        unsafe {
            *handled_out = true;
        }
        return SiftStatus::Ok;
    }

    for f in 0..nf_u {
        let r0 = usize::from(fstart[f]);
        let r1 = usize::from(fstart[f + 1]);
        let rlen = (r1 - r0) as u16;
        let cur = p.stage_idx;
        let mut same_as_stage = p.pool[cur].nrows > 0
            && p.pool[cur].last_valid == fvalid[f]
            && p.pool[cur].last_id == fid[f];

        if p.pool[cur].cont_kind != ContKind::None && !same_as_stage {
            crate::try_status!(p.publish_cont_stage(ContKind::Last, err));
            // SAFETY: `p.rejected_ptr` is valid.
            if unsafe { *p.rejected_ptr } {
                // SAFETY: `handled_out` is writable.
                unsafe {
                    *handled_out = true;
                }
                return SiftStatus::Ok;
            }
            same_as_stage = false;
        } else if p.pool[cur].nrows > 0
            && !same_as_stage
            && usize::from(p.pool[cur].nrows) + usize::from(rlen) > SIFT_VEC_LEN
        {
            crate::try_status!(p.publish_stage(false, err));
            // SAFETY: `p.rejected_ptr` is valid.
            if unsafe { *p.rejected_ptr } {
                // SAFETY: `handled_out` is writable.
                unsafe {
                    *handled_out = true;
                }
                return SiftStatus::Ok;
            }
            same_as_stage = false;
        }

        let cur = p.stage_idx;
        if p.pool[cur].nrows == 0
            && p.pool[cur].cont_kind == ContKind::None
            && (nf_u - f) >= 2
            && (fstart[nf_u - 1] - fstart[f]) >= STREAM_PAR_TARGET_ROWS
        {
            p.bulk_load_stage(
                nraw, keys, args, &in_keep, &rows, &fstart, &fid, &fvalid, f, nf_u,
            );
            crate::try_status!(p.publish_stage(true, err));
            // SAFETY: `handled_out` is writable.
            unsafe {
                *handled_out = true;
            }
            return SiftStatus::Ok;
        }

        if same_as_stage && usize::from(p.pool[cur].nrows) + usize::from(rlen) > SIFT_VEC_LEN {
            if p.pool[cur].cont_kind == ContKind::None && p.pool[cur].nfacts > 1 {
                crate::try_status!(p.publish_stage(true, err));
                // SAFETY: `p.rejected_ptr` is valid.
                if unsafe { *p.rejected_ptr } {
                    // SAFETY: `handled_out` is writable.
                    unsafe {
                        *handled_out = true;
                    }
                    return SiftStatus::Ok;
                }
            }
            let cur2 = p.stage_idx;
            if usize::from(p.pool[cur2].nrows) + usize::from(rlen) > SIFT_VEC_LEN {
                let ck = if p.pool[cur2].cont_kind == ContKind::None {
                    ContKind::First
                } else {
                    ContKind::Mid
                };
                crate::try_status!(p.publish_cont_stage(ck, err));
                // SAFETY: `p.rejected_ptr` is valid.
                if unsafe { *p.rejected_ptr } {
                    // SAFETY: `handled_out` is writable.
                    unsafe {
                        *handled_out = true;
                    }
                    return SiftStatus::Ok;
                }
                p.pool[p.stage_idx].cont_kind = ContKind::Mid;
                same_as_stage = false;
            }
        }
        p.append_run(
            &rows,
            r0,
            r1,
            keys,
            args,
            &in_keep,
            fid[f],
            fvalid[f],
            !same_as_stage,
        );
    }

    let cur = p.stage_idx;
    if p.pool[cur].cont_kind == ContKind::None
        && p.pool[cur].nfacts >= 2
        && p.pool[cur].fact[usize::from(p.pool[cur].nfacts - 1)] >= STREAM_PAR_TARGET_ROWS
    {
        crate::try_status!(p.publish_stage(true, err));
    }
    // SAFETY: `handled_out` is writable.
    unsafe {
        *handled_out = true;
    }
    SiftStatus::Ok
}

/// Rust-internal `sift_rs_two_stream_par_flush`.
///
/// # Safety
/// `par` may be null or a valid `StreamParState *`.
pub unsafe extern "C" fn sift_rs_two_stream_par_flush(
    par: *mut c_void,
    finish: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if par.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `par` is a live `StreamParState`.
    let p = unsafe { &mut *par.cast::<StreamParState>() };
    let cur = p.stage_idx;
    // SAFETY: `p.rejected_ptr` is valid.
    let rej = unsafe { *p.rejected_ptr };
    if finish && p.pool[cur].nrows > 0 && !rej {
        if p.pool[cur].cont_kind != ContKind::None {
            crate::try_status!(p.publish_cont_stage(ContKind::Last, err));
            return p.reclaim(0, err);
        }
        if p.pool[cur].nrows >= STREAM_PAR_FLUSH_MIN_ROWS || p.started {
            crate::try_status!(p.publish_stage(false, err));
            return p.reclaim(0, err);
        }
    }
    if p.pool[cur].cont_kind != ContKind::None && p.pool[cur].nrows > 0 && !rej {
        crate::try_status!(p.publish_cont_stage(ContKind::Last, err));
        return p.reclaim(0, err);
    }
    crate::try_status!(p.reclaim(0, err));
    let cur = p.stage_idx;
    // SAFETY: `p.rejected_ptr` is valid.
    if p.pool[cur].nrows > 0 && !unsafe { *p.rejected_ptr } {
        let b = &p.pool[cur];
        // SAFETY: runs remaining stage rows through serial callback under `SIFT_HOST_TRY`.
        let st = unsafe {
            r3_pg_two_par_call_serial(
                p.serial_cb,
                p.finish_fact_cb,
                p.arg,
                b.nraw,
                b.rows.as_ptr(),
                0,
                b.nrows,
                b.keys.as_ptr(),
                b.args.as_ptr(),
                b.keep.as_ptr().cast::<u64>(),
                false,
                p.rejected_ptr,
                err,
            )
        };
        let nkeys = p.info.nkeys as usize;
        let naggs = p.info.naggs as usize;
        p.pool[cur].reset_stage(nkeys, naggs);
        return st;
    }
    SiftStatus::Ok
}

/// Direct live export of `sift_two_stream_par_close`.
///
/// # Safety
/// `par` must be null or returned by `sift_rs_two_stream_par_new`.
pub unsafe extern "C" fn sift_two_stream_par_close(par: *mut c_void) {
    if par.is_null() {
        return;
    }
    // SAFETY: drains pool before dropping `StreamParState`.
    let state = unsafe { Box::from_raw(par.cast::<StreamParState>()) };
    if state.started {
        // SAFETY: signals workers to stop and waits for pool drain.
        unsafe {
            stream_stop_cb((&raw const *state).cast_mut().cast::<c_void>());
            r3_pg_two_par_pool_drain();
        }
    }
    for b in &state.pool {
        if !b.outer.is_null() {
            // SAFETY: frees Rust-owned `StreamOuterBatch`.
            unsafe { sift_two_stream_outer_free(b.outer) };
        }
    }
    unsafe {
        crate::r3_f2su_ffi::unnest_two_plan::helpers::two_par_drop_outer_plan(state.outer_plan_box)
    };
}

/// Direct live export of `sift_two_stream_par_batches`.
///
/// # Safety
/// `par` must be null or a valid `StreamParState *`.
pub unsafe extern "C" fn sift_two_stream_par_batches(par: *const c_void) -> u64 {
    if par.is_null() {
        return 0;
    }
    // SAFETY: `par` is a valid `StreamParState`.
    unsafe { (*par.cast::<StreamParState>()).batches }
}
