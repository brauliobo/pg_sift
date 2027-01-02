use crate::abi::spec::{CSiftAggExt, CSiftAggXCmp, SIFT_AGG_XCMPS};
use crate::guard::opt_slice;

use crate::scan::gather::gather_rows;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::ops::cmp_to_simd_op;
use core::ffi::c_int;
use sift_abi::agg::SVEC_F64;
use sift_abi::ffi::CSiftArrayLayout;

use sift_agg_exec::unnest::test::{
    RowTestsScratch, bitset_and_range, bitset_fill_range, bitset_or_range, dim_pay_vec_type_code,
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
fn eval_cmp_rows(
    buf: &mut RowTestsScratch,
    cmp: &CSiftAggXCmp,
    ev: &CSiftVec,
    outer: Option<&CSiftVec>,
    idx: Option<&[u32]>,
    lo: u32,
    hi: u32,
    out: &mut [u64],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let op = cmp_to_simd_op(cmp.op);
        for at in (lo - (lo % 64)..hi).step_by(VEC_LEN) {
            let cnt = (VEC_LEN as u32).min(hi - at);
            let a = ev.data_mut_ptr().cast::<u8>().add((at as usize) * 8);
            let mut g = CSiftVec::default();
            let gl = crate::scan::gather::gather_len(cnt)?;
            let idx_s = match idx {
                Some(s) => &s[at as usize..(at as usize + gl).min(s.len())],
                None => &buf.zero[..gl.min(buf.zero.len())],
            };
            gather_rows(
                (&raw mut g).cast::<core::mem::MaybeUninit<_>>().as_mut(),
                buf.gvalid.as_mut_ptr().cast::<[_; _]>().as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw(buf.gdata.as_mut_ptr().cast()),
                outer,
                idx_s,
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
        let apply_cmp_group =
            |buf: &mut RowTestsScratch, target_group: c_int, into_any: bool| -> Result<(), sift_host::SiftError> {
                for (c, &outer_c) in outer_cols.iter().enumerate().take(ncmps) {
                    let cmp = xt.cmp[c];
                    if cmp.group != target_group {
                        continue;
                    }
                    let mut arm = core::mem::take(&mut buf.arm);
                    let par = use_par.then(|| core::mem::take(&mut buf.par));
                    let res = eval_cmp_rows(
                        buf,
                        &cmp,
                        &*ev.add(cmp.elem as usize),
                        outer_c.as_ref(),
                        par.as_deref(),
                        lo,
                        hi,
                        &mut arm,
                    );
                    if let Some(p) = par {
                        buf.par = p;
                    }
                    res?;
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
sift_pg_base::from_zeros!(CSiftAggStreamIn);
