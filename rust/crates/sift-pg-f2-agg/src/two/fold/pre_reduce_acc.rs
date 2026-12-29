use super::par::{
    SIFT_PM_SPECIAL_MASK, cell_bin_count_sum, fsum_put_finite, fsum_shift_down,
    group_acc_of_f64_sum_finite, two_try_meas_acc,
};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CTwoCompIndex, CTwoPartBind, CTwoPreaggCtx, NullSubBinOverride, pag_fact_meas, pag_measure,
    two_preagg_cell_fcnt,
};
use crate::two::core::comp::two_preagg_comp_count;
use crate::two::core::pg::sift_f2pg_two_acc_combine;
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_AVG;
use sift_f2_agg::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_ELEM_CNT_COL, STWO_AGG_ELEM_CNT_STAR,
    STWO_AGG_ELEM_MINMAX, STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG, STWO_AGG_FACT_AVG,
    STWO_AGG_FACT_COUNT, STWO_AGG_FACT_NONNULL,
};
use sift_f2_agg::two_preagg::fold_engine::{
    SAGG_C_F64, SAGG_COUNT_DISTINCT, SAGG_SUM, SIFT_AGG_FSUM_COUNT_MASK, TwoAggDesc,
};
use sift_pg_base::abi::consts::{FSUM_COUNT_MASK, FSUM_FLAG_MASK};

const FSUM_NAN_BIT: u64 = 1u64 << 56;

pub(super) unsafe fn combine_agg_acc(op: u8, nan: u8, dst: &mut CAggAcc, src: &CAggAcc) {
    unsafe {
        match op {
            1 => {
                dst.n += src.n;
                dst.aux += src.aux;
            }
            2 => {
                dst.v0 = dst.v0.wrapping_add(src.v0);
                dst.aux |= src.aux;
            }
            3 => {
                let lhs = (((dst.v1 as u64 as u128) << 64) | u128::from(dst.v0)) as i128;
                let rhs = (((src.v1 as u64 as u128) << 64) | u128::from(src.v0)) as i128;
                let sum = lhs.wrapping_add(rhs) as u128;
                dst.v0 = sum as u64;
                dst.v1 = (sum >> 64) as u64 as i64;
                dst.n += src.n;
                dst.aux += src.aux;
            }
            5 => {
                let dn = dst.n as u64;
                let sn = src.n as u64;
                if ((dn | sn) & FSUM_NAN_BIT) != 0 {
                    sift_f2pg_two_acc_combine(5, nan, dst, src);
                } else {
                    let stop = (((sn >> 48) & 0xff) as i32) - 1;
                    let mut dtop = (((dn >> 48) & 0xff) as i32) - 1;
                    if stop >= 0 {
                        if stop == dtop {
                            dst.v0 = ((dst.v0 as i64) + (src.v0 as i64)) as u64;
                            dst.v1 += src.v1;
                            dst.aux += src.aux;
                        } else if stop > dtop {
                            if dtop >= 0 {
                                fsum_shift_down(dst, stop - dtop);
                            }
                            dtop = stop;
                            dst.v0 = ((dst.v0 as i64) + (src.v0 as i64)) as u64;
                            dst.v1 += src.v1;
                            dst.aux += src.aux;
                        } else {
                            let delta = dtop - stop;
                            let sc = [src.v0 as i64, src.v1, src.aux];
                            if delta == 1 {
                                dst.v1 += sc[0];
                                dst.aux += sc[1];
                            } else if delta == 2 {
                                dst.aux += sc[0];
                            }
                        }
                    }
                    let cnt = (dn & FSUM_COUNT_MASK) + (sn & FSUM_COUNT_MASK);
                    let flags = (dn | sn) & FSUM_FLAG_MASK;
                    dst.n = (cnt | (((dtop + 1) as u64) << 48) | flags) as i64;
                }
            }
            _ => {
                sift_f2pg_two_acc_combine(op, nan, dst, src);
            }
        }
    }
}

#[inline(always)]
fn add_u64_to_i128(dst: &mut CAggAcc, v: u64, n_add: i64) {
    let (lo, carry) = dst.v0.overflowing_add(v);
    dst.v0 = lo;
    dst.v1 += i64::from(carry);
    dst.n += n_add;
}

