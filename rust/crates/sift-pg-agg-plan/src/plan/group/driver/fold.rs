//! Scalar and plain-batch accumulator folding for `group::driver`.

use core::ffi::c_int;
use core::ptr;

use sift_agg_vexpr::agg_root::group_sum_f64_exact_batch;
use sift_agg_vexpr::group_ops::{
    Acc, FoldErr, SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_MAX, SAGG_MIN, SAGG_SUM, acc_add_i128, acc_f64, acc_f64_row, acc_set_f64,
    acc_wide_add_i64, acc_wide_add_i128, acc_wide_add_i256, agg_nan_op_index, agg_takes_nan,
    argacc_offer, count_nan_rows, f8_add_checked, f8_takes, fold_nan, fsum_add, is_ext_call,
    is_gen_kind, is_sum_wide, kind_distinct, ord_u64_of_f64, ord_u64_of_i64, row_is_valid,
};
use sift_host::SiftError;
use sift_vec::VEC_WORDS;

use crate::guard::opt_slice;
use crate::hooks::aggk;
use crate::hooks::group_dist_tiers;
use crate::hooks::group_filter_take;
use crate::hooks::sift_rs_group_dist_fused_plain;
use crate::hooks::sift_rs_group_dist_plain;
use crate::hooks::vec_int_at;
use crate::hooks::{group_sum_f64_batch, sift_rs_group_ext_fold_row, sift_rs_group_ext_plain};
use sift_abi::agg::{SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW};
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::agg::CSiftAggCall;
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use super::{
    CGrpArgs, GOP_GEN_PLAIN, exact_float, host_op, nan_mask, raise_fold_err, to_acc, write_acc,
};

pub unsafe fn vec_valid_at(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        return true;
    }
    let nw = (r >> 6) + 1;
    // SAFETY: caller guarantees `v.valid` covers bit `r`.
    let bits = unsafe { opt_slice(v.valid, nw) };
    row_is_valid(false, Some(bits), r)
}

#[inline]
unsafe fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
    if v.nan.is_null() {
        return false;
    }
    let nw = (r >> 6) + 1;
    // SAFETY: caller guarantees `v.nan` covers bit `r`.
    let bits = unsafe { opt_slice(v.nan, nw) };
    row_is_valid(false, Some(bits), r)
}

#[inline]
unsafe fn argext_cmp_key(cmp: &CSiftVec, r: usize) -> u64 {
    match cmp.r#type {
        SVEC_I32 => {
            // SAFETY: `cmp.data` holds `i32`s covering `r`.
            let v = unsafe { *cmp.data.cast::<i32>().add(r) };
            ord_u64_of_i64(i64::from(v))
        }
        SVEC_F64 => {
            // SAFETY: `cmp.data` holds `f64`s covering `r`.
            let v = unsafe { *cmp.data.cast::<f64>().add(r) };
            ord_u64_of_f64(v)
        }
        _ => {
            // SAFETY: `cmp.data` holds `i64`s covering `r`.
            let v = unsafe { *cmp.data.cast::<i64>().add(r) };
            ord_u64_of_i64(v)
        }
    }
}

unsafe fn wide_row_inner(acc: &mut Acc, v: &CSiftVec, r: usize) -> Result<(), SiftError> {
    let res = match v.r#type {
        SVEC_NUM256 => {
            // SAFETY: `v.data` holds `[u64; 4]` elements covering `r`.
            let limbs = unsafe { &*v.data.cast::<[u64; 4]>().add(r) };
            acc_wide_add_i256(acc, limbs)
        }
        SVEC_NUM128 => {
            // SAFETY: `v.data` holds `(u64, i64)` pairs covering `r`.
            let s = unsafe { *v.data.cast::<sift_abi::ffi::CSiftI128>().add(r) };
            acc_wide_add_i128(acc, s.lo, s.hi)
        }
        _ => {
            // SAFETY: `v` covers `r`.
            let x = unsafe { vec_int_at(v, r) };
            acc_wide_add_i64(acc, x)
        }
    };
    if let Err(e) = res {
        raise_fold_err(e)?;
    }
    Ok(())
}

