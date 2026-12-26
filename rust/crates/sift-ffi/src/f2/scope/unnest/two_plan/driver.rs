//! Rust-owned two-stream scan driver, `can_add`, `cov`, `fold_output`, `finalize_cell`,
//! `serial_rows`, `genkeys_prep`, and `first_row_id` (replaces `pg_two_stream.c` 100%!).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

pub(crate) use super::cov::{ts_can_add_inner, ts_cov_inner};

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec, SVEC_DICT32, SVEC_STRVIEW};
use crate::f2::scope::legacy_r3::{Datum, check_interrupts};
use crate::f2::scope::unnest::run::abi::sift_agg_genkeys_bytes;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::sift_f2_unnest_close;
use crate::f2::scope::unnest::run::rows::xtest_open_inner;
use crate::f2::scope::unnest::run::{
    unnest_batch_inner, unnest_open_run_inner, unnest_pull_end_inner,
};
use crate::f2::scope::unnest::two_outer::{
    CStreamParContResult, CStreamParValue, SIFT_AGG_MAX_KEYS,
};
use crate::f2::scope::unnest::two_par_fold::vec_valid_at;
use crate::f2::scope::unnest::two_plan::spine::{
    fsum_count_acc, fsum_value_acc, outer_datum_word, two_cov_find, two_stream_key,
    two_stream_word_datum,
};
use crate::f2::scope::unnest::two_plan::{
    STREAM_MAX_AGGS, StreamPlan, get_typbyval, sift_agg_genkeys_datum, sift_agg_genkeys_is,
    sift_agg_native_datum, t_pg_ast_meta, t_pg_genkeys_new, t_pg_genkeys_slice_apply,
    t_pg_slot_ops,
};
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::flip5_agg_exec::filter_eval::sift_clause_eval;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_aex_ffi::two_fold::{
    sift_rs_two_fold_set_stream_parallel_batches, sift_rs_two_fold_values,
};
use crate::r3_aex_ffi::two_hash::{sift_rs_two_hash_next, sift_rs_two_hash_probe};
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_core::sift_r3_rs_pull_begin;
use crate::r3_f2as_ffi::sink_ext_granule::sift_r3_rs_pull_next;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_fold_output(
    plan_raw: *const c_void,
    fold: *mut c_void,
    inputs: *const c_void,
    spine: *mut c_void,
    probe: *mut c_void,
    spine_keys: *const c_void,
    last_spine: *mut *mut c_void,
    reuse_spine: bool,
    probed_spine: *mut bool,
    arm_idx: i32,
    key: *const Datum,
    valid: u32,
    agg: *const Datum,
    agg_valid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let arm = &plan.arms[arm_idx as usize];
    let nkeys = unsafe { (*(*arm.state).spec).nkeys };
    let mut values = [0usize; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
    let mut nulls = [false; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
    for o in 0..plan.nout {
        let out = &arm.out[o];
        if !out.constant.is_null() {
            let mut ci = CUNodeInfo::default();
            unsafe { u_pg_node_unpack(out.constant, false, &mut ci) };
            values[o] = ci.val;
            nulls[o] = ci.b1;
        } else if out.slot < nkeys {
            let k = arm.key[out.slot as usize] as usize;
            nulls[o] = ((valid >> k) & 1) == 0;
            values[o] = if nulls[o] { 0 } else { unsafe { *key.add(k) } };
        } else {
            let j = (out.slot - nkeys) as usize;
            values[o] = unsafe { *agg.add(j) };
            nulls[o] = ((agg_valid >> j) & 1) == 0;
        }
    }
    if spine.is_null() {
        return unsafe {
            sift_rs_two_fold_values(
                fold.cast(),
                inputs.cast(),
                values.as_ptr(),
                nulls.as_ptr(),
                ptr::null_mut(),
                err,
            )
        };
    }
    let mut pvals: *mut usize = ptr::null_mut();
    let mut pnulls: *mut bool = ptr::null_mut();
    let nsk = if spine_keys.is_null() {
        0
    } else {
        unsafe { sift_r3_pg_list_len(spine_keys) }
    };
    if unsafe { *probed_spine } {
        let mut mk: *mut c_void = ptr::null_mut();
        crate::try_status!(unsafe {
            t_pg_slot_ops(
                ptr::null_mut(),
                probe,
                -1,
                &mut mk,
                &mut pvals,
                &mut pnulls,
                err,
            )
        });
        let mut same = true;
        for si in 0..nsk {
            let vn = unsafe { sift_r3_pg_list_nth(spine_keys, si) };
            let mut vi = CUNodeInfo::default();
            unsafe { u_pg_node_unpack(vn, false, &mut vi) };
            let i = (vi.i2 - 1) as usize;
            if unsafe { *pnulls.add(i) } != nulls[i]
                || (!nulls[i] && unsafe { *pvals.add(i) } != values[i])
            {
                same = false;
                break;
            }
        }
        if same {
            let ls = unsafe { *last_spine };
            if !ls.is_null() {
                return unsafe {
                    sift_rs_two_fold_values(
                        fold.cast(),
                        inputs.cast(),
                        values.as_ptr(),
                        nulls.as_ptr(),
                        ls,
                        err,
                    )
                };
            }
            return SiftStatus::Ok;
        }
    }
    let mut mk: *mut c_void = ptr::null_mut();
    crate::try_status!(unsafe {
        t_pg_slot_ops(
            ptr::null_mut(),
            probe,
            0,
            &mut mk,
            &mut pvals,
            &mut pnulls,
            err,
        )
    });
    for si in 0..nsk {
        let vn = unsafe { sift_r3_pg_list_nth(spine_keys, si) };
        let mut vi = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(vn, false, &mut vi) };
        let i = (vi.i2 - 1) as usize;
        unsafe {
            *pvals.add(i) = values[i];
            *pnulls.add(i) = nulls[i];
        }
    }
    crate::try_status!(unsafe {
        t_pg_slot_ops(
            ptr::null_mut(),
            probe,
            1,
            &mut mk,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    });
    crate::try_status!(unsafe { sift_rs_two_hash_probe(spine.cast(), probe, err) });
    let mut sp: *mut c_void = ptr::null_mut();
    crate::try_status!(unsafe { sift_rs_two_hash_next(spine.cast(), &mut sp, err) });
    unsafe {
        *last_spine = sp;
        *probed_spine = reuse_spine;
    }
    while !sp.is_null() {
        crate::try_status!(unsafe {
            sift_rs_two_fold_values(
                fold.cast(),
                inputs.cast(),
                values.as_ptr(),
                nulls.as_ptr(),
                sp,
                err,
            )
        });
        crate::try_status!(unsafe { sift_rs_two_hash_next(spine.cast(), &mut sp, err) });
        if !sp.is_null() {
            unsafe { *probed_spine = false };
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_emit_par_row(
    plan_raw: *const c_void,
    codes: *const c_void,
    coded: u32,
    row: u16,
    keys: *const *mut CSiftVec,
    words: *const i64,
    valid: u32,
    out: *mut Datum,
) {
    let spec = unsafe { (*plan_raw.cast::<StreamPlan>()).base_spec() };
    let mut m = valid;
    while m != 0 {
        let k = m.trailing_zeros() as usize;
        m &= m - 1;
        let t = unsafe { (*spec.key.add(k)).typid };
        let d = if !keys.is_null() {
            unsafe { two_stream_key(*keys.add(k), t, row, codes, coded, k) }
        } else {
            unsafe { two_stream_word_datum(*words.add(k), t, codes, coded, k) }
        };
        unsafe { *out.add(k) = d };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_finalize_cell(
    plan_raw: *const c_void,
    codes: *const c_void,
    coded: u32,
    cell_keys: *const Datum,
    cell_valid: u32,
    cell_acc: *const CAggAcc,
    for_outer: bool,
    row_out: *mut CStreamParContResult,
    agg_d: *mut Datum,
    agg_valid: *mut u32,
    key_d: *mut Datum,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let spec = unsafe { (*plan_raw.cast::<StreamPlan>()).base_spec() };
    let naggs = spec.naggs.max(0) as usize;
    if for_outer {
        let ro = unsafe { &mut *row_out };
        let mut m = cell_valid;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            m &= m - 1;
            let ck = unsafe { *cell_keys.add(k) };
            ro.key[k] = if ((coded >> k) & 1) != 0 {
                ck as i64
            } else {
                outer_datum_word(unsafe { (*spec.key.add(k)).typid }, ck)
            };
        }
        ro.agg_valid = 0;
        for j in 0..naggs {
            let avg = unsafe { (*spec.agg.add(j)).kind } == sift_abi::agg::SAGG_AVG;
            let acc = unsafe { &*cell_acc.add(j) };
            let n = if avg { fsum_count_acc(acc) } else { acc.n };
            if avg {
                let mut sum = 0.0f64;
                if n > 0 {
                    crate::try_status!(unsafe { fsum_value_acc(acc, &mut sum, err) });
                }
                ro.agg[j] = CStreamParValue {
                    avg: if n > 0 { (sum + 0.0) / (n as f64) } else { 0.0 },
                };
            } else {
                ro.agg[j] = CStreamParValue { count: n };
            }
            ro.agg_valid |= u32::from(!avg || n > 0) << j;
        }
    } else {
        let mut av = 0u32;
        for j in 0..naggs {
            let avg = unsafe { (*spec.agg.add(j)).kind } == sift_abi::agg::SAGG_AVG;
            let acc = unsafe { &*cell_acc.add(j) };
            let n = if avg { fsum_count_acc(acc) } else { acc.n };
            let d = if avg && n > 0 {
                let mut sum = 0.0f64;
                crate::try_status!(unsafe { fsum_value_acc(acc, &mut sum, err) });
                ((sum + 0.0) / (n as f64)).to_bits() as usize
            } else {
                n as usize
            };
            unsafe { *agg_d.add(j) = d };
            av |= u32::from(!avg || n > 0) << j;
        }
        unsafe { *agg_valid = av };
        let mut m = cell_valid;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            m &= m - 1;
            let ck = unsafe { *cell_keys.add(k) };
            let kd = if ((coded >> k) & 1) != 0 {
                unsafe { sift_agg_genkeys_datum(codes, k as c_int, ck as i64) }
            } else {
                ck
            };
            unsafe { *key_d.add(k) = kd };
        }
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_serial_rows(
    plan_raw: *const c_void,
    bs_raw: *const c_void,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    keep_in: *const u64,
    coded: u32,
    ctx: *mut c_void,
    row_cb: unsafe extern "C" fn(*mut c_void, *const Datum, u32, u32, *const f64) -> bool,
) {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let bs = unsafe { &*bs_raw.cast::<CSiftBatchSel>() };
    let spec = plan.base_spec();
    let naggs = spec.naggs.max(0) as usize;
    let nkeys = spec.nkeys.max(0) as usize;
    let mut eval = [[0u64; VEC_WORDS]; STREAM_MAX_AGGS];
    let keep_ptr: *const [u64; VEC_WORDS] = if keep_in.is_null() {
        let fvec_off = (2 * spec.naggs) as usize;
        for j in 0..naggs {
            if plan.filter[j].npred > 0 {
                unsafe {
                    sift_clause_eval(
                        &plan.filter[j],
                        args.add(fvec_off).cast(),
                        u32::from(bs.n_raw),
                        bs.mask.as_ptr(),
                        eval[j].as_mut_ptr(),
                    );
                }
            }
        }
        eval.as_ptr()
    } else {
        keep_in.cast()
    };
    let emit_row = |r: u16| -> bool {
        let mut key = [0usize; SIFT_AGG_MAX_KEYS];
        let mut score = [0.0f64; STREAM_MAX_AGGS];
        let mut valid = 0u32;
        let mut take = 0u32;
        for k in 0..nkeys {
            let kv = unsafe { &**keys.add(k) };
            if vec_valid_at(kv, r) {
                valid |= 1u32 << k;
                let t = if ((coded >> k) & 1) != 0 {
                    UN_OID_INT8
                } else {
                    unsafe { (*spec.key.add(k)).typid }
                };
                key[k] = unsafe { sift_agg_native_datum(kv, r, t, 0) };
            }
        }
        for j in 0..naggs {
            let f_ok = plan.filter[j].npred == 0
                || ((unsafe { (*keep_ptr.add(j))[(r >> 6) as usize] } >> (r & 63)) & 1) != 0;
            let ap = unsafe { *args.add(j) };
            let a_ok = ap.is_null() || vec_valid_at(unsafe { &*ap }, r);
            if f_ok && a_ok {
                take |= 1u32 << j;
                if unsafe { (*spec.agg.add(j)).kind } == sift_abi::agg::SAGG_AVG {
                    let fd = unsafe { sift_agg_native_datum(ap, r, UN_OID_FLOAT8, 0) };
                    score[j] = f64::from_bits(fd as u64);
                }
            }
        }
        unsafe { row_cb(ctx, key.as_ptr(), valid, take, score.as_ptr()) }
    };
    if bs.has_sel {
        for i in 0..usize::from(bs.n_active) {
            if !emit_row(bs.sel[i]) {
                break;
            }
        }
    } else if bs.all_active {
        for r in 0..bs.n_raw {
            if !emit_row(r) {
                break;
            }
        }
    } else {
        let words = usize::from(bs.n_raw).div_ceil(64);
        'outer: for w in 0..words {
            let mut bits = bs.mask[w];
            while bits != 0 {
                let b = bits.trailing_zeros() as u16;
                bits &= bits - 1;
                if !emit_row((w as u16) * 64 + b) {
                    break 'outer;
                }
            }
        }
    }
}

pub(crate) unsafe fn ts_genkeys_prep(
    codes: *mut c_void,
    budget: u64,
    bs: *const c_void,
    keys: *const *mut CSiftVec,
    keys_out: *mut *const *mut CSiftVec,
    rej: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bytes = unsafe { sift_agg_genkeys_bytes(codes) };
    unsafe {
        *rej = false;
        *keys_out = keys;
    }
    if bytes >= budget {
        unsafe { *rej = true };
        return SiftStatus::Ok;
    }
    let mut ok = false;
    crate::try_status!(unsafe {
        t_pg_genkeys_slice_apply(
            codes,
            budget - bytes,
            bs.cast(),
            keys,
            keys_out,
            &mut ok,
            err,
        )
    });
    if !ok || unsafe { sift_agg_genkeys_bytes(codes) } > budget {
        unsafe { *rej = true };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn ts_first_row_id(
    plan_raw: *const c_void,
    bs_raw: *const c_void,
    keys: *const *mut CSiftVec,
    coded: u32,
    has_row: *mut bool,
    id_valid: *mut bool,
    id_out: *mut Datum,
) {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let bs = unsafe { &*bs_raw.cast::<CSiftBatchSel>() };
    let first_r = if bs.has_sel {
        (bs.n_active > 0).then(|| bs.sel[0])
    } else if bs.all_active {
        (bs.n_raw > 0).then_some(0u16)
    } else {
        let words = usize::from(bs.n_raw).div_ceil(64);
        let mut found = None;
        for w in 0..words {
            if bs.mask[w] != 0 {
                found = Some((w as u16) * 64 + bs.mask[w].trailing_zeros() as u16);
                break;
            }
        }
        found
    };
    unsafe { *has_row = first_r.is_some() };
    if let Some(r) = first_r {
        let id = plan.base().id as usize;
        let spec = plan.base_spec();
        let typid = if ((coded >> id) & 1) != 0 {
            UN_OID_INT8
        } else {
            unsafe { (*spec.key.add(id)).typid }
        };
        let kv = unsafe { &**keys.add(id) };
        let v = vec_valid_at(kv, r);
        unsafe {
            *id_valid = v;
            *id_out = if v {
                sift_agg_native_datum(kv, r, typid, 0)
            } else {
                0
            };
        }
    }
}

unsafe fn stable_spine_keys(plan: &StreamPlan, spine_keys: *const c_void, coded: u32) -> bool {
    if spine_keys.is_null() {
        return true;
    }
    let n = unsafe { sift_r3_pg_list_len(spine_keys) };
    for i in 0..n {
        let vn = unsafe { sift_r3_pg_list_nth(spine_keys, i) };
        let mut vi = CUNodeInfo::default();
        unsafe { u_pg_node_unpack(vn, false, &mut vi) };
        if unsafe { get_typbyval(vi.oid) } {
            continue;
        }
        let att = (vi.i2 - 1) as usize;
        for arm in &plan.arms {
            let out = &arm.out[att];
            let arm_nkeys = unsafe { (*(*arm.state).spec).nkeys };
            if out.constant.is_null()
                && (out.slot >= arm_nkeys || ((coded >> arm.key[out.slot as usize]) & 1) == 0)
            {
                return false;
            }
        }
    }
    true
}

unsafe extern "C" fn stream_cov_gran_skip(arg: *mut c_void, offer: *const c_void) -> bool {
    let cov = arg.cast::<CSiftTwoCoverage>();
    let o = unsafe { &*offer.cast::<CSiftF2GranOffer>() };
    let pgen = unsafe { crate::f2e_f2agg_ffi::abi_readers::desc_part_gen(o.desc.cast()) };
    let e = unsafe { two_cov_find(cov, pgen, o.g) };
    if e.is_null() {
        return false;
    }
    let er = unsafe { &*e };
    let all = unsafe { (*cov).all_arms_mask };
    er.whole_granule && (er.arm_mask & all) == all
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn ts_scan_driver(
    plan_raw: *const c_void,
    fold: *mut c_void,
    spine: *mut c_void,
    spine_keys: *const c_void,
    cov_raw: *const c_void,
    complete: bool,
    cx: *mut c_void,
    ctx: *mut c_void,
    setup_par: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, bool, bool, bool) -> bool,
    batch_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
    ),
    active_arms_cb: unsafe extern "C" fn(*mut c_void, u32),
    finish_cb: unsafe extern "C" fn(*mut c_void),
    cleanup_cb: unsafe extern "C" fn(*mut c_void) -> u64,
    rejected_ptr: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let plan = unsafe { &*plan_raw.cast::<StreamPlan>() };
    let ast_p = plan.base().state;
    let ast = unsafe { &mut *ast_p };
    let src = unsafe { &*ast.sources };
    let scan_cx = unsafe { sift_f2agg_mcxt_create(cx, c"sift two streaming scan".as_ptr(), err) };
    if scan_cx.is_null() {
        return status_from_err(err);
    }
    let old_cx = unsafe { u_pg_mcxt_ctx(scan_cx, 2) };
    let mut codes: *mut c_void = ptr::null_mut();
    let mut st = unsafe { t_pg_genkeys_new(scan_cx, ast.spec, &mut codes, err) };
    if st != SiftStatus::Ok {
        unsafe {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
        }
        return st;
    }
    let mut coded = 0u32;
    let base_nkeys = unsafe { (*ast.spec).nkeys.max(0) as usize };
    if !codes.is_null() {
        for k in 0..base_nkeys {
            if unsafe { sift_agg_genkeys_is(codes, k as c_int) } {
                coded |= 1u32 << k;
            }
        }
    }
    let mut spec_copy: CSiftAggSpec = unsafe { *src.spec };
    let mut x_copy: CSiftAggExt = unsafe { *spec_copy.ext };
    x_copy.resid = plan.resid;
    spec_copy.ext = &raw mut x_copy;
    let mut keys = src.keys;
    let mut nkeys = src.nkeys;
    let mut in_keys_max = 0i32;
    let snap = unsafe { t_pg_ast_meta(ast_p, ptr::null_mut(), ptr::null_mut(), &mut in_keys_max) };
    if !ast.star.is_null() && !src.index.is_null() {
        st = unsafe {
            u_pg_star_scan_keys(
                ast.star,
                src.index,
                keys,
                0,
                in_keys_max,
                &mut keys,
                &mut nkeys,
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe {
                u_pg_mcxt_ctx(old_cx, 2);
                MemoryContextDelete(scan_cx);
            }
            return st;
        }
    }
    let u_raw = unsafe {
        u_pg_alloc(
            scan_cx,
            ptr::null_mut(),
            0,
            size_of::<CUnRun>(),
            64,
            true,
            err,
        )
    };
    if u_raw.is_null() {
        unsafe {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
        }
        return status_from_err(err);
    }
    let u = unsafe { &mut *u_raw.cast::<CUnRun>() };
    st = unsafe {
        unnest_open_run_inner(
            u,
            &spec_copy,
            ptr::null_mut(),
            ptr::null_mut(),
            src.heap,
            src.index,
            keys,
            nkeys,
            snap,
            &mut ast.stats,
            ast.star,
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
        }
        return st;
    }
    let cov = cov_raw.cast::<CSiftTwoCoverage>();
    if !cov.is_null() {
        let cr = unsafe { &*cov };
        u.two_cov = cov;
        u.cov_date_col = -1;
        let mut need_date = false;
        for i in 0..(cr.nentries.max(0) as usize) {
            let e = unsafe { &*cr.entries.add(i) };
            if !e.whole_granule && e.nmonths > 0 {
                need_date = true;
                break;
            }
        }
        if need_date {
            for i in 0..(u.ncols as usize) {
                let c = unsafe { &*u.cols.add(i) };
                if c.leaf == cr.date_leaf && !c.month && !c.json && c.mask == 0 {
                    u.cov_date_col = i as c_int;
                    break;
                }
            }
            if u.cov_date_col < 0 {
                unsafe { *rejected_ptr = true };
            }
        }
        u.ps.gran_sink = Some(stream_cov_gran_skip);
        u.ps.gran_arg = cov.cast_mut().cast();
    }
    if !unsafe { *rejected_ptr } && !u.where_empty {
        let ust = &u.st[0];
        let grp = unsafe { &mut *u.ps.group };
        let el0 = unsafe { &*ust.el };
        for c in 0..(grp.nchild.max(0) as usize) {
            let cs = ust.child_slot[c] as usize;
            if grp.child[c].vec_type == SVEC_STRVIEW && el0.col_valid_type[cs] == 0 {
                grp.child[c].vec_type = SVEC_DICT32;
            }
        }
        u.stream_rejected = rejected_ptr;
        unsafe {
            (*u.pipe).sink = batch_cb as *const c_void;
            (*u.pipe).sink_arg = ctx;
        }
        u.ps.router = src.router;
        unsafe { xtest_open_inner(u) };
        st = unsafe { sift_r3_rs_pull_begin(u.host, u.snap, &u.ps, &mut u.pull, err) };
        if st == SiftStatus::Ok {
            let reuse = !spine.is_null() && unsafe { stable_spine_keys(plan, spine_keys, coded) };
            let allow_par = cov.is_null() || !unsafe { (*cov).partial_arms };
            let disj = complete && src.router.is_null();
            if unsafe { setup_par(ctx, codes, coded, reuse, allow_par, disj) } {
                while st == SiftStatus::Ok && !unsafe { *rejected_ptr } {
                    let mut b_ptr: *const CSiftF2ExtBatch = ptr::null();
                    st = unsafe { sift_r3_rs_pull_next(u.pull, &mut b_ptr, err) };
                    if st != SiftStatus::Ok || b_ptr.is_null() {
                        break;
                    }
                    if let Err(ist) = check_interrupts(err) {
                        st = ist;
                        break;
                    }
                    let b = unsafe { &*b_ptr };
                    if !cov.is_null() && unsafe { (*cov).partial_arms } {
                        let cr = unsafe { &*cov };
                        let mut mask = cr.all_arms_mask;
                        if !b.part.is_null() {
                            let pgen = unsafe {
                                (*b.part
                                    .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>())
                                .hdr
                                .part_gen
                            };
                            let e = unsafe { two_cov_find(cov, pgen, b.granule) };
                            if !e.is_null() && unsafe { (*e).whole_granule } {
                                mask &= !unsafe { (*e).arm_mask };
                            }
                        }
                        if mask == 0 {
                            continue;
                        }
                        unsafe { active_arms_cb(ctx, mask) };
                    }
                    st = unsafe { unnest_batch_inner(u, b, err) };
                }
                if st == SiftStatus::Ok {
                    unsafe { finish_cb(ctx) };
                }
                let par_batches = unsafe { cleanup_cb(ctx) };
                unsafe { sift_rs_two_fold_set_stream_parallel_batches(fold.cast(), par_batches) };
            }
            let pe_st = unsafe { unnest_pull_end_inner(u, err) };
            if st == SiftStatus::Ok {
                st = pe_st;
            }
        }
    }
    unsafe {
        sift_f2_unnest_close(u_raw);
        u_pg_mcxt_ctx(old_cx, 2);
        MemoryContextDelete(scan_cx);
        *ok_out = !*rejected_ptr;
    }
    st
}
