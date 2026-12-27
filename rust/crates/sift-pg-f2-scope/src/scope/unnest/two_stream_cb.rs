//! C-ABI callbacks and live entrypoints for `two_stream.c` (`sift_two_stream_{can_add,cov,explain}`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::scope::common::Datum;
use crate::f2::scope::unnest::two_outer::{
    SIFT_AGG_MAX_KEYS, STREAM_MAX_AGGS, sift_rs_two_stream_outer_emit,
    sift_rs_two_stream_outer_plan, sift_two_stream_outer_free, sift_two_stream_outer_new,
    sift_two_stream_outer_size,
};
use crate::f2::scope::unnest::two_par::{
    sift_rs_two_stream_par_batch, sift_rs_two_stream_par_flush, sift_rs_two_stream_par_new,
    sift_two_stream_par_batches, sift_two_stream_par_close,
};
use crate::f2::scope::unnest::two_par_fold::{
    CStreamParPlanInfo, SIFT_VEC_WORDS, r3_pg_two_par_accumulate, r3_pg_two_par_fold_partials,
    r3_pg_two_par_plan_info,
};
use crate::f2::scope::unnest::two_stream::{
    STREAM_INIT_CELLS, StreamArmCells, StreamCell, StreamFoldState, t_pg_explain, ts_can_add_inner,
    ts_cov_inner, ts_first_row_id, ts_genkeys_prep, ts_scan_driver, ts_serial_rows,
};
use crate::shared::CSiftVec;

unsafe extern "C" fn ts_finish_fact_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    unsafe { (*arg.cast::<StreamFoldState>()).finish_fact() };
}

unsafe extern "C" fn ts_par_emit_cb(
    arg: *mut c_void,
    a: i32,
    row: u16,
    keys: *const *mut CSiftVec,
    valid: u32,
    agg: *const Datum,
    agg_valid: u32,
) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    unsafe {
        (*arg.cast::<StreamFoldState>()).emit_par_row(
            a,
            row,
            keys,
            ptr::null(),
            valid,
            agg,
            agg_valid,
        );
    }
}

unsafe extern "C" fn ts_par_emit_words_cb(
    arg: *mut c_void,
    a: i32,
    words: *const i64,
    valid: u32,
    agg: *const Datum,
    agg_valid: u32,
) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    unsafe {
        (*arg.cast::<StreamFoldState>()).emit_par_row(
            a,
            0,
            ptr::null(),
            words,
            valid,
            agg,
            agg_valid,
        );
    }
}

unsafe extern "C" fn ts_serial_one_row(
    arg: *mut c_void,
    key_ptr: *const Datum,
    valid: u32,
    take: u32,
    score_ptr: *const f64,
) -> bool {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    if f.rejected || f.cb_status != SiftStatus::Ok {
        return false;
    }
    let mut key = [0usize; SIFT_AGG_MAX_KEYS];
    // SAFETY: `key_ptr` holds `SIFT_AGG_MAX_KEYS` datums.
    unsafe { ptr::copy_nonoverlapping(key_ptr, key.as_mut_ptr(), SIFT_AGG_MAX_KEYS) };
    let mut score = [0.0f64; STREAM_MAX_AGGS];
    // SAFETY: `score_ptr` holds `STREAM_MAX_AGGS` floats.
    unsafe { ptr::copy_nonoverlapping(score_ptr, score.as_mut_ptr(), STREAM_MAX_AGGS) };

    let id = f.info.base_id as usize;
    let id_valid = ((valid >> id) & 1) != 0;
    let row_id = if id_valid { key[id] } else { 0 };
    if f.have_fact && (f.id_valid != id_valid || f.id != row_id) {
        f.finish_fact();
        if f.rejected || f.cb_status != SiftStatus::Ok {
            return false;
        }
    }
    f.id = row_id;
    f.id_valid = id_valid;
    f.have_fact = true;

    for ri in 0..(f.info.nroots as usize) {
        let a = usize::from(f.info.roots[ri]);
        if (f.info.arm_notnull[a] & valid) != f.info.arm_notnull[a] {
            continue;
        }
        let Some(c_idx) = f.find_cell(a, &key, valid & f.info.arm_key_mask[a]) else {
            f.rejected = true;
            return false;
        };
        let mut m = take;
        while m != 0 {
            let j = m.trailing_zeros() as usize;
            m &= m - 1;
            let avg = ((f.info.averages >> j) & 1) != 0;
            // SAFETY: pure `sift_two_stream_accumulate`.
            if !unsafe {
                r3_pg_two_par_accumulate(
                    &mut f.arms[a].cells[c_idx].acc[j],
                    avg,
                    if avg { score[j] } else { 0.0 },
                    f.info.max_rows,
                )
            } {
                f.rejected = true;
                return false;
            }
        }
    }
    !f.rejected && f.cb_status == SiftStatus::Ok
}

