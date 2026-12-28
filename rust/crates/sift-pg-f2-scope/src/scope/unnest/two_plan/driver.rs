pub(crate) use super::cov::{TsCovInnerArgs, ts_can_add_inner, ts_cov_inner};
use crate::f2::scope::common::{Datum, check_interrupts};
use crate::f2::scope::unnest::run::abi::sift_agg_genkeys_bytes;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::sift_f2_unnest_close;
use crate::f2::scope::unnest::run::rows::xtest_open_inner;
use crate::f2::scope::unnest::run::{
    UnnestOpenRunInnerArgs, unnest_batch_inner, unnest_open_run_inner, unnest_pull_end_inner,
};
use crate::f2::scope::unnest::two::outer::{
    CStreamParContResult, CStreamParValue, SIFT_AGG_MAX_KEYS,
};
use crate::f2::scope::unnest::two::par_fold::vec_valid_at;
use crate::f2::scope::unnest::two_plan::spine::{
    fsum_count_acc, fsum_value_acc, outer_datum_word, two_cov_find, two_stream_key,
    two_stream_word_datum,
};
use crate::f2::scope::unnest::two_plan::{
    STREAM_MAX_AGGS, StreamPlan, get_typbyval, sift_agg_genkeys_datum, sift_agg_genkeys_is,
    sift_agg_native_datum, t_pg_ast_meta, t_pg_genkeys_new, t_pg_genkeys_slice_apply,
    t_pg_slot_ops,
};
use crate::host::sift_two_fold_set_stream_parallel_batches as sift_rs_two_fold_set_stream_parallel_batches;
use crate::host::{
    sift_clause_eval, sift_r3_rs_pull_begin, sift_r3_rs_pull_next, sift_rs_two_fold_values,
    sift_rs_two_hash_next, sift_rs_two_hash_probe,
};
use crate::shared::{CSiftAggExt, CSiftAggSpec, CSiftBatchSel, CSiftF2GranOffer, CSiftVec};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CAggAcc;
use sift_vec::VEC_WORDS;
pub(crate) struct TsFoldOutputArgs<'a0, 'a1> {
    pub(crate) plan_raw: *const StreamPlan,
    pub(crate) fold: *mut c_void,
    pub(crate) inputs: *const c_void,
    pub(crate) spine: *mut c_void,
    pub(crate) probe: *mut c_void,
    pub(crate) spine_keys: *const sift_abi::PgList,
    pub(crate) last_spine: &'a0 mut *mut c_void,
    pub(crate) reuse_spine: bool,
    pub(crate) probed_spine: &'a1 mut bool,
    pub(crate) arm_idx: i32,
    pub(crate) key: *const Datum,
    pub(crate) valid: u32,
    pub(crate) agg: *const Datum,
    pub(crate) agg_valid: u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn ts_fold_output(
    TsFoldOutputArgs {
        plan_raw,
        fold,
        inputs,
        spine,
        probe,
        spine_keys,
        last_spine,
        reuse_spine,
        probed_spine,
        arm_idx,
        key,
        valid,
        agg,
        agg_valid,
        err,
    }: TsFoldOutputArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let plan = &*plan_raw;
        let arm = &plan.arms[arm_idx as usize];
        let nkeys = (*(*arm.state).spec).nkeys;
        let mut values = [0usize; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
        let mut nulls = [false; SIFT_AGG_MAX_KEYS + STREAM_MAX_AGGS];
        for o in 0..plan.nout {
            let out = &arm.out[o];
            if !out.constant.is_null() {
                let mut ci = CUNodeInfo::default();
                u_pg_node_unpack(out.constant.cast(), false, &mut ci);
                values[o] = ci.val;
                nulls[o] = ci.b1;
            } else if out.slot < nkeys {
                let k = arm.key[out.slot as usize] as usize;
                nulls[o] = ((valid >> k) & 1) == 0;
                values[o] = if nulls[o] { 0 } else { *key.add(k) };
            } else {
                let j = (out.slot - nkeys) as usize;
                values[o] = *agg.add(j);
                nulls[o] = ((agg_valid >> j) & 1) == 0;
            }
        }
        if spine.is_null() {
            return sift_rs_two_fold_values(
                fold.cast(),
                inputs.cast(),
                values.as_ptr(),
                nulls.as_ptr(),
                ptr::null_mut(),
                err,
            );
        }
        let (mut pvals, mut pnulls) = (ptr::null_mut(), ptr::null_mut());
        let nsk = if spine_keys.is_null() {
            0
        } else {
            sift_r3_pg_list_len(spine_keys)
        };
        if *probed_spine {
            let mut mk = ptr::null_mut();
            crate::try_status!(t_pg_slot_ops(
                ptr::null_mut(),
                probe,
                -1,
                &mut mk,
                &mut pvals,
                &mut pnulls,
                err,
            ));
            let mut same = true;
            for si in 0..nsk {
                let vn = sift_r3_pg_list_nth(spine_keys, si);
                let mut vi = CUNodeInfo::default();
                u_pg_node_unpack(vn, false, &mut vi);
                let i = (vi.i2 - 1) as usize;
                if *pnulls.add(i) != nulls[i] || (!nulls[i] && *pvals.add(i) != values[i]) {
                    same = false;
                    break;
                }
            }
            if same {
                let ls = *last_spine;
                if !ls.is_null() {
                    return sift_rs_two_fold_values(
                        fold.cast(),
                        inputs.cast(),
                        values.as_ptr(),
                        nulls.as_ptr(),
                        ls,
                        err,
                    );
                }
                return SiftStatus::Ok;
            }
        }
        let mut mk = ptr::null_mut();
        crate::try_status!(t_pg_slot_ops(
            ptr::null_mut(),
            probe,
            0,
            &mut mk,
            &mut pvals,
            &mut pnulls,
            err,
        ));
        for si in 0..nsk {
            let vn = sift_r3_pg_list_nth(spine_keys, si);
            let mut vi = CUNodeInfo::default();
            u_pg_node_unpack(vn, false, &mut vi);
            let i = (vi.i2 - 1) as usize;
            *pvals.add(i) = values[i];
            *pnulls.add(i) = nulls[i];
        }
        crate::try_status!(t_pg_slot_ops(
            ptr::null_mut(),
            probe,
            1,
            &mut mk,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        ));
        crate::try_status!(sift_rs_two_hash_probe(spine.cast(), probe.cast(), err));
        let mut sp = ptr::null_mut();
        crate::try_status!(sift_rs_two_hash_next(spine.cast(), &mut sp, err));
        *last_spine = sp.cast();
        *probed_spine = reuse_spine;
        while !sp.is_null() {
            crate::try_status!(sift_rs_two_fold_values(
                fold.cast(),
                inputs.cast(),
                values.as_ptr(),
                nulls.as_ptr(),
                sp.cast(),
                err,
            ));
            crate::try_status!(sift_rs_two_hash_next(spine.cast(), &mut sp, err));
            if !sp.is_null() {
                *probed_spine = false;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) struct TsEmitParRowArgs {
    pub(crate) plan_raw: *const StreamPlan,
    pub(crate) codes: *const c_void,
    pub(crate) coded: u32,
    pub(crate) row: u16,
    pub(crate) keys: *const *mut CSiftVec,
    pub(crate) words: *const i64,
    pub(crate) valid: u32,
    pub(crate) out: *mut Datum,
}
pub(crate) unsafe fn ts_emit_par_row(
    TsEmitParRowArgs {
        plan_raw,
        codes,
        coded,
        row,
        keys,
        words,
        valid,
        out,
    }: TsEmitParRowArgs,
) {
    unsafe {
        let spec = (*plan_raw).base_spec();
        let mut m = valid;
        while m != 0 {
            let k = m.trailing_zeros() as usize;
            m &= m - 1;
            let t = (*spec.key.add(k)).typid;
            let d = if !keys.is_null() {
                two_stream_key(*keys.add(k), t, row, codes, coded, k)
            } else {
                two_stream_word_datum(*words.add(k), t, codes, coded, k)
            };
            *out.add(k) = d;
        }
    }
}
pub(crate) struct TsFinalizeCellArgs {
    pub(crate) plan_raw: *const StreamPlan,
    pub(crate) codes: *const c_void,
    pub(crate) coded: u32,
    pub(crate) cell_keys: *const Datum,
    pub(crate) cell_valid: u32,
    pub(crate) cell_acc: *const CAggAcc,
    pub(crate) for_outer: bool,
    pub(crate) row_out: *mut CStreamParContResult,
    pub(crate) agg_d: *mut Datum,
    pub(crate) agg_valid: *mut u32,
    pub(crate) key_d: *mut Datum,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn ts_finalize_cell(
    TsFinalizeCellArgs {
        plan_raw,
        codes,
        coded,
        cell_keys,
        cell_valid,
        cell_acc,
        for_outer,
        row_out,
        agg_d,
        agg_valid,
        key_d,
        err,
    }: TsFinalizeCellArgs,
) -> SiftStatus {
    unsafe {
        let spec = (*plan_raw).base_spec();
        let naggs = spec.naggs.max(0) as usize;
        if for_outer {
            let ro = &mut *row_out;
            let mut m = cell_valid;
            while m != 0 {
                let k = m.trailing_zeros() as usize;
                m &= m - 1;
                let ck = *cell_keys.add(k);
                ro.key[k] = if ((coded >> k) & 1) != 0 {
                    ck as i64
                } else {
                    outer_datum_word((*spec.key.add(k)).typid, ck)
                };
            }
            ro.agg_valid = 0;
            for j in 0..naggs {
                let avg = (*spec.agg.add(j)).kind == sift_abi::agg::SAGG_AVG;
                let acc = &*cell_acc.add(j);
                let n = if avg { fsum_count_acc(acc) } else { acc.n };
                if avg {
                    let mut sum = 0.0f64;
                    if n > 0 {
                        crate::try_status!(fsum_value_acc(acc, &mut sum, err));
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
                let avg = (*spec.agg.add(j)).kind == sift_abi::agg::SAGG_AVG;
                let acc = &*cell_acc.add(j);
                let n = if avg { fsum_count_acc(acc) } else { acc.n };
                let d = if avg && n > 0 {
                    let mut sum = 0.0f64;
                    crate::try_status!(fsum_value_acc(acc, &mut sum, err));
                    ((sum + 0.0) / (n as f64)).to_bits() as usize
                } else {
                    n as usize
                };
                *agg_d.add(j) = d;
                av |= u32::from(!avg || n > 0) << j;
            }
            *agg_valid = av;
            let mut m = cell_valid;
            while m != 0 {
                let k = m.trailing_zeros() as usize;
                m &= m - 1;
                let ck = *cell_keys.add(k);
                let kd = if ((coded >> k) & 1) != 0 {
                    sift_agg_genkeys_datum(codes, k as c_int, ck as i64)
                } else {
                    ck
                };
                *key_d.add(k) = kd;
            }
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn ts_serial_rows(
    plan_raw: *const StreamPlan,
    bs_raw: *const CSiftBatchSel,
    keys: *const *mut CSiftVec,
    args: *const *mut CSiftVec,
    keep_in: *const u64,
    coded: u32,
    mut row_cb: impl FnMut(&[Datum; SIFT_AGG_MAX_KEYS], u32, u32, &[f64; STREAM_MAX_AGGS]) -> bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (plan, bs) = (&*plan_raw, &*bs_raw);
        let spec = plan.base_spec();
        let naggs = spec.naggs.max(0) as usize;
        let nkeys = spec.nkeys.max(0) as usize;
        let mut eval = [[0u64; VEC_WORDS]; STREAM_MAX_AGGS];
        let keep_ptr: *const [u64; VEC_WORDS] = if keep_in.is_null() {
            let fvec_off = (2 * spec.naggs) as usize;
            for j in 0..naggs {
                if plan.filter[j].npred > 0 {
                    sift_clause_eval(
                        &plan.filter[j],
                        args.add(fvec_off),
                        u32::from(bs.n_raw),
                        bs.mask.as_ptr(),
                        eval[j].as_mut_ptr(),
                    );
                }
            }
            eval.as_ptr()
        } else {
            keep_in.cast()
        };
        let mut emit_row = |r: u16| -> Result<bool, sift_host::SiftError> {
            let mut key = [0usize; SIFT_AGG_MAX_KEYS];
            let mut score = [0.0f64; STREAM_MAX_AGGS];
            let (mut valid, mut take) = (0u32, 0u32);
            for k in 0..nkeys {
                let kv = &**keys.add(k);
                if vec_valid_at(kv, r) {
                    valid |= 1u32 << k;
                    let t = if ((coded >> k) & 1) != 0 {
                        UN_OID_INT8
                    } else {
                        (*spec.key.add(k)).typid
                    };
                    key[k] = crate::host::native_datum_res(kv, r, t, 0)?;
                }
            }
            for j in 0..naggs {
                let f_ok = plan.filter[j].npred == 0
                    || (((*keep_ptr.add(j))[(r >> 6) as usize] >> (r & 63)) & 1) != 0;
                let ap = *args.add(j);
                let a_ok = ap.is_null() || vec_valid_at(&*ap, r);
                if f_ok && a_ok {
                    take |= 1u32 << j;
                    if (*spec.agg.add(j)).kind == sift_abi::agg::SAGG_AVG {
                        let bits = crate::host::native_datum_res(&*ap, r, UN_OID_FLOAT8, 0)?;
                        score[j] = f64::from_bits(bits as u64);
                    }
                }
            }
            Ok(row_cb(&key, valid, take, &score))
        };
        if bs.has_sel {
            for i in 0..usize::from(bs.n_active) {
                if !emit_row(bs.sel[i])? {
                    break;
                }
            }
        } else if bs.all_active {
            for r in 0..bs.n_raw {
                if !emit_row(r)? {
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
                    if !emit_row((w as u16) * 64 + b)? {
                        break 'outer;
                    }
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn ts_genkeys_prep(
    codes: *mut c_void,
    budget: u64,
    bs: *const c_void,
    keys: *const *mut CSiftVec,
    keys_out: &mut *const *mut CSiftVec,
    rej: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let bytes = sift_agg_genkeys_bytes(codes);
        *rej = false;
        *keys_out = keys;
        if bytes >= budget {
            *rej = true;
            return SiftStatus::Ok;
        }
        let mut ok = false;
        crate::try_status!(t_pg_genkeys_slice_apply(
            codes,
            budget - bytes,
            bs.cast(),
            keys,
            keys_out,
            &mut ok,
            err,
        ));
        if !ok || { sift_agg_genkeys_bytes(codes) } > budget {
            *rej = true;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn ts_first_row_id(
    plan_raw: *const StreamPlan,
    bs_raw: *const CSiftBatchSel,
    keys: *const *mut CSiftVec,
    coded: u32,
    has_row: &mut bool,
    id_valid: &mut bool,
    id_out: &mut Datum,
) {
    unsafe {
        let (plan, bs) = (&*plan_raw, &*bs_raw);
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
        *has_row = first_r.is_some();
        if let Some(r) = first_r {
            let id = plan.base().id as usize;
            let spec = plan.base_spec();
            let typid = if ((coded >> id) & 1) != 0 {
                UN_OID_INT8
            } else {
                (*spec.key.add(id)).typid
            };
            let kv = &**keys.add(id);
            let v = vec_valid_at(kv, r);
            *id_valid = v;
            *id_out = if v {
                sift_agg_native_datum(kv, r, typid, 0)
            } else {
                0
            };
        }
    }
}
unsafe fn stable_spine_keys(
    plan: &StreamPlan,
    spine_keys: *const sift_abi::PgList,
    coded: u32,
) -> bool {
    unsafe {
        if spine_keys.is_null() {
            return true;
        }
        let n = sift_r3_pg_list_len(spine_keys);
        for i in 0..n {
            let vn = sift_r3_pg_list_nth(spine_keys, i);
            let mut vi = CUNodeInfo::default();
            u_pg_node_unpack(vn, false, &mut vi);
            if get_typbyval(vi.oid) {
                continue;
            }
            let att = (vi.i2 - 1) as usize;
            for arm in &plan.arms {
                let out = &arm.out[att];
                let arm_nkeys = (*(*arm.state).spec).nkeys;
                if out.constant.is_null()
                    && (out.slot >= arm_nkeys || ((coded >> arm.key[out.slot as usize]) & 1) == 0)
                {
                    return false;
                }
            }
        }
        true
    }
}
unsafe extern "C" fn stream_cov_gran_skip(
    arg: *mut c_void,
    offer: *const sift_abi::handles::SiftF2GranOffer,
) -> bool {
    unsafe {
        let cov = arg.cast::<CUnnestCoverage>();
        let o = &*offer.cast::<CSiftF2GranOffer>();
        let pgen = crate::host::desc_part_gen(o.desc.cast());
        let e = two_cov_find(cov, pgen, o.g);
        if e.is_null() {
            return false;
        }
        let (er, all) = (&*e, (*cov).all_arms_mask);
        er.whole_granule && (er.arm_mask & all) == all
    }
}
pub(crate) struct TsScanDriverArgs {
    pub(crate) plan_raw: *const StreamPlan,
    pub(crate) fold: *mut c_void,
    pub(crate) spine: *mut c_void,
    pub(crate) spine_keys: *const sift_abi::PgList,
    pub(crate) cov_raw: *const CUnnestCoverage,
    pub(crate) complete: bool,
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) ctx: *mut c_void,
    pub(crate) setup_par: unsafe fn(*mut c_void, *mut c_void, u32, bool, bool, bool) -> bool,
    pub(crate) batch_cb: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const *mut CSiftVec,
        *const *mut CSiftVec,
    ),
    pub(crate) active_arms_cb: unsafe fn(*mut c_void, u32),
    pub(crate) finish_cb: unsafe fn(*mut c_void),
    pub(crate) cleanup_cb: unsafe fn(*mut c_void) -> u64,
    pub(crate) rejected_ptr: *mut bool,
    pub(crate) ok_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn ts_scan_driver(
    TsScanDriverArgs {
        plan_raw,
        fold,
        spine,
        spine_keys,
        cov_raw,
        complete,
        cx,
        ctx,
        setup_par,
        batch_cb,
        active_arms_cb,
        finish_cb,
        cleanup_cb,
        rejected_ptr,
        ok_out,
        err,
    }: TsScanDriverArgs,
) -> SiftStatus {
    unsafe {
        let plan = &*plan_raw;
        let ast_p = plan.base().state;
        let ast = &mut *ast_p;
        let src = &*ast.sources;
        let scan_cx = sift_f2agg_mcxt_create(cx, c"sift two streaming scan".as_ptr(), err);
        if scan_cx.is_null() {
            return status_from_err(err);
        }
        let old_cx = u_pg_mcxt_ctx(scan_cx, 2);
        let mut codes = ptr::null_mut();
        let mut st = t_pg_genkeys_new(scan_cx, ast.spec, &mut codes, err);
        if st != SiftStatus::Ok {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
            return st;
        }
        let mut coded = 0u32;
        let base_nkeys = (*ast.spec).nkeys.max(0) as usize;
        if !codes.is_null() {
            for k in 0..base_nkeys {
                if sift_agg_genkeys_is(codes.cast(), k as c_int) {
                    coded |= 1u32 << k;
                }
            }
        }
        let mut spec_copy: CSiftAggSpec = *src.spec;
        let mut x_copy: CSiftAggExt = *spec_copy.ext;
        x_copy.resid = plan.resid.cast();
        spec_copy.ext = &raw mut x_copy;
        let (mut keys, mut nkeys, mut in_keys_max) = (src.keys, src.nkeys, 0i32);
        let snap = t_pg_ast_meta(ast_p, ptr::null_mut(), ptr::null_mut(), &mut in_keys_max);
        if !ast.star.is_null() && !src.index.is_null() {
            st = u_pg_star_scan_keys(UPgStarScanKeysArgs {
                star: ast.star,
                index: src.index,
                base: keys,
                nbase: 0,
                max_vals: in_keys_max,
                out: &mut keys,
                n_out: &mut nkeys,
                err,
            });
            if st != SiftStatus::Ok {
                u_pg_mcxt_ctx(old_cx, 2);
                MemoryContextDelete(scan_cx);
                return st;
            }
        }
        let u_raw = u_pg_alloc(
            scan_cx,
            ptr::null_mut(),
            0,
            size_of::<CUnRun>(),
            64,
            true,
            err,
        );
        if u_raw.is_null() {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
            return status_from_err(err);
        }
        let u = &mut *u_raw.cast::<CUnRun>();
        st = unnest_open_run_inner(UnnestOpenRunInnerArgs {
            u,
            spec_p: &spec_copy,
            g: ptr::null_mut(),
            rows: ptr::null_mut(),
            heap: src.heap,
            index: src.index,
            keys,
            nkeys,
            snap,
            stats: &mut ast.stats,
            star: ast.star,
            err,
        });
        if st != SiftStatus::Ok {
            u_pg_mcxt_ctx(old_cx, 2);
            MemoryContextDelete(scan_cx);
            return st;
        }
        let cov = cov_raw;
        if !cov.is_null() {
            let cr = &*cov;
            u.two_cov = cov;
            u.cov_date_col = -1;
            let mut need_date = false;
            for e in sift_pg_base::guard::opt_slice(cr.entries, cr.nentries.max(0) as usize) {
                if !e.whole_granule && e.nmonths > 0 {
                    need_date = true;
                    break;
                }
            }
            if need_date {
                for (i, c) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize)
                    .iter()
                    .enumerate()
                {
                    if c.leaf == cr.date_leaf && !c.month && !c.json && c.mask == 0 {
                        u.cov_date_col = i as c_int;
                        break;
                    }
                }
                if u.cov_date_col < 0 {
                    *rejected_ptr = true;
                }
            }
            u.ps.gran_sink = Some(stream_cov_gran_skip);
            u.ps.gran_arg = cov.cast_mut().cast();
        }
        if !*rejected_ptr && !u.where_empty {
            let ust = &u.st[0];
            let (grp, el0) = (&mut *u.ps.group, &*ust.el);
            for c in 0..(grp.nchild.max(0) as usize) {
                let cs = ust.child_slot[c] as usize;
                if grp.child[c].vec_type == SVEC_STRVIEW && el0.col_valid_type[cs] == 0 {
                    grp.child[c].vec_type = SVEC_DICT32;
                }
            }
            u.stream_rejected = rejected_ptr;
            {
                (*u.pipe).sink = (batch_cb as *const u8).cast();
                (*u.pipe).sink_arg = ctx;
            }
            u.ps.router = src.router.cast();
            xtest_open_inner(u);
            st = sift_r3_rs_pull_begin(u.host.cast(), u.snap, &u.ps, &mut u.pull, err);
            if st == SiftStatus::Ok {
                let reuse = !spine.is_null() && stable_spine_keys(plan, spine_keys, coded);
                let allow_par = cov.is_null() || !(*cov).partial_arms;
                let disj = complete && src.router.is_null();
                if setup_par(ctx, codes, coded, reuse, allow_par, disj) {
                    while st == SiftStatus::Ok && !*rejected_ptr {
                        let mut b_ptr = ptr::null();
                        st = sift_r3_rs_pull_next(u.pull, &mut b_ptr, err);
                        if st != SiftStatus::Ok || b_ptr.is_null() {
                            break;
                        }
                        if let Err(ist) = check_interrupts(err) {
                            st = ist;
                            break;
                        }
                        let b = &*b_ptr;
                        if !cov.is_null() && (*cov).partial_arms {
                            let cr = &*cov;
                            let mut mask = cr.all_arms_mask;
                            if !b.part.is_null() {
                                let pgen = (*b.part).part_gen;
                                let e = two_cov_find(cov, pgen, b.granule);
                                if !e.is_null() && (*e).whole_granule {
                                    mask &= !(*e).arm_mask;
                                }
                            }
                            if mask == 0 {
                                continue;
                            }
                            active_arms_cb(ctx, mask);
                        }
                        st = unnest_batch_inner(u, b, err);
                    }
                    if st == SiftStatus::Ok {
                        finish_cb(ctx);
                    }
                    let par_batches = cleanup_cb(ctx);
                    sift_rs_two_fold_set_stream_parallel_batches(fold.cast(), par_batches);
                }
                let pe_st = unnest_pull_end_inner(u, err);
                if st == SiftStatus::Ok {
                    st = pe_st;
                }
            }
        }
        sift_f2_unnest_close(u_raw.cast());
        u_pg_mcxt_ctx(old_cx, 2);
        MemoryContextDelete(scan_cx);
        *ok_out = !*rejected_ptr;
        st
    }
}