#[inline]
fn for_each_set_row(
    mks: &[u64],
    n_raw: u16,
    mut f: impl FnMut(usize) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    for (w, &mw) in mks.iter().enumerate() {
        let mut bits = mw;
        let rem = (n_raw as usize).saturating_sub(w << 6);
        if rem < 64 {
            bits &= (1u64 << rem) - 1;
        }
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            f(r)?;
        }
    }
    Ok(())
}

unsafe fn wide_batch_inner(
    acc: &mut Acc,
    v: &CSiftVec,
    mk: *const u64,
    n_raw: u16,
) -> Result<(), SiftError> {
    if v.r#type == SVEC_NUM64 {
        // SAFETY: invokes SIMD `sum_i64_to_i128` kernel on valid `v.data` and `mk`.
        let sum = unsafe {
            (aggk().sum_i64_to_i128)(
                v.data.cast::<i64>(),
                mk,
                n_raw,
                sift_pg_core::sys::simd::agg_kern::SiftI128 { lo: 0, hi: 0 },
            )
        };
        if let Err(e) = acc_wide_add_i128(acc, sum.lo, sum.hi) {
            raise_fold_err(e)?;
        }
        return Ok(());
    }
    let nw = (n_raw as usize).div_ceil(64);
    // SAFETY: `mk` covers `nw` words.
    let mks = unsafe { opt_slice(mk, nw) };
    for_each_set_row(mks, n_raw, |r| {
        // SAFETY: `r < n_raw` and `v` covers `n_raw` rows.
        unsafe { wide_row_inner(acc, v, r) }
    })
}

unsafe fn sum_f64_batch_inner(
    acc_c: &mut CAggAcc,
    x: *const f64,
    mk: *const u64,
    n_raw: u16,
    nan_op: usize,
) -> Result<(), SiftError> {
    let nmask = nan_mask(nan_op);
    if exact_float() {
        let mut acc = to_acc(acc_c);
        let cur = acc_f64_row(&acc);
        let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
        // SAFETY: `x` covers `n_raw` `f64`s and `mk` covers `nw` words.
        let (xs, ms) = unsafe { (opt_slice(x, n_raw as usize), opt_slice(mk, nw)) };
        let Some(sum) = group_sum_f64_exact_batch(cur, xs, ms, n_raw, nmask) else {
            return raise_fold_err(FoldErr::FloatOverflow);
        };
        acc_set_f64(&mut acc, sum);
        write_acc(acc_c, acc);
        return Ok(());
    }
    // SAFETY: `group_sum_f64_batch` is a pure non-throwing Rust export.
    if unsafe { group_sum_f64_batch(acc_c, x, mk, n_raw) } {
        return Ok(());
    }
    let mut acc = to_acc(acc_c);
    let nw = (n_raw as usize).div_ceil(64);
    // SAFETY: `x` covers `n_raw` `f64`s and `mk` covers `nw` words.
    let (xs, ms) = unsafe { (opt_slice(x, n_raw as usize), opt_slice(mk, nw)) };
    for_each_set_row(ms, n_raw, |r| {
        fsum_add(&mut acc, xs[r], nmask);
        Ok(())
    })?;
    write_acc(acc_c, acc);
    Ok(())
}