unsafe extern "C" fn ts_serial_cb(
    arg: *mut c_void,
    bs: *const c_void,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    keep: *const [u64; SIFT_VEC_WORDS],
) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    if f.rejected || f.cb_status != SiftStatus::Ok {
        return;
    }
    unsafe {
        ts_serial_rows(
            f.plan.cast(),
            bs.cast(),
            keys,
            args,
            keep.cast::<u64>(),
            f.coded,
            arg,
            ts_serial_one_row,
        );
    }
}

unsafe extern "C" fn ts_batch_cb(
    arg: *mut c_void,
    bs: *const c_void,
    mut keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    if f.rejected || f.cb_status != SiftStatus::Ok {
        return;
    }
    if !f.codes.is_null() {
        let mut new_keys: *const *mut CSiftVec = keys;
        let mut rej = false;
        let st =
            unsafe { ts_genkeys_prep(f.codes, f.budget, bs, keys, &mut new_keys, &mut rej, f.err) };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return;
        }
        if rej {
            f.rejected = true;
            return;
        }
        keys = new_keys;
    }
    if !f.par.is_null() {
        if f.have_fact {
            let mut has_row = false;
            let mut id_valid = false;
            let mut row_id = 0usize;
            unsafe {
                ts_first_row_id(
                    f.plan.cast(),
                    bs.cast(),
                    keys,
                    f.coded,
                    &mut has_row,
                    &mut id_valid,
                    &mut row_id,
                );
            }
            if has_row {
                if f.id_valid == id_valid && f.id == row_id {
                    // SAFETY: calls serial path on same fact.
                    unsafe { ts_serial_cb(arg, bs, keys, args, ptr::null()) };
                    return;
                }
                f.finish_fact();
                if f.rejected || f.cb_status != SiftStatus::Ok {
                    return;
                }
            }
        }
        let mut handled = false;
        // SAFETY: dispatches batch to Rust `StreamParState`.
        let st = unsafe {
            sift_rs_two_stream_par_batch(f.par.cast(), bs, keys, args, &mut handled, f.err)
        };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return;
        }
        if handled {
            return;
        }
        // SAFETY: flushes `StreamParState` before serial fallback.
        let st = unsafe { sift_rs_two_stream_par_flush(f.par.cast(), false, f.err) };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return;
        }
    }
    // SAFETY: calls serial path.
    unsafe { ts_serial_cb(arg, bs, keys, args, ptr::null()) };
}

