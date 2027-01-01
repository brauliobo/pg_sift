use crate::abi::spec::{CSiftAggExt, CSiftAggXCmp, SIFT_AGG_XCMPS};
use crate::guard::opt_slice;

use crate::scan::gather::gather_rows;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::ops::cmp_to_simd_op;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SVEC_F64;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest::test::{
    RowTestsScratch, advance_lookup_on_retry, apply_res_pred_to_keep, bitset_and_range, bitset_fill_range,
    bitset_or_range, build_matched_mask, dim_pay_vec_type_code,
};
use sift_simd::agg::{cmp_pairs_f64, cmp_pairs_i64};
use sift_vec::{VEC_LEN, VEC_WORDS};
/// C-ABI mirror of `SiftAggStreamIn` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggStreamIn {
    pub lay: *const CSiftArrayLayout,
    pub doc_valid: *const u64,
    pub ev: *const CSiftVec,
}
type DimOnPredCb =
    unsafe fn(*mut c_void, *const u64, *mut *const bool, *mut *const usize, *mut SiftErrBuf) -> SiftStatus;
unsafe fn eval_cmp_rows(
    buf: &mut RowTestsScratch,
    cmp: &CSiftAggXCmp,
    e: *const CSiftVec,
    outer: *const CSiftVec,
    idx: *const u32,
    lo: u32,
    hi: u32,
    out: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ev = &*e;
        let op = cmp_to_simd_op(cmp.op);
        for at in (lo - (lo % 64)..hi).step_by(VEC_LEN) {
            let cnt = (VEC_LEN as u32).min(hi - at);
            let a = ev.data_mut_ptr().cast::<u8>().add((at as usize) * 8);
            let mut g = CSiftVec::default();
            let idx_ptr = if idx.is_null() { buf.zero.as_ptr() } else { idx.add(at as usize) };
            gather_rows(
                (&raw mut g).cast::<core::mem::MaybeUninit<_>>().as_mut(),
                buf.gvalid.as_mut_ptr().cast::<[_; _]>().as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw(buf.gdata.as_mut_ptr().cast()),
                outer.as_ref(),
                opt_slice(idx_ptr, crate::scan::gather::gather_len(cnt)?),
                cnt,
            )?;
            let mut bits = [0u64; VEC_WORDS];
            let rows = cnt as usize;
            if ev.ty() == SVEC_F64 {
                cmp_pairs_f64(&mut bits, opt_slice(a.cast(), rows), g.values(rows), op);
            } else {
                cmp_pairs_i64(&mut bits, opt_slice(a.cast(), rows), g.values(rows), op);
            }
            let words = (cnt as usize).div_ceil(64);
            let base_w = (at / 64) as usize;
            if ev.valid_mut_ptr().is_null() {
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w];
                }
            } else {
                let e_valid = crate::guard::opt_slice(ev.valid_mut_ptr().add(base_w), words);
                for w in 0..words {
                    out[base_w + w] = bits[w] & buf.gvalid[w] & e_valid[w];
                }
            }
        }
    }
    Ok(())
}
pub unsafe fn eval_keep_cmps(
    buf: &mut RowTestsScratch,
    x: &CSiftAggExt,
    k: usize,
    n_ors: usize,
    ev: *const CSiftVec,
    outer_cols: &[*const CSiftVec; SIFT_AGG_XCMPS],
    use_par: bool,
    lo: u32,
    hi: u32,
    mut or_arm: impl FnMut(usize, &mut [u64]) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let xt = &x.test[k];
        let ncmps = xt.ncmps.max(0) as usize;
        let par_ptr = if use_par { buf.par.as_ptr() } else { ptr::null() };
        let apply_cmp_group =
            |buf: &mut RowTestsScratch, target_group: c_int, into_any: bool| -> Result<(), sift_host::SiftError> {
                for (c, &outer_c) in outer_cols.iter().enumerate().take(ncmps) {
                    let cmp = xt.cmp[c];
                    if cmp.group != target_group {
                        continue;
                    }
                    let mut arm = core::mem::take(&mut buf.arm);
                    eval_cmp_rows(buf, &cmp, ev.add(cmp.elem as usize), outer_c, par_ptr, lo, hi, &mut arm)?;
                    if into_any {
                        bitset_or_range(&mut buf.any, &arm, lo, hi);
                    } else {
                        bitset_and_range(&mut buf.keep, &arm, lo, hi);
                    }
                    buf.arm = arm;
                }
                Ok(())
            };
        apply_cmp_group(buf, 0, false)?;
        for g_idx in 0..n_ors {
            bitset_fill_range(&mut buf.any, lo, hi, 0);
            or_arm(g_idx, &mut buf.any)?;
            apply_cmp_group(buf, g_idx as c_int + 1, true)?;
            bitset_and_range(&mut buf.keep, &buf.any, lo, hi);
        }
        Ok(())
    }
}
pub fn sift_rs_un_dim_pay_vec_type(is_native: bool, agg_class: u32) -> u32 {
    dim_pay_vec_type_code(is_native, agg_class)
}
#[derive(Debug)]
pub struct SiftRsUnDimFilterOnArgs<'a0> {
    pub cnt: u32,
    pub bs_mask: *const u64,
    pub matches: *mut u32,
    pub dense: bool,
    pub next_chain: *const u32,
    pub dim_nrows: u32,
    pub cb_ctx: *mut c_void,
    pub eval_cb: DimOnPredCb,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_un_dim_filter_on(
    SiftRsUnDimFilterOnArgs {
        cnt,
        bs_mask,
        matches,
        dense,
        next_chain,
        dim_nrows,
        cb_ctx,
        eval_cb,
        err,
    }: SiftRsUnDimFilterOnArgs<'_>,
) -> SiftStatus {
    unsafe {
        let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
        if words == 0 || bs_mask.is_null() || matches.is_null() {
            return SiftStatus::Ok;
        }
        let (bs_m, mat, next_s) = (
            crate::guard::opt_slice(bs_mask, words),
            crate::guard::opt_slice_mut(matches, cnt as usize),
            if dense || next_chain.is_null() {
                &[][..]
            } else {
                crate::guard::opt_slice(next_chain, dim_nrows as usize)
            },
        );
        let mut obs_mask = [0u64; VEC_WORDS];
        let mut pending = build_matched_mask(bs_m, words, mat, &mut obs_mask);
        let mut truthy = [false; VEC_LEN];
        crate::common::status(
            (|| -> Result<(), sift_host::SiftError> {
                while pending != 0 {
                    let (mut isnull_ptr, mut vals_ptr) = (ptr::null(), ptr::null());
                    crate::guard::call_host(|eb| {
                        eval_cb(cb_ctx, obs_mask.as_ptr(), &mut isnull_ptr, &mut vals_ptr, eb)
                    })?;
                    let (nul_s, val_s) = (
                        crate::guard::opt_slice(isnull_ptr, cnt as usize),
                        crate::guard::opt_slice(vals_ptr, cnt as usize),
                    );
                    for r in 0..(cnt as usize) {
                        truthy[r] = val_s[r] != 0;
                    }
                    pending = advance_lookup_on_retry(
                        &mut obs_mask,
                        words,
                        nul_s,
                        &truthy[..cnt as usize],
                        mat,
                        dense,
                        next_s,
                    );
                }
                Ok(())
            })(),
            err,
        )
    }
}
pub unsafe fn sift_rs_un_dim_apply_res(
    keep: *mut u64,
    at_word: u32,
    bs_mask: *const u64,
    cnt: u32,
    isnull: *const bool,
    vals: *const usize,
) {
    let words = (cnt as usize).div_ceil(64).min(VEC_WORDS);
    if words == 0 || keep.is_null() || bs_mask.is_null() || isnull.is_null() || vals.is_null() {
        return;
    }
    let (k_s, b_s, n_s, v_s) = unsafe {
        (
            crate::guard::opt_slice_mut(keep, (at_word as usize) + words),
            crate::guard::opt_slice(bs_mask, words),
            crate::guard::opt_slice(isnull, cnt as usize),
            crate::guard::opt_slice(vals, cnt as usize),
        )
    };
    let mut truthy = [false; VEC_LEN];
    for r in 0..(cnt as usize) {
        truthy[r] = v_s[r] != 0;
    }
    apply_res_pred_to_keep(k_s, at_word as usize, b_s, words, n_s, &truthy[..cnt as usize]);
}

sift_pg_base::from_zeros!(CSiftAggStreamIn);
