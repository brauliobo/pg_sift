use crate::f2::scope::unnest::two::outer::{
    CStreamParResult, STREAM_MAX_AGGS, sift_two_stream_outer_free, sift_two_stream_outer_new,
    sift_two_stream_outer_size,
};
use crate::f2::scope::unnest::two::par_fold::{
    CStreamParPlanInfo, ContInner, ContKind, ParArmCells, ParBatch, ParCell, ParContArm,
    ParContCell, ParWorker, PgTwoParCallSerialArgs, PgTwoParEvalFiltersArgs, QueueState,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, STREAM_INIT_CELLS, STREAM_PAR_FLUSH_MIN_ROWS,
    STREAM_PAR_MAX_SLOTS, STREAM_PAR_TARGET_ROWS, SlotState, StreamParState,
    pg_two_par_call_serial, pg_two_par_clone_outer_plan, pg_two_par_eval_filters,
    pg_two_par_fold_partials, two_par_plan_info, word_type,
};
use crate::f2::scope::unnest::two::par_stage::stream_stop_cb;
use crate::f2::scope::unnest::two::stream_core::sift_rs_two_stream_par_arm_cap as two_stream_par_arm_cap;
use crate::scope::unnest::two::par_stage::AppendRunArgs;
use crate::scope::unnest::two::par_stage::BulkLoadStageArgs;
use crate::shared::CSiftVec;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_F64;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::unnest::parallel_streams::two_stream_par_budget;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
pub struct SiftRsTwoStreamParNewArgs<'a0> {
    pub plan: *const sift_abi::handles::Plan,
    pub codes: *mut c_void,
    pub coded: u32,
    pub serial_cb: unsafe fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
        *const [u64; SIFT_VEC_WORDS],
    ),
    pub finish_fact_cb: unsafe fn(*mut c_void),
    pub emit_cb:
        unsafe extern "C" fn(*mut c_void, i32, u16, *const *mut CSiftVec, u32, *const usize, u32),
    pub emit_words_cb: unsafe fn(*mut c_void, i32, *const i64, u32, *const usize, u32),
    pub arg: *mut c_void,
    pub rejected_ptr: *mut bool,
    pub fold: *mut c_void,
    pub outer_plan: *const c_void,
    pub out_par: &'a0 mut *mut c_void,
    pub err: *mut SiftErrBuf,
}
impl core::fmt::Debug for SiftRsTwoStreamParNewArgs<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsTwoStreamParNewArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_two_stream_par_new(
    SiftRsTwoStreamParNewArgs {
        plan,
        codes,
        coded,
        serial_cb,
        finish_fact_cb,
        emit_cb,
        emit_words_cb,
        arg,
        rejected_ptr,
        fold,
        outer_plan,
        out_par,
        err,
    }: SiftRsTwoStreamParNewArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut info = CStreamParPlanInfo::default();
        two_par_plan_info(plan.cast(), outer_plan.cast(), &mut info);
        if info.available_threads < 2 || info.exact_float || !info.outer_aggs_ok {
            *out_par = ptr::null_mut();
            return SiftStatus::Ok;
        }
        let (narms, nkeys) = (info.narms as usize, info.nkeys as usize);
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
            sift_two_stream_outer_size(outer_plan) as u64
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
            *out_par = ptr::null_mut();
            return SiftStatus::Ok;
        };
        let (slots, threads) = (slots_i as usize, threads_i as usize);
        let worker_budget = worker_bytes.max((info.hash_mem_bytes / 2) / (threads as u64));
        let cont_budget = worker_bytes.max(info.hash_mem_bytes / 2);
        let outer_budget = (partial_bytes * 4).max(info.hash_mem_bytes / ((slots + 1) as u64));
        let w_cap =
            two_stream_par_arm_cap(worker_budget, info.narms, size_of::<ParCell>(), 512) as usize;
        let c_cap = two_stream_par_arm_cap(cont_budget, info.narms, size_of::<ParContCell>(), 1024)
            as usize;
        let mut outer_plan_box = ptr::null_mut();
        if use_partial {
            crate::try_status!(pg_two_par_clone_outer_plan(
                outer_plan.cast(),
                &mut outer_plan_box,
                err
            ));
            crate::try_status!(pg_two_par_fold_partials(
                fold.cast(),
                info.outer_disjoint,
                err
            ));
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
                sift_two_stream_outer_new(outer_plan_box, outer_budget)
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
            plan: plan.cast(),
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
            outer_scratch: None,
            fold,
            outer_plan_box,
            serial_cb,
            finish_fact_cb,
            emit_cb,
            emit_words_cb,
            arg,
            rejected_ptr,
        });
        *out_par = Box::into_raw(state).cast();
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_two_stream_par_batch(
    par: *mut StreamParState,
    bs: *const c_void,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    handled_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let p = &mut *par;
        let (nkeys, naggs) = (p.info.nkeys as usize, p.info.naggs as usize);
        for k in 0..nkeys {
            let kv = &**keys.add(k);
            if !kv.dense || !word_type(kv.r#type) {
                *handled_out = false;
                return SiftStatus::Ok;
            }
        }
        for (j, &ap) in sift_pg_base::guard::opt_slice(args, naggs)
            .iter()
            .enumerate()
        {
            if !ap.is_null() {
                let av = &*ap;
                if !av.dense || (((p.info.averages >> j) & 1) != 0 && av.r#type != SVEC_F64) {
                    *handled_out = false;
                    return SiftStatus::Ok;
                }
            }
        }
        crate::try_status!(p.retire_ready(err));
        if *p.rejected_ptr {
            *handled_out = true;
            return SiftStatus::Ok;
        }
        let mut in_keep = [[0u64; SIFT_VEC_WORDS]; STREAM_MAX_AGGS];
        let mut nraw = 0u16;
        let mut rows = [0u16; SIFT_VEC_LEN];
        let mut fstart = [0u16; SIFT_VEC_LEN + 1];
        let mut fid = [0i64; SIFT_VEC_LEN];
        let mut fvalid = [false; SIFT_VEC_LEN];
        let (mut n, mut nf) = (0u16, 0u16);
        crate::try_status!(pg_two_par_eval_filters(PgTwoParEvalFiltersArgs {
            plan: p.plan.cast(),
            bs: bs.cast(),
            args,
            keep_out: in_keep.as_mut_ptr().cast::<u64>(),
            nraw_out: &mut nraw,
            rows_out: rows.as_mut_ptr(),
            fstart_out: fstart.as_mut_ptr(),
            fid_out: fid.as_mut_ptr(),
            fvalid_out: fvalid.as_mut_ptr(),
            coded: p.coded,
            keys,
            n_out: &mut n,
            nf_out: &mut nf,
            _err: err
        }));
        let nf_u = usize::from(nf);
        if nf_u == 0 {
            *handled_out = true;
            return SiftStatus::Ok;
        }
        if p.pool[p.stage_idx].nrows == 0
            && p.pool[p.stage_idx].cont_kind == ContKind::None
            && nf_u >= 2
            && fstart[nf_u - 1] >= STREAM_PAR_TARGET_ROWS
        {
            p.bulk_load_stage(BulkLoadStageArgs {
                nraw,
                keys,
                args,
                in_keep: &in_keep,
                rows: &rows,
                fstart: &fstart,
                fid: &fid,
                fvalid: &fvalid,
                f0: 0,
                nf: nf_u,
            });
            crate::try_status!(p.publish_stage(true, err));
            *handled_out = true;
            return SiftStatus::Ok;
        }
        for f in 0..nf_u {
            let (r0, r1) = (usize::from(fstart[f]), usize::from(fstart[f + 1]));
            let rlen = (r1 - r0) as u16;
            let cur = p.stage_idx;
            let mut same_as_stage = p.pool[cur].nrows > 0
                && p.pool[cur].last_valid == fvalid[f]
                && p.pool[cur].last_id == fid[f];
            if p.pool[cur].cont_kind != ContKind::None && !same_as_stage {
                crate::try_status!(p.publish_cont_stage(ContKind::Last, err));
                if *p.rejected_ptr {
                    *handled_out = true;
                    return SiftStatus::Ok;
                }
                same_as_stage = false;
            } else if p.pool[cur].nrows > 0
                && !same_as_stage
                && usize::from(p.pool[cur].nrows) + usize::from(rlen) > SIFT_VEC_LEN
            {
                crate::try_status!(p.publish_stage(false, err));
                if *p.rejected_ptr {
                    *handled_out = true;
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
                p.bulk_load_stage(BulkLoadStageArgs {
                    nraw,
                    keys,
                    args,
                    in_keep: &in_keep,
                    rows: &rows,
                    fstart: &fstart,
                    fid: &fid,
                    fvalid: &fvalid,
                    f0: f,
                    nf: nf_u,
                });
                crate::try_status!(p.publish_stage(true, err));
                *handled_out = true;
                return SiftStatus::Ok;
            }
            if same_as_stage && usize::from(p.pool[cur].nrows) + usize::from(rlen) > SIFT_VEC_LEN {
                if p.pool[cur].cont_kind == ContKind::None && p.pool[cur].nfacts > 1 {
                    crate::try_status!(p.publish_stage(true, err));
                    if *p.rejected_ptr {
                        *handled_out = true;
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
                    if *p.rejected_ptr {
                        *handled_out = true;
                        return SiftStatus::Ok;
                    }
                    p.pool[p.stage_idx].cont_kind = ContKind::Mid;
                    same_as_stage = false;
                }
            }
            p.append_run(AppendRunArgs {
                rows: &rows,
                r0,
                r1,
                keys,
                args,
                in_keep: &in_keep,
                fid: fid[f],
                fvalid: fvalid[f],
                new_fact: !same_as_stage,
            });
        }
        let cur = p.stage_idx;
        if p.pool[cur].cont_kind == ContKind::None
            && p.pool[cur].nfacts >= 2
            && p.pool[cur].fact[usize::from(p.pool[cur].nfacts - 1)] >= STREAM_PAR_TARGET_ROWS
        {
            crate::try_status!(p.publish_stage(true, err));
        }
        *handled_out = true;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_two_stream_par_flush(
    par: *mut StreamParState,
    finish: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if par.is_null() {
            return SiftStatus::Ok;
        }
        let p = &mut *par;
        let (cur, rej) = (p.stage_idx, *p.rejected_ptr);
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
        if p.pool[cur].nrows > 0 && !*p.rejected_ptr {
            let b = &p.pool[cur];
            let st = pg_two_par_call_serial(PgTwoParCallSerialArgs {
                serial_cb: p.serial_cb,
                finish_fact_cb: p.finish_fact_cb,
                arg: p.arg,
                nraw: b.nraw,
                rows: b.rows.as_ptr(),
                first: 0,
                end: b.nrows,
                keys: b.keys.as_ptr(),
                args: b.args.as_ptr(),
                keep: b.keep.as_ptr().cast::<u64>(),
                do_finish: false,
                rejected: p.rejected_ptr,
                _err: err,
            });
            let (nkeys, naggs) = (p.info.nkeys as usize, p.info.naggs as usize);
            p.pool[cur].reset_stage(nkeys, naggs);
            return st;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_two_stream_par_close(par: *mut StreamParState) {
    unsafe {
        if par.is_null() {
            return;
        }
        let state = Box::from_raw(par);
        if state.started {
            stream_stop_cb((&raw const *state).cast_mut().cast());
            crate::f2::scope::unnest::two_plan::helpers::two_par_pool_drain();
        }
        for b in &state.pool {
            if !b.outer.is_null() {
                sift_two_stream_outer_free(b.outer.cast());
            }
        }
        crate::f2::scope::unnest::two_plan::helpers::two_par_drop_outer_plan(
            state.outer_plan_box.cast(),
        );
    }
}
pub(crate) unsafe fn sift_two_stream_par_batches(par: *const StreamParState) -> u64 {
    if par.is_null() {
        return 0;
    }
    unsafe { (*par).batches }
}