unsafe extern "C" fn ts_setup_par_cb(
    arg: *mut c_void,
    codes: *mut c_void,
    coded: u32,
    reuse_spine: bool,
    allow_par: bool,
    disjoint_outer: bool,
) -> bool {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    f.codes = codes;
    f.coded = coded;
    f.reuse_spine = reuse_spine;
    if !f.fold.is_null() {
        let st = unsafe {
            sift_rs_two_stream_outer_plan(
                &mut f.outer_plan,
                &*f.plan
                    .cast::<crate::f2::scope::unnest::two_plan::StreamPlan>(),
                f.inputs,
                f.fold,
                f.spine,
                f.spine_keys,
                f.codes,
                f.coded,
                disjoint_outer,
                f.err,
            )
        };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return false;
        }
    }
    let op_ptr = match f.outer_plan.as_ref() {
        Some(op) => {
            (op as *const crate::f2::scope::unnest::two_plan::StreamOuterPlan).cast::<c_void>()
        }
        None => ptr::null(),
    };
    let has_outer = !op_ptr.is_null();
    if allow_par {
        let st = unsafe {
            sift_rs_two_stream_par_new(
                f.plan,
                f.codes,
                f.coded,
                ts_serial_cb,
                ts_finish_fact_cb,
                ts_par_emit_cb,
                ts_par_emit_words_cb,
                arg,
                &raw mut f.rejected,
                f.fold,
                op_ptr,
                &mut f.par,
                f.err,
            )
        };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return false;
        }
    }
    if f.par.is_null() && has_outer {
        // SAFETY: computes outer batch size.
        let obytes = unsafe { sift_two_stream_outer_size(op_ptr) } as u64;
        if f.cell_bytes + obytes <= f.budget {
            // SAFETY: allocates Rust `StreamOuterBatch`.
            f.outer = unsafe { sift_two_stream_outer_new(op_ptr, 0) };
            f.cell_bytes += obytes;
            let mut pinfo = CStreamParPlanInfo::default();
            // SAFETY: reads `outer_disjoint` from `op_ptr`.
            unsafe { r3_pg_two_par_plan_info(f.plan, op_ptr, &mut pinfo) };
            // SAFETY: marks fold partials under `SIFT_HOST_TRY`.
            let st = unsafe { r3_pg_two_par_fold_partials(f.fold, pinfo.outer_disjoint, f.err) };
            if st != SiftStatus::Ok {
                f.cb_status = st;
                return false;
            }
        }
    }
    true
}

unsafe extern "C" fn ts_active_arms_cb(arg: *mut c_void, mask: u32) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    if mask != f.active_arms {
        if f.have_fact {
            f.finish_fact();
        }
        f.active_arms = mask;
    }
}

unsafe extern "C" fn ts_finish_scan_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    if f.cb_status == SiftStatus::Ok {
        // SAFETY: flushes `StreamParState`.
        let st = unsafe { sift_rs_two_stream_par_flush(f.par.cast(), true, f.err) };
        if st != SiftStatus::Ok {
            f.cb_status = st;
            return;
        }
    }
    if f.cb_status == SiftStatus::Ok && f.have_fact && !f.rejected {
        f.finish_fact();
    }
    if f.cb_status == SiftStatus::Ok && !f.outer.is_null() && !f.rejected {
        let mut ok = false;
        // SAFETY: emits final outer batch.
        let st = unsafe {
            sift_rs_two_stream_outer_emit(
                &mut f.outer_scratch,
                f.fold,
                f.outer.cast(),
                f.codes,
                &mut ok,
                f.err,
            )
        };
        if st != SiftStatus::Ok {
            f.cb_status = st;
        }
    }
}

unsafe extern "C" fn ts_cleanup_cb(arg: *mut c_void) -> u64 {
    // SAFETY: `arg` points to live `StreamFoldState`.
    let f = unsafe { &mut *arg.cast::<StreamFoldState>() };
    // SAFETY: reads parallel batch count before closing `f.par`.
    let batches = unsafe { sift_two_stream_par_batches(f.par.cast()) };
    // SAFETY: frees `f.outer` and closes `f.par`.
    unsafe {
        sift_two_stream_outer_free(f.outer.cast());
        sift_two_stream_par_close(f.par.cast());
    }
    f.outer = ptr::null_mut();
    f.par = ptr::null_mut();
    batches
}