pub unsafe fn fold_row_inner(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    acc_p: *mut CAggAcc,
    v_p: *const CSiftVec,
    v2_p: *const CSiftVec,
    r: u16,
) -> Result<(), SiftError> {
    // SAFETY: pointers are valid for the active row `r`.
    let (call, acc_c) = unsafe { (&*a, &mut *acc_p) };
    let r_u = r as usize;
    if call.kind == SAGG_COUNT_STAR {
        acc_c.n += 1;
        return Ok(());
    }
    if call.kind == SAGG_ARG_MAX || call.kind == SAGG_ARG_MIN {
        // SAFETY: `v_p` and `v2_p` are valid for `r`.
        let (v, v2) = unsafe { (&*v_p, &*v2_p) };
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        if unsafe { vec_valid_at(v2, r_u) } {
            let mut acc = to_acc(acc_c);
            // SAFETY: `v` and `v2` cover `r_u`.
            let (ck, val, vnull) = unsafe {
                (
                    argext_cmp_key(v2, r_u),
                    vec_int_at(v, r_u),
                    !vec_valid_at(v, r_u),
                )
            };
            argacc_offer(&mut acc, call.kind == SAGG_ARG_MAX, ck, val, vnull);
            write_acc(acc_c, acc);
        }
        return Ok(());
    }
    if call.kind == SAGG_GROUPING {
        return Ok(());
    }
    // SAFETY: `v_p` is valid for `r`.
    let v = unsafe { &*v_p };
    let sum_wide = is_sum_wide(call.kind, call.arg.derive, call.arg.typid);
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    if !unsafe { vec_valid_at(v, r_u) } {
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let take_nan = agg_takes_nan(call.kind, call.nxcols) && unsafe { vec_nan_at(v, r_u) };
        let mut acc = to_acc(acc_c);
        fold_nan(&mut acc, sum_wide, u64::from(take_nan));
        write_acc(acc_c, acc);
        return Ok(());
    }
    if is_ext_call(call.kind, call.arg.typid) {
        return unsafe {
            // SAFETY: delegates directly to `sift_rs_group_ext_fold_row`.
            sift_pg_base::host_result!(sift_rs_group_ext_fold_row(
                g.cast(),
                a.cast(),
                acc_p,
                v_p,
                r
            ))
        };
    }
    let mut acc = to_acc(acc_c);
    match call.kind {
        SAGG_COUNT => acc.n += 1,
        SAGG_SUM | SAGG_AVG => {
            if v.r#type == SVEC_F64 {
                // SAFETY: `v.data` holds `f64`s covering `r_u`.
                let x = unsafe { *v.data.cast::<f64>().add(r_u) };
                let nmask = nan_mask(agg_nan_op_index(call.kind, call.arg.typid));
                if exact_float() {
                    let s = match f8_add_checked(nmask, acc_f64_row(&acc), x) {
                        Ok(val) => val,
                        Err(e) => return raise_fold_err(e),
                    };
                    acc_set_f64(&mut acc, s);
                } else {
                    fsum_add(&mut acc, x, nmask);
                }
            } else if sum_wide {
                // SAFETY: `v` covers `r_u`.
                unsafe { wide_row_inner(&mut acc, v, r_u)? };
            } else {
                // SAFETY: `v` covers `r_u`.
                let x = unsafe { vec_int_at(v, r_u) };
                acc_add_i128(&mut acc, i128::from(x));
            }
            acc.n += 1;
        }
        SAGG_MIN | SAGG_MAX => {
            let is_min = call.kind == SAGG_MIN;
            if v.r#type == SVEC_F64 {
                // SAFETY: `v.data` holds `f64`s covering `r_u`.
                let x = unsafe { *v.data.cast::<f64>().add(r_u) };
                if acc.n == 0 || f8_takes(x, acc_f64(&acc), is_min) {
                    acc_set_f64(&mut acc, x);
                }
            } else {
                // SAFETY: `v` covers `r_u`.
                let x = unsafe { vec_int_at(v, r_u) };
                let better = if is_min {
                    x < (acc.v0 as i64)
                } else {
                    x > (acc.v0 as i64)
                };
                if acc.n == 0 || better {
                    acc.v0 = x as u64;
                }
            }
            acc.n += 1;
        }
        _ => {}
    }
    write_acc(acc_c, acc);
    Ok(())
}