#[inline(always)]
unsafe fn add_count_or_dist(
    d: &mut CAggAcc,
    val: u64,
    is_dist_id: bool,
    op: u8,
    nan: u8,
    is_new: bool,
) {
    if is_dist_id && op == 2 {
        d.v0 = d.v0.wrapping_add(val);
    } else if op == 1 {
        d.n += val as i64;
    } else {
        let tmp = CAggAcc {
            n: val as i64,
            v0: if is_dist_id { val } else { 0 },
            v1: 0,
            aux: 0,
        };
        if is_new {
            *d = tmp;
        } else {
            unsafe { combine_agg_acc(op, nan, d, &tmp) };
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn add_sum_or_count(
    d: &mut CAggAcc,
    sum_val: u64,
    fcnt: u64,
    is_sum: bool,
    is_dist_id: bool,
    op: u8,
    nan: u8,
    is_new: bool,
) {
    if is_sum && op == 3 {
        add_u64_to_i128(d, sum_val, fcnt as i64);
    } else if is_dist_id && op == 2 {
        d.v0 = d.v0.wrapping_add(if is_sum { fcnt } else { sum_val });
    } else if op == 1 {
        d.n += (if is_sum { fcnt } else { sum_val }) as i64;
    } else {
        let tmp = CAggAcc {
            n: if is_sum { fcnt as i64 } else { sum_val as i64 },
            v0: if is_sum || is_dist_id { sum_val } else { 0 },
            v1: 0,
            aux: 0,
        };
        if is_new {
            *d = tmp;
        } else {
            unsafe { combine_agg_acc(op, nan, d, &tmp) };
        }
    }
}

/// Accumulates a raw preagg cell directly into a `LocalAggTable` bucket's
/// `dst` accumulators, avoiding intermediate `CAggAcc` construction and
/// double-splitting `fsum` limbs for hot measure/count/bin aggs.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn accumulate_cell_direct(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    comp: &CTwoCompIndex,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    cell: u32,
    zero_mask: u64,
    null_sub_overrides: &[NullSubBinOverride],
    exact_float: bool,
    descs: &[TwoAggDesc],
    active_aggs: &[u8],
    agg_op: &[u8],
    agg_nan: &[u8],
    is_new: bool,
    dst: &mut [CAggAcc],
) -> bool {
    unsafe {
        let cdr = &*cd;
        let grpr = &*grp;
        let fcnt = two_preagg_cell_fcnt(cdr, pb, grp);
        let meas_ptr = |m: c_int| {
            if pb.is_list {
                pag_fact_meas(cdr, grp, m)
            } else {
                pag_measure(grp, m)
            }
        };
        let mut bins_cached: *const [u32; 5] = ptr::null();
        for &aj in active_aggs {
            let j = aj as usize;
            let desc = &descs[j];
            let op = agg_op[j];
            let nan = agg_nan[j];
            let is_dist_id = desc.rewrite_dist_id && desc.outer_kind == SAGG_COUNT_DISTINCT;
            if is_dist_id && j < 64 && ((zero_mask >> j) & 1) != 0 {
                continue;
            }
            let d = &mut dst[j];
            match desc.src {
                STWO_AGG_FACT_COUNT => {
                    add_count_or_dist(d, fcnt, is_dist_id, op, nan, is_new);
                }
                STWO_AGG_DIM_COUNT => {
                    let dim = pb.cdim.get(desc.ecol as usize).copied().unwrap_or(-1);
                    if dim < 0 || ((grpr.dim_null_mask >> (dim as u32)) & 1) == 0 {
                        add_count_or_dist(d, fcnt, is_dist_id, op, nan, is_new);
                    }
                }
                STWO_AGG_FACT_NONNULL => {
                    let nn = (*meas_ptr(desc.meas)).count_nonnull;
                    add_count_or_dist(d, nn, is_dist_id, op, nan, is_new);
                }
                STWO_AGG_ELEM_CNT_STAR => {
                    let cnt = if desc.fclause > 0 {
                        two_preagg_comp_count(pb, comp, grp, j)
                    } else if pb.nn_meas >= 0 {
                        (*pag_measure(grp, pb.nn_meas)).count_nonnull
                    } else {
                        grpr.row_count
                    };
                    add_sum_or_count(d, cnt, fcnt, true, is_dist_id, op, nan, is_new);
                }
                STWO_AGG_ELEM_CNT_COL => {
                    let cnt = (*pag_measure(grp, desc.meas)).count_nonnull;
                    add_sum_or_count(d, cnt, fcnt, true, is_dist_id, op, nan, is_new);
                }
                STWO_AGG_BIN_COUNT => {
                    let sum = cell_bin_count_sum(
                        cdr,
                        pb,
                        grp,
                        cell,
                        j as u8,
                        desc.bin_mask,
                        fcnt,
                        null_sub_overrides,
                        &mut bins_cached,
                    );
                    add_sum_or_count(
                        d,
                        sum,
                        fcnt,
                        desc.outer_kind == SAGG_SUM,
                        is_dist_id,
                        op,
                        nan,
                        is_new,
                    );
                }
                STWO_AGG_FACT_AVG | STWO_AGG_ELEM_SUM | STWO_AGG_ELEM_MINMAX
                | STWO_AGG_ELEM_SUM_AVG => {
                    let pm = if desc.src == STWO_AGG_FACT_AVG {
                        meas_ptr(desc.meas)
                    } else {
                        pag_measure(grp, desc.meas)
                    };
                    let pmr = &*pm;
                    if desc.arg_cls == SAGG_C_F64
                        && !exact_float
                        && op == 5
                        && (pmr.flags & SIFT_PM_SPECIAL_MASK) == 0
                        && (desc.outer_kind == SAGG_SUM || desc.outer_kind == SAGG_AVG)
                    {
                        if pmr.count_nonnull == 0 {
                            if desc.src == STWO_AGG_ELEM_SUM_AVG {
                                let fnn = (*meas_ptr(desc.meas)).count_nonnull;
                                let dn = d.n as u64;
                                let new_cnt =
                                    (dn & FSUM_COUNT_MASK) + (fnn & FSUM_COUNT_MASK);
                                d.n = ((dn & !FSUM_COUNT_MASK) | new_cnt) as i64;
                            }
                            continue;
                        }
                        let fv = pmr.u.f;
                        if fv.sum_hi.is_finite()
                            && fv.sum_lo.is_finite()
                            && ((d.n as u64) & FSUM_NAN_BIT) == 0
                        {
                            let cnt = if desc.src == STWO_AGG_ELEM_SUM_AVG {
                                (*meas_ptr(desc.meas)).count_nonnull
                            } else {
                                pmr.count_nonnull
                            };
                            if is_new || d.n == 0 {
                                group_acc_of_f64_sum_finite(
                                    fv.sum_hi,
                                    fv.sum_lo,
                                    cnt as i64,
                                    false,
                                    d,
                                );
                            } else {
                                fsum_put_finite(d, fv.sum_hi);
                                if fv.sum_lo != 0.0 {
                                    fsum_put_finite(d, fv.sum_lo);
                                }
                                let dn = d.n as u64;
                                let new_cnt =
                                    (dn & FSUM_COUNT_MASK) + (cnt & FSUM_COUNT_MASK);
                                d.n = ((dn & !FSUM_COUNT_MASK) | new_cnt) as i64;
                            }
                            continue;
                        }
                    }
                    let mut tmp = CAggAcc::default();
                    if !two_try_meas_acc(ctx, j, desc, pm, exact_float, &mut tmp) {
                        return false;
                    }
                    if desc.src == STWO_AGG_ELEM_SUM_AVG {
                        let fnn = (*meas_ptr(desc.meas)).count_nonnull;
                        if desc.arg_cls == SAGG_C_F64 && !exact_float {
                            tmp.n = (((tmp.n as u64) & !SIFT_AGG_FSUM_COUNT_MASK)
                                | (fnn & SIFT_AGG_FSUM_COUNT_MASK))
                                as i64;
                        } else {
                            tmp.n = fnn as i64;
                        }
                    }
                    if is_dist_id {
                        tmp.v0 = tmp.n as u64;
                    }
                    if is_new {
                        *d = tmp;
                    } else {
                        combine_agg_acc(op, nan, d, &tmp);
                    }
                }
                _ => {}
            }
        }
        true
    }
}