unsafe extern "C" fn stream_scan_entry(
    plan: *const c_void,
    fold: *mut c_void,
    inputs: *const c_void,
    spine: *mut c_void,
    probe: *mut c_void,
    spine_keys: *const c_void,
    cov: *const c_void,
    complete: bool,
    cx: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = CStreamParPlanInfo::default();
    // SAFETY: reads plan metadata.
    unsafe { r3_pg_two_par_plan_info(plan, ptr::null(), &mut info) };
    let narms = info.narms as usize;
    let init_bytes = (narms * STREAM_INIT_CELLS * size_of::<StreamCell>()) as u64;
    if init_bytes > info.hash_mem_bytes {
        // SAFETY: `ok_out` is writable.
        unsafe {
            *ok_out = false;
        }
        return SiftStatus::Ok;
    }
    let active_arms = if narms == 32 {
        u32::MAX
    } else {
        (1u32 << narms) - 1
    };
    let mut state = Box::new(StreamFoldState {
        plan,
        info,
        par: ptr::null_mut(),
        outer_plan: None,
        outer: ptr::null_mut(),
        outer_fact: 0,
        outer_scratch: None,
        fold,
        inputs,
        spine,
        probe,
        spine_keys,
        last_spine: ptr::null_mut(),
        reuse_spine: false,
        probed_spine: false,
        codes: ptr::null_mut(),
        coded: 0,
        arms: (0..narms).map(|_| StreamArmCells::new()).collect(),
        active_arms,
        id: 0,
        budget: info.hash_mem_bytes,
        cell_bytes: init_bytes,
        have_fact: false,
        id_valid: false,
        rejected: false,
        err,
        cb_status: SiftStatus::Ok,
    });
    let ctx_ptr = (&raw mut *state).cast::<c_void>();
    crate::try_status!(unsafe {
        ts_scan_driver(
            plan.cast(),
            fold,
            spine,
            spine_keys,
            cov.cast(),
            complete,
            cx,
            ctx_ptr,
            ts_setup_par_cb,
            ts_batch_cb,
            ts_active_arms_cb,
            ts_finish_scan_cb,
            ts_cleanup_cb,
            &raw mut state.rejected,
            ok_out,
            err,
        )
    });
    if state.cb_status != SiftStatus::Ok {
        return state.cb_status;
    }
    // SAFETY: `ok_out` is writable.
    unsafe {
        *ok_out = !state.rejected;
    }
    SiftStatus::Ok
}

/// Live C-ABI cutover of `sift_two_stream_can_add`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_stream_can_add(
    arms: *mut c_void,
    id_attnos: *mut c_void,
    cand: *mut c_void,
    cand_id: i32,
    cx: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ts_can_add_inner(arms, id_attnos, cand, cand_id, cx, ok_out, err) }
}

/// Live C-ABI cutover of `sift_two_stream_cov`.
///
/// # Safety
/// All pointers must be valid (`spine`, `shared_hash`, `existing_fold`, `cov` may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_stream_cov(
    spec: *const c_void,
    inputs: *mut c_void,
    arms: *mut c_void,
    id_attnos: *mut c_void,
    dim: *mut c_void,
    spine: *mut c_void,
    fold_cx: *mut c_void,
    hash_cx: *mut c_void,
    cx: *mut c_void,
    desc: *mut c_void,
    shared_hash: *mut c_void,
    existing_fold: *mut c_void,
    cov: *const c_void,
    streamed: *mut i32,
    fold_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        ts_cov_inner(
            spec,
            inputs,
            arms,
            id_attnos,
            dim,
            spine,
            fold_cx,
            hash_cx,
            cx,
            desc,
            shared_hash,
            existing_fold,
            cov,
            streamed,
            stream_scan_entry,
            fold_out,
            err,
        )
    }
}

/// Direct live export of `sift_two_stream_explain`.
///
/// # Safety
/// `es` must be a valid `ExplainState *`.
pub unsafe fn sift_two_stream_explain(arms: i32, batches: u64, es: *mut c_void) {
    unsafe { t_pg_explain(arms, batches, es) };
}