pub unsafe fn plain_batch_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: `g`, `set`, `bs`, and `spec` are valid pointers.
    let (grp, st, bsel) = unsafe { (&mut *g, &mut *set, &*bs) };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let spec = unsafe { &*grp.spec };
    let naggs = spec.naggs.max(0) as usize;
    let n_raw = bsel.n_raw;
    let nw = (n_raw as usize).div_ceil(64);
    for j in 0..naggs {
        // SAFETY: `j < naggs` within `spec.agg`, `argvec`, and `st.plain`.
        let (a_ptr, v_ptr, acc_ptr) = unsafe { (spec.agg.add(j), *argvec.add(j), st.plain.add(j)) };
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let a = unsafe { &*a_ptr };
        let mut cnt = 0u16;
        // SAFETY: `group_filter_take` returns a valid bitmap covering `nw` words.
        let mut mk = unsafe { group_filter_take(g.cast(), a_ptr.cast(), bs, &mut cnt) };
        if a.kind == SAGG_COUNT_STAR {
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            unsafe { (*acc_ptr).n += i64::from(cnt) };
            continue;
        }
        if a.kind == SAGG_GROUPING {
            continue;
        }
        if is_gen_kind(a.kind) {
            let mut ha = CGrpArgs {
                g,
                set,
                ptr_a: acc_ptr.cast(),
                ptr_b: argvec.cast_mut().cast(),
                ptr_c: mk.cast_mut().cast(),
                u32_a: u32::from(n_raw),
                i32_a: j as c_int,
                ..CGrpArgs::default()
            };
            host_op(GOP_GEN_PLAIN, &mut ha)?;
            continue;
        }
        if a.kind == SAGG_ARG_MAX || a.kind == SAGG_ARG_MIN {
            // SAFETY: `argvec[naggs + j]` is the comparison vector for arg_max/arg_min.
            // SAFETY: `mk` covers `nw` words.
            let (v2_ptr, mks) = unsafe { (*argvec.add(naggs + j), opt_slice(mk, nw)) };
            for_each_set_row(mks, n_raw, |r| {
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                unsafe { fold_row_inner(g, a_ptr, acc_ptr, v_ptr, v2_ptr, r as u16) }
            })?;
            continue;
        }
        // SAFETY: `v_ptr` is valid for `n_raw` rows.
        let v = unsafe { &*v_ptr };
        if !v.nan.is_null() && agg_takes_nan(a.kind, a.nxcols) {
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            let (ns, ms) = unsafe { (opt_slice(v.nan, nw), opt_slice(mk, nw)) };
            let nan_rows = count_nan_rows(ns, ms, n_raw);
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            let mut acc = to_acc(unsafe { &*acc_ptr });
            fold_nan(
                &mut acc,
                is_sum_wide(a.kind, a.arg.derive, a.arg.typid),
                nan_rows,
            );
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            write_acc(unsafe { &mut *acc_ptr }, acc);
        }
        if kind_distinct(a.kind) {
            // SAFETY: `grp.dslot` covers `naggs`.
            let slot = unsafe { *grp.dslot.add(j) } as usize;
            let fused_idx = if group_dist_tiers(grp) {
                // SAFETY: `grp.dfused` covers `ndist` when tiers are active.
                unsafe { *grp.dfused.add(slot) }
            } else {
                -1
            };
            if fused_idx >= 0 {
                // SAFETY: `grp.dfused_arm` covers `slot`.
                if unsafe { *grp.dfused_arm.add(slot) } == 0 {
                    unsafe {
                        // SAFETY: delegates directly to `sift_rs_group_dist_fused_plain`.
                        sift_pg_base::host_result!(sift_rs_group_dist_fused_plain(
                            g, set, fused_idx, bs, argvec
                        ))
                    }?;
                }
            } else {
                unsafe {
                    // SAFETY: delegates directly to `sift_rs_group_dist_plain`.
                    sift_pg_base::host_result!(sift_rs_group_dist_plain(
                        g, set, j as c_int, n_raw, mk, argvec
                    ))
                }?;
            }
            continue;
        }
        if is_ext_call(a.kind, a.arg.typid) {
            unsafe {
                // SAFETY: delegates directly to `sift_rs_group_ext_plain`.
                sift_pg_base::host_result!(sift_rs_group_ext_plain(
                    g.cast(),
                    a_ptr.cast(),
                    acc_ptr,
                    v_ptr,
                    mk,
                    n_raw
                ))
            }?;
            continue;
        }
        if v.r#type == SVEC_STRVIEW {
            // SAFETY: `mk` covers `nw` words.
            let mks = unsafe { opt_slice(mk, nw) };
            for_each_set_row(mks, n_raw, |r| {
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                if unsafe { vec_valid_at(v, r) } {
                    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                    unsafe { fold_row_inner(g, a_ptr, acc_ptr, v_ptr, ptr::null(), r as u16)? };
                }
                Ok(())
            })?;
            continue;
        }
        let mut m = [0u64; VEC_WORDS];
        if !v.all_valid {
            // SAFETY: SIMD `mask_and` operates on valid bitmaps covering `n_raw` rows.
            cnt = unsafe { (aggk().mask_and)(m.as_mut_ptr(), mk, v.valid, n_raw) };
            mk = m.as_ptr();
        }
        if cnt == 0 {
            continue;
        }
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let acc_c = unsafe { &mut *acc_ptr };
        match a.kind {
            SAGG_COUNT => acc_c.n += i64::from(cnt),
            SAGG_SUM | SAGG_AVG => {
                if v.r#type == SVEC_F64 {
                    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                    unsafe {
                        sum_f64_batch_inner(
                            acc_c,
                            v.data.cast::<f64>(),
                            mk,
                            n_raw,
                            agg_nan_op_index(a.kind, a.arg.typid),
                        )?;
                    }
                } else if is_sum_wide(a.kind, a.arg.derive, a.arg.typid) {
                    let mut acc = to_acc(acc_c);
                    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                    unsafe { wide_batch_inner(&mut acc, v, mk, n_raw)? };
                    write_acc(acc_c, acc);
                } else if v.r#type == SVEC_I32 {
                    let mut acc = to_acc(acc_c);
                    // SAFETY: SIMD `sum_i32` over valid `v.data` and `mk`.
                    let s = unsafe { (aggk().sum_i32)(v.data.cast::<i32>(), mk, n_raw) };
                    acc_add_i128(&mut acc, i128::from(s));
                    write_acc(acc_c, acc);
                } else {
                    // SAFETY: SIMD `sum_i64_to_i128` over valid `v.data` and `mk`.
                    let s = unsafe {
                        (aggk().sum_i64_to_i128)(
                            v.data.cast::<i64>(),
                            mk,
                            n_raw,
                            sift_pg_core::sys::simd::agg_kern::SiftI128 {
                                lo: acc_c.v0,
                                hi: acc_c.v1,
                            },
                        )
                    };
                    acc_c.v0 = s.lo;
                    acc_c.v1 = s.hi;
                }
                acc_c.n += i64::from(cnt);
            }
            SAGG_MIN | SAGG_MAX => {
                let is_min = a.kind == SAGG_MIN;
                if v.r#type == SVEC_F64 {
                    let (mut flo, mut fhi) = (0.0f64, 0.0f64);
                    // SAFETY: SIMD `minmax_f64` over valid `v.data` and `mk`.
                    let got = unsafe {
                        (aggk().minmax_f64)(&mut flo, &mut fhi, v.data.cast::<f64>(), mk, n_raw)
                    };
                    let cand = if is_min { flo } else { fhi };
                    if got && (acc_c.n == 0 || f8_takes(cand, f64::from_bits(acc_c.v0), is_min)) {
                        acc_c.v0 = cand.to_bits();
                    }
                } else {
                    let (mut lo, mut hi) = (0i64, 0i64);
                    let got = if v.r#type == SVEC_I32 {
                        let (mut lo32, mut hi32) = (0i32, 0i32);
                        // SAFETY: SIMD `minmax_i32` over valid `v.data` and `mk`.
                        let g = unsafe {
                            (aggk().minmax_i32)(&mut lo32, &mut hi32, v.data.cast(), mk, n_raw)
                        };
                        lo = i64::from(lo32);
                        hi = i64::from(hi32);
                        g
                    } else {
                        // SAFETY: SIMD `minmax_i64` over valid `v.data` and `mk`.
                        unsafe { (aggk().minmax_i64)(&mut lo, &mut hi, v.data.cast(), mk, n_raw) }
                    };
                    let cand = if is_min { lo } else { hi };
                    let better = if is_min {
                        cand < (acc_c.v0 as i64)
                    } else {
                        cand > (acc_c.v0 as i64)
                    };
                    if got && (acc_c.n == 0 || better) {
                        acc_c.v0 = cand as u64;
                    }
                }
                acc_c.n += i64::from(cnt);
            }
            _ => {}
        }
    }
    Ok(())
}
