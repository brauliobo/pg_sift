use super::{exact_float, nan_rule, raise_fold_err};
use crate::guard::opt_slice;
use crate::hooks::sift_approx_fold_vec_plain;
use crate::hooks::{fold_ext_row, group_sum_f64_batch, sift_rs_group_ext_plain};
use crate::hooks::{
    group_dist_tiers, group_filter_take, sift_rs_group_dist_fused_plain, sift_rs_group_dist_plain, vec_int_at,
};
use crate::plan::bridge::support::initialized_slot;
use crate::plan::node::ca;
use core::ptr;
use sift_abi::acc::{Acc, FoldErr};
use sift_abi::agg::{SVEC_BOOL, SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW};
use sift_abi::ffi::CSiftI128;
use sift_agg_vexpr::agg_root::group_sum_f64_exact_batch;
use sift_agg_vexpr::group::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_COUNT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    agg_nan_op_index, agg_takes_nan, count_nan_rows, is_ext_call, is_gen_kind, is_sum_wide, kind_distinct,
    ord_u64_of_f64, ord_u64_of_i64, row_is_valid,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggCall;
use sift_pg_agg_abi::group::{CAggSet, CSiftAggGroup};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};
use sift_pg_agg_exec::generic::eval::CAggGen;
use sift_simd::agg::{minmax_f64, minmax_i32, minmax_i64, sum_i32, sum_i64};
use sift_simd::bits::mask_and;
use sift_vec::VEC_WORDS;
pub unsafe fn vec_valid_at(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        return true;
    }
    let nw = (r >> 6) + 1;
    let bits = unsafe { opt_slice(v.valid_mut_ptr(), nw) };
    row_is_valid(false, Some(bits), r)
}
#[inline]
fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
    if v.nan_ptr().is_null() {
        return false;
    }
    let nw = (r >> 6) + 1;
    let bits = unsafe { opt_slice(v.nan_ptr(), nw) };
    row_is_valid(false, Some(bits), r)
}
#[inline]
fn argext_cmp_key(cmp: &CSiftVec, r: usize) -> u64 {
    unsafe {
        match cmp.ty() {
            SVEC_BOOL => ord_u64_of_i64(i64::from(*initialized_slot(cmp.data_mut_ptr().cast::<u8>(), r) != 0)),
            SVEC_I32 => {
                let v = core::ptr::read_unaligned(cmp.data_mut_ptr().cast::<i32>().add(r));
                ord_u64_of_i64(i64::from(v))
            }
            SVEC_F64 => {
                let v = core::ptr::read_unaligned(cmp.data_mut_ptr().cast::<f64>().add(r));
                ord_u64_of_f64(v)
            }
            _ => {
                let v = core::ptr::read_unaligned(cmp.data_mut_ptr().cast::<i64>().add(r));
                ord_u64_of_i64(v)
            }
        }
    }
}
fn wide_row_inner(acc: &mut Acc, v: &CSiftVec, r: usize) -> Result<(), SiftError> {
    unsafe {
        let res = match v.ty() {
            SVEC_NUM256 => {
                let limbs = initialized_slot(v.data_mut_ptr().cast::<[u64; 4]>(), r);
                acc.add_wide([limbs[0], limbs[1], limbs[2]])
            }
            SVEC_NUM128 => {
                let s = *initialized_slot(v.data_mut_ptr().cast::<sift_abi::ffi::CSiftI128>(), r);
                acc.add_wide_int((i128::from(s.hi) << 64) | i128::from(s.lo))
            }
            _ => acc.add_wide_int(i128::from(vec_int_at(v, r))),
        };
        res.or_else(raise_fold_err)
    }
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
pub unsafe fn fold_row_inner(
    g: &mut CSiftAggGroup,
    call: &CSiftAggCall,
    acc: &mut Acc,
    vector: Option<&CSiftVec>,
    other: Option<&CSiftVec>,
    r: u16,
) -> Result<(), SiftError> {
    unsafe {
        let r_u = r as usize;
        if call.kind == SAGG_COUNT_STAR {
            acc.n += 1;
            return Ok(());
        }
        if call.kind == SAGG_GROUPING {
            return Ok(());
        }
        let v = vector.ok_or_else(|| SiftError::invalid("missing aggregate input"))?;
        if call.kind == SAGG_ARG_MAX || call.kind == SAGG_ARG_MIN {
            let v2 = other.ok_or_else(|| SiftError::invalid("missing aggregate comparison input"))?;
            if vec_valid_at(v2, r_u) {
                let (ck, val, vnull) = (argext_cmp_key(v2, r_u), vec_int_at(v, r_u), !vec_valid_at(v, r_u));
                acc.offer(call.kind == SAGG_ARG_MAX, ck, val, vnull);
            }
            return Ok(());
        }
        let sum_wide = is_sum_wide(call.kind, call.arg.derive, call.arg.typid);
        if !vec_valid_at(v, r_u) {
            let take_nan = agg_takes_nan(call.kind, call.nxcols) && vec_nan_at(v, r_u);
            acc.add_nan_rows(sum_wide, u64::from(take_nan));
            return Ok(());
        }
        if is_ext_call(call.kind, call.arg.typid) {
            return fold_ext_row(&mut (*g).tx, call, acc, v, r);
        }
        match call.kind {
            SAGG_COUNT => acc.n += 1,
            SAGG_SUM | SAGG_AVG => {
                if v.ty() == SVEC_F64 {
                    let x = core::ptr::read_unaligned(v.data_mut_ptr().cast::<f64>().add(r_u));
                    let nan = nan_rule(agg_nan_op_index(call.kind, call.arg.typid));
                    if exact_float() {
                        let Some(sum) = nan.add(acc.row_sum(), x) else {
                            return raise_fold_err(FoldErr::FloatOverflow);
                        };
                        acc.set_f64(sum);
                    } else {
                        acc.add_f64(x, nan);
                    }
                } else if sum_wide {
                    wide_row_inner(acc, v, r_u)?;
                } else {
                    acc.add_int(i128::from(vec_int_at(v, r_u)));
                }
                acc.n += 1;
            }
            SAGG_MIN | SAGG_MAX => {
                let is_min = call.kind == SAGG_MIN;
                if v.ty() == SVEC_F64 {
                    acc.offer_f64(is_min, core::ptr::read_unaligned(v.data_mut_ptr().cast::<f64>().add(r_u)));
                } else {
                    acc.offer_int(is_min, vec_int_at(v, r_u));
                }
                acc.n += 1;
            }
            _ => {}
        }
        Ok(())
    }
}
pub unsafe fn plain_batch_inner(
    grp: &mut CSiftAggGroup,
    set: &mut CAggSet,
    bsel: &CSiftBatchSel,
    args: &[Option<&CSiftVec>],
) -> Result<(), SiftError> {
    unsafe {
        let argvec = args.as_ptr().cast::<*mut CSiftVec>();
        let index = sift_pg_agg_exec::spill::group::SetIndex::of(grp, set);
        let plain = (*set).plain;
        let spec = &*grp.spec;
        let naggs = spec.calls.len();
        let n_raw = bsel.n_raw;
        let nw = (n_raw as usize).div_ceil(64);
        for j in 0..naggs {
            let (a_ptr, v_ptr, acc_ptr) = (spec.calls.as_ptr().add(j), opt_slice(argvec, naggs)[j], plain.add(j));
            let a = &*a_ptr;
            let mut cnt = 0u16;
            let mut mk = group_filter_take(grp, a, bsel, &mut cnt);
            if a.kind == SAGG_COUNT_STAR {
                (&mut *acc_ptr).n += i64::from(cnt);
                continue;
            }
            if a.kind == SAGG_GROUPING {
                continue;
            }
            if is_gen_kind(a.kind) {
                let generator = &*grp.r#gen.cast::<CAggGen>();
                let ga = generator.calls()[j];
                let call = &*ga;
                if call.hll_vec {
                    let index = call.col[(*call.arg).col as usize].vec as usize;
                    let vec = opt_slice(argvec, index + 1)[index];
                    sift_approx_fold_vec_plain(ga.cast(), acc_ptr, vec, mk, n_raw);
                } else {
                    let nvecs = call.col[..(call.ncols.max(0) as usize).min(call.col.len())]
                        .iter()
                        .map(|c| c.vec.max(0) as usize + 1)
                        .max()
                        .unwrap_or(0);
                    ca::fold(
                        &*ptr::from_ref(grp).cast(),
                        &mut *acc_ptr,
                        opt_slice(argvec.cast(), nvecs),
                        opt_slice(mk, nw.max(1)),
                        j as i32,
                        u32::from(n_raw),
                    )?;
                }
                continue;
            }
            if a.kind == SAGG_ARG_MAX || a.kind == SAGG_ARG_MIN {
                let mks = opt_slice(mk, nw);
                for_each_set_row(mks, n_raw, |r| {
                    fold_row_inner(grp, a, &mut *acc_ptr, args[j], args[naggs + j], r as u16)
                })?;
                continue;
            }
            let v = &*v_ptr;
            if !v.nan_ptr().is_null() && agg_takes_nan(a.kind, a.nxcols) {
                let (ns, ms) = (opt_slice(v.nan_ptr(), nw), opt_slice(mk, nw));
                let nan_rows = count_nan_rows(ns, ms, n_raw);
                (&mut *acc_ptr).add_nan_rows(is_sum_wide(a.kind, a.arg.derive, a.arg.typid), nan_rows);
            }
            if kind_distinct(a.kind) {
                let slot = opt_slice(grp.dslot, naggs)[j] as usize;
                let fused_idx =
                    if group_dist_tiers(grp) { opt_slice(grp.dfused, grp.ndist() as usize)[slot] } else { -1 };
                if fused_idx >= 0 {
                    if opt_slice(grp.dfused_arm, grp.ndist() as usize)[slot] == 0 {
                        sift_pg_base::host_result!(sift_rs_group_dist_fused_plain(
                            grp, index, fused_idx, bsel, argvec
                        ))?;
                    }
                } else {
                    sift_rs_group_dist_plain(grp, index, j as i32, n_raw, mk, argvec)?;
                }
                continue;
            }
            if is_ext_call(a.kind, a.arg.typid) {
                sift_pg_base::host_result!(sift_rs_group_ext_plain(grp, a, acc_ptr, v_ptr, mk, n_raw))?;
                continue;
            }
            if v.ty() == SVEC_STRVIEW {
                let mks = opt_slice(mk, nw);
                for_each_set_row(mks, n_raw, |r| {
                    if vec_valid_at(v, r) {
                        fold_row_inner(grp, a, &mut *acc_ptr, args[j], None, r as u16)?;
                    }
                    Ok(())
                })?;
                continue;
            }
            let mut m = [0u64; VEC_WORDS];
            if !v.all_valid {
                m[..nw].copy_from_slice(opt_slice(mk, nw));
                cnt = mask_and(&mut m, opt_slice(v.valid_mut_ptr(), nw), usize::from(n_raw)) as u16;
                mk = m.as_ptr();
            }
            if cnt == 0 {
                continue;
            }
            let acc_c = &mut *acc_ptr;
            let selected = opt_slice(mk, nw);
            let mask = Some(selected);
            let rows = usize::from(n_raw);
            match a.kind {
                SAGG_COUNT => acc_c.n += i64::from(cnt),
                SAGG_SUM | SAGG_AVG => {
                    if v.ty() == SVEC_F64 {
                        let nan = nan_rule(agg_nan_op_index(a.kind, a.arg.typid));
                        let values = v.data_mut_ptr().cast::<f64>();
                        if exact_float() {
                            let xs = opt_slice(values, rows);
                            let Some(sum) = group_sum_f64_exact_batch(acc_c.row_sum(), xs, selected, n_raw, nan) else {
                                return raise_fold_err(FoldErr::FloatOverflow);
                            };
                            acc_c.set_f64(sum);
                        } else if !group_sum_f64_batch(acc_c, values, mk, n_raw) {
                            for_each_set_row(selected, n_raw, |r| {
                                acc_c.add_f64(*initialized_slot(values, r), nan);
                                Ok(())
                            })?;
                        }
                    } else if is_sum_wide(a.kind, a.arg.derive, a.arg.typid) {
                        if v.ty() == SVEC_NUM64 {
                            acc_c.add_wide_int(sum_i64(v.values(rows), mask)).or_else(raise_fold_err)?;
                        } else {
                            for_each_set_row(selected, n_raw, |r| wide_row_inner(acc_c, v, r))?;
                        }
                    } else if v.ty() == SVEC_I32 {
                        acc_c.add_int(i128::from(sum_i32(v.values(rows), mask)));
                    } else {
                        let sum = sum_i64(v.values(rows), mask);
                        let total = i128::from(CSiftI128 { lo: acc_c.v0, hi: acc_c.v1 }).wrapping_add(sum);
                        CSiftI128 { lo: acc_c.v0, hi: acc_c.v1 } = total.into();
                    }
                    acc_c.n += i64::from(cnt);
                }
                SAGG_MIN | SAGG_MAX => {
                    let is_min = a.kind == SAGG_MIN;
                    if v.ty() == SVEC_F64 {
                        if let Some((lo, hi)) = minmax_f64(v.values(rows), mask) {
                            acc_c.offer_f64(is_min, if is_min { lo } else { hi });
                        }
                    } else {
                        let found = if v.ty() == SVEC_I32 {
                            minmax_i32(v.values(rows), mask).map(|(lo, hi)| (i64::from(lo), i64::from(hi)))
                        } else {
                            minmax_i64(v.values(rows), mask)
                        };
                        if let Some((lo, hi)) = found {
                            acc_c.offer_int(is_min, if is_min { lo } else { hi });
                        }
                    }
                    acc_c.n += i64::from(cnt);
                }
                _ => {}
            }
        }
        Ok(())
    }
}
