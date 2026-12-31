use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::common::set_err;
use crate::plan::consts::SVD_NUM_EXPR;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::SVEC_NUM256;
use sift_abi::agg::{SVEC_NUM64, SVEC_NUM128};
use sift_abi::ffi::CSiftI128;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::num_affine::{
    AFFINE_MAX_FACTORS, AffineCol, AffineIsProperPrefixArgs, DeriveVecBits, affine_is_proper_prefix,
    combine_derive_validity, decode_i256_mag, eval_affine_64, eval_affine_128, eval_affine_256, i128_to_mag,
    limbs_to_i128, parse_scaled_numeric, pow10_i64_exact,
};
use sift_pg_agg_abi::core_expr_str::{CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec, CSiftVecParts};
use sift_vec::{VEC_LEN, VEC_WORDS};
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
struct CSiftI256 {
    l: [u64; 4],
}
pub unsafe fn sift_rs_vn_parse_scaled(s: *const c_char, v_out: &mut i64, scale_out: &mut c_int) -> bool {
    if s.is_null() {
        return false;
    }
    let bytes = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes();
    let Some((v, scale)) = parse_scaled_numeric(bytes) else {
        return false;
    };
    *v_out = v;
    *scale_out = scale;
    true
}
pub fn sift_vn_derive_restore(dr: &mut CSiftAggDerive) {
    if dr.kind != SVD_NUM_EXPR {
        return;
    }
    let nc = (dr.ncond as usize).min(AFFINE_MAX_FACTORS);
    for i in 0..nc {
        dr.cond[i].scale = c_int::from(dr.else_bytes[4 * i + 3]);
    }
    dr.src = dr.cond[0];
}
pub unsafe extern "C" fn sift_vn_prefix_of(a: *const CSiftAggDerive, b: *const CSiftAggDerive) -> bool {
    let (da, db) = unsafe { (&*a, &*b) };
    if da.kind != SVD_NUM_EXPR || db.kind != SVD_NUM_EXPR {
        return false;
    }
    let a_att = [da.cond[0].attno, da.cond[1].attno, da.cond[2].attno];
    let b_att = [db.cond[0].attno, db.cond[1].attno, db.cond[2].attno];
    affine_is_proper_prefix(AffineIsProperPrefixArgs {
        a_ncond: da.ncond,
        a_attnos: &a_att,
        a_cval: &da.cval,
        a_else: &da.else_bytes,
        b_ncond: db.ncond,
        b_attnos: &b_att,
        b_cval: &db.cval,
        b_else: &db.else_bytes,
    })
}
#[inline]
fn vec_bits<'a>(v: &'a CSiftVec, words: usize) -> DeriveVecBits<'a> {
    unsafe {
        DeriveVecBits {
            valid: (!v.all_valid).then(|| opt_slice(v.valid_mut_ptr(), words)),
            nan: (!v.nan_ptr().is_null()).then(|| opt_slice(v.nan_ptr(), words)),
        }
    }
}
pub unsafe fn sift_rs_vn_derive(
    d: *const CSiftAggDerive,
    cond: *const *mut CSiftVec,
    prefix: *const CSiftVec,
    nprefix: c_int,
    bs: *const CSiftBatchSel,
    o: *mut CSiftVxOut,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (dr, bsel, out) = (&*d, &*bs, &mut *o);
        let n = (bsel.n_raw as usize).min(VEC_LEN);
        let words = n.div_ceil(64);
        let scale = dr.aux as i16;
        if bsel.n_active == 0 {
            out.valid = [0u64; VEC_WORDS];
            out.vec = CSiftVec::from_parts(CSiftVecParts {
                data: out.data,
                valid: out.valid.as_mut_ptr(),
                sel: ptr::null_mut(),
                len: n as u16,
                all_valid: false,
                dense: true,
                r#type: SVEC_NUM64,
                scale,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            })
            .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_NUM64));
            return SiftStatus::Ok;
        }
        let nf = (dr.ncond - nprefix).clamp(0, AFFINE_MAX_FACTORS as i32) as usize;
        let cond_ptrs = opt_slice(cond, dr.ncond.max(0) as usize);
        let mut facs = [AffineCol { x: &[], k: 0, m: 0 }; AFFINE_MAX_FACTORS];
        let mut used = [DeriveVecBits { valid: None, nan: None }; AFFINE_MAX_FACTORS + 1];
        let mut nused = 0usize;
        for (i, fac) in facs.iter_mut().enumerate().take(nf) {
            let c = nprefix as usize + i;
            let cv = &*cond_ptrs[c];
            let m = pow10_i64_exact(i32::from(dr.else_bytes[4 * c + 1]));
            let x = {
                let ptr: *const i64 = cv.data_mut_ptr().cast();
                opt_slice(ptr, n)
            };
            *fac = AffineCol { x, k: dr.cval[c], m: if dr.else_bytes[4 * c] != 0 { -m } else { m } };
            used[nused] = vec_bits(cv, words);
            nused += 1;
        }
        let pre_ref = prefix.as_ref();
        if let Some(pv) = pre_ref {
            used[nused] = vec_bits(pv, words);
            nused += 1;
        }
        let (valid, nan, all_valid, has_nan) = combine_derive_validity(&used[..nused], n);
        out.valid = valid;
        out.nan = nan;
        let mut todo = [0u64; VEC_WORDS];
        for (w, tw) in todo.iter_mut().enumerate().take(words) {
            *tw = bsel.mask[w] & out.valid[w];
        }
        out.vec = CSiftVec::from_parts(CSiftVecParts {
            data: out.data,
            valid: if all_valid { ptr::null_mut() } else { out.valid.as_mut_ptr() },
            sel: ptr::null_mut(),
            len: n as u16,
            all_valid,
            dense: true,
            r#type: SVEC_NUM64,
            scale,
            dict: ptr::null(),
            nan: if has_nan { out.nan.as_ptr() } else { ptr::null() },
            typid: 0,
            typlen: 0,
            typbyval: false,
        })
        .unwrap_or_else(|_| CSiftVec::empty_typed(SVEC_NUM64));
        #[inline]
        unsafe fn pre_slice<'a, T>(pre: Option<&CSiftVec>, n: usize, keep: impl FnOnce(u32) -> bool) -> &'a [T] {
            pre.filter(|p| keep(p.ty())).map_or(&[], |p| {
                let ptr: *const T = p.data_mut_ptr().cast();
                unsafe { opt_slice(ptr, n) }
            })
        }
        #[inline]
        unsafe fn out_slice<'a, T>(out: &mut CSiftVxOut, n: usize) -> &'a mut [T] {
            let ptr: *mut T = out.data.cast();
            unsafe { opt_slice_mut(ptr, n) }
        }
        if pre_ref.is_none_or(|p| p.ty() == SVEC_NUM64) {
            let pre64 = pre_ref.map(|p| {
                let ptr: *const i64 = p.data_mut_ptr().cast();
                opt_slice(ptr, n)
            });
            let out64 = out_slice::<i64>(out, n);
            if eval_affine_64(&facs[..nf], pre64, n, out64) {
                return SiftStatus::Ok;
            }
        }
        if let Ok(v) = CSiftVec::from_parts(CSiftVecParts { r#type: SVEC_NUM128, ..out.vec.parts() }) {
            out.vec = v;
        }
        if pre_ref.is_none_or(|p| p.ty() != SVEC_NUM256) {
            let pre64 = pre_slice::<i64>(pre_ref, n, |t| t != SVEC_NUM128);
            let pre128 = pre_slice::<CSiftI128>(pre_ref, n, |t| t == SVEC_NUM128);
            let out128 = out_slice::<CSiftI128>(out, n);
            let ok = eval_affine_128(
                &facs[..nf],
                pre_ref.is_some(),
                |r| {
                    if !pre128.is_empty() { limbs_to_i128(pre128[r].lo, pre128[r].hi) } else { i128::from(pre64[r]) }
                },
                n,
                &todo,
                |r, lo, hi| out128[r] = CSiftI128 { lo, hi },
            );
            if ok {
                return SiftStatus::Ok;
            }
        }
        let pre64 = pre_slice::<i64>(pre_ref, n, |t| t != SVEC_NUM128 && t != SVEC_NUM256);
        let pre128 = pre_slice::<CSiftI128>(pre_ref, n, |t| t == SVEC_NUM128);
        let pre256 = pre_slice::<CSiftI256>(pre_ref, n, |t| t == SVEC_NUM256);
        let out256 = out_slice::<CSiftI256>(out, n);
        let ok256 = eval_affine_256(
            &facs[..nf],
            pre_ref.is_some(),
            |r| {
                if !pre256.is_empty() {
                    decode_i256_mag(pre256[r].l)
                } else if !pre128.is_empty() {
                    i128_to_mag(limbs_to_i128(pre128[r].lo, pre128[r].hi))
                } else {
                    i128_to_mag(i128::from(pre64[r]))
                }
            },
            n,
            &todo,
            |r, l| out256[r] = CSiftI256 { l },
        );
        if !ok256 {
            return set_err(
                err,
                SiftStatus::ErrRange,
                "a numeric expression is out of the range the aggregate scan computes",
                Some("Run the statement with sift.enable_agg = off."),
            );
        }
        if let Ok(v) = CSiftVec::from_parts(CSiftVecParts { r#type: SVEC_NUM256, ..out.vec.parts() }) {
            out.vec = v;
        }
        SiftStatus::Ok
    }
}
