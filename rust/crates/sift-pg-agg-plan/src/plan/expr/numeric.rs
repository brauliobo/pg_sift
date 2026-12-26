//! Thin C-ABI shim for `src/agg/expr/num.h`, backed by safe `sift_agg_vexpr::num_affine`.

use core::ffi::{c_char, c_int};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_vexpr::num_affine::{
    AFFINE_MAX_FACTORS, AffineCol, DeriveVecBits, affine_is_proper_prefix, combine_derive_validity,
    decode_i256_mag, eval_affine_64, eval_affine_128, eval_affine_256, i128_to_mag, limbs_to_i128,
    parse_scaled_numeric, pow10_i64_exact,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::guard::{opt_slice, opt_slice_mut};
use sift_abi::agg::{SVEC_NUM64, SVEC_NUM128};
use sift_abi::ffi::CSiftI128;
use sift_pg_agg_abi::core_expr_str::{CSiftAggDerive, CSiftVxOut};
use sift_pg_agg_abi::vector::{CSiftBatchSel, CSiftVec};

use crate::plan::common::set_err;

use crate::plan::consts::SVD_NUM_EXPR;
use sift_abi::agg::SVEC_NUM256;

#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
struct CSiftI256 {
    l: [u64; 4],
}

/// Parses a PostgreSQL `numeric_out` string into `(val, scale)` with `<= 18` digits.
///
/// # Safety
/// `s` must be a valid NUL-terminated C string; `v_out` and `scale_out` must be writable.
pub unsafe fn sift_rs_vn_parse_scaled(
    s: *const c_char,
    v_out: *mut i64,
    scale_out: *mut c_int,
) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: `s` is a valid NUL-terminated C string.
    let bytes = unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes();
    let Some((v, scale)) = parse_scaled_numeric(bytes) else {
        return false;
    };
    // SAFETY: caller provides valid output pointers.
    unsafe {
        *v_out = v;
        *scale_out = scale;
    }
    true
}

/// Restores column scales into `d->cond[i].scale` after unpack (`sift_vn_derive_restore`).
///
/// # Safety
/// `d` must be a valid writable `CSiftAggDerive`.
pub unsafe extern "C" fn sift_vn_derive_restore(d: *mut CSiftAggDerive) {
    // SAFETY: `d` is valid.
    let dr = unsafe { &mut *d };
    if dr.kind != SVD_NUM_EXPR {
        return;
    }
    let nc = (dr.ncond as usize).min(AFFINE_MAX_FACTORS);
    for i in 0..nc {
        dr.cond[i].scale = c_int::from(dr.else_bytes[4 * i + 3]);
    }
    dr.src = dr.cond[0];
}

/// Checks whether `a` is a proper factor prefix of `b` (`sift_vn_prefix_of`).
///
/// # Safety
/// `a` and `b` must be valid `CSiftAggDerive` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vn_prefix_of(
    a: *const CSiftAggDerive,
    b: *const CSiftAggDerive,
) -> bool {
    // SAFETY: `a` and `b` are valid.
    let (da, db) = unsafe { (&*a, &*b) };
    if da.kind != SVD_NUM_EXPR || db.kind != SVD_NUM_EXPR {
        return false;
    }
    let a_att = [da.cond[0].attno, da.cond[1].attno, da.cond[2].attno];
    let b_att = [db.cond[0].attno, db.cond[1].attno, db.cond[2].attno];
    affine_is_proper_prefix(
        da.ncond,
        &a_att,
        &da.cval,
        &da.else_bytes,
        db.ncond,
        &b_att,
        &db.cval,
        &db.else_bytes,
    )
}

#[inline]
unsafe fn vec_bits<'a>(v: &'a CSiftVec, words: usize) -> DeriveVecBits<'a> {
    // SAFETY: caller guarantees `v.valid` (when `!v.all_valid`) and `v.nan` (when non-null)
    // cover at least `words` readable `u64` words.
    unsafe {
        DeriveVecBits {
            valid: (!v.all_valid).then(|| opt_slice(v.valid, words)),
            nan: (!v.nan.is_null()).then(|| opt_slice(v.nan, words)),
        }
    }
}

/// Evaluates `SVD_NUM_EXPR` for batch `bs` (`sift_rs_vn_derive`).
///
/// # Safety
/// All pointers must be valid for the batch dimensions (`bs->n_raw <= VEC_LEN`).
pub unsafe fn sift_rs_vn_derive(
    d: *const CSiftAggDerive,
    cond: *const *mut CSiftVec,
    prefix: *const CSiftVec,
    nprefix: c_int,
    bs: *const CSiftBatchSel,
    o: *mut CSiftVxOut,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller passes valid pointers for `d`, `bs`, `o`.
    let (dr, bsel, out) = unsafe { (&*d, &*bs, &mut *o) };
    let n = (bsel.n_raw as usize).min(VEC_LEN);
    let words = n.div_ceil(64);
    let scale = dr.aux as i16;

    if bsel.n_active == 0 {
        out.valid = [0u64; VEC_WORDS];
        out.vec = CSiftVec {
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
        };
        return SiftStatus::Ok;
    }

    let nf = (dr.ncond - nprefix).clamp(0, AFFINE_MAX_FACTORS as c_int) as usize;
    // SAFETY: `cond` has at least `dr.ncond` valid `CSiftVec` pointers.
    let cond_ptrs = unsafe { opt_slice(cond, dr.ncond.max(0) as usize) };
    let mut facs = [AffineCol { x: &[], k: 0, m: 0 }; AFFINE_MAX_FACTORS];
    let mut used = [DeriveVecBits {
        valid: None,
        nan: None,
    }; AFFINE_MAX_FACTORS + 1];
    let mut nused = 0usize;

    for (i, fac) in facs.iter_mut().enumerate().take(nf) {
        let c = nprefix as usize + i;
        // SAFETY: `cond_ptrs[c]` is a valid `CSiftVec` covering `n` `i64` lanes and `words` masks.
        let cv = unsafe { &*cond_ptrs[c] };
        let m = pow10_i64_exact(i32::from(dr.else_bytes[4 * c + 1]));
        // SAFETY: `cv.data` covers `n` readable `i64` elements.
        let x = unsafe { opt_slice(cv.data.cast::<i64>(), n) };
        *fac = AffineCol {
            x,
            k: dr.cval[c],
            m: if dr.else_bytes[4 * c] != 0 { -m } else { m },
        };
        // SAFETY: `cv` masks cover `words` words.
        used[nused] = unsafe { vec_bits(cv, words) };
        nused += 1;
    }

    // SAFETY: `prefix` is null or a valid `CSiftVec`.
    let pre_ref = unsafe { prefix.as_ref() };
    if let Some(pv) = pre_ref {
        // SAFETY: `pv` masks cover `words` words.
        used[nused] = unsafe { vec_bits(pv, words) };
        nused += 1;
    }

    let (all_valid, has_nan) =
        combine_derive_validity(&used[..nused], n, &mut out.valid, &mut out.nan);
    let mut todo = [0u64; VEC_WORDS];
    for (w, tw) in todo.iter_mut().enumerate().take(words) {
        *tw = bsel.mask[w] & out.valid[w];
    }
    out.vec = CSiftVec {
        data: out.data,
        valid: if all_valid {
            ptr::null_mut()
        } else {
            out.valid.as_mut_ptr()
        },
        sel: ptr::null_mut(),
        len: n as u16,
        all_valid,
        dense: true,
        r#type: SVEC_NUM64,
        scale,
        dict: ptr::null(),
        nan: if has_nan {
            out.nan.as_ptr()
        } else {
            ptr::null()
        },
        typid: 0,
        typlen: 0,
        typbyval: false,
    };

    if pre_ref.is_none_or(|p| p.r#type == SVEC_NUM64) {
        // SAFETY: `p.data` and `out.data` cover `n` `i64` elements.
        let pre64 = pre_ref.map(|p| unsafe { opt_slice(p.data.cast::<i64>(), n) });
        // SAFETY: `out.data` holds `n` writable `i64` elements.
        let out64 = unsafe { opt_slice_mut(out.data.cast::<i64>(), n) };
        if eval_affine_64(&facs[..nf], pre64, n, out64) {
            return SiftStatus::Ok;
        }
    }

    out.vec.r#type = SVEC_NUM128;
    if pre_ref.is_none_or(|p| p.r#type != SVEC_NUM256) {
        // SAFETY: `pre_ref` holds `n` `i64` or `CSiftI128` elements; `out.data` holds `n` `CSiftI128`s.
        let (pre64, pre128, out128) = unsafe {
            let p64 = pre_ref
                .filter(|p| p.r#type != SVEC_NUM128)
                .map_or(&[][..], |p| opt_slice(p.data.cast::<i64>(), n));
            let p128 = pre_ref
                .filter(|p| p.r#type == SVEC_NUM128)
                .map_or(&[][..], |p| opt_slice(p.data.cast::<CSiftI128>(), n));
            let o128 = opt_slice_mut(out.data.cast::<CSiftI128>(), n);
            (p64, p128, o128)
        };
        let ok = eval_affine_128(
            &facs[..nf],
            pre_ref.is_some(),
            |r| {
                if !pre128.is_empty() {
                    limbs_to_i128(pre128[r].lo, pre128[r].hi)
                } else {
                    i128::from(pre64[r])
                }
            },
            n,
            &todo,
            |r, lo, hi| out128[r] = CSiftI128 { lo, hi },
        );
        if ok {
            return SiftStatus::Ok;
        }
    }

    // SAFETY: `pre_ref` holds `n` `i64`/`CSiftI128`/`CSiftI256` elements; `out.data` holds `n` `CSiftI256`s.
    let (pre64, pre128, pre256, out256) = unsafe {
        let p64 = pre_ref
            .filter(|p| p.r#type != SVEC_NUM128 && p.r#type != SVEC_NUM256)
            .map_or(&[][..], |p| opt_slice(p.data.cast::<i64>(), n));
        let p128 = pre_ref
            .filter(|p| p.r#type == SVEC_NUM128)
            .map_or(&[][..], |p| opt_slice(p.data.cast::<CSiftI128>(), n));
        let p256 = pre_ref
            .filter(|p| p.r#type == SVEC_NUM256)
            .map_or(&[][..], |p| opt_slice(p.data.cast::<CSiftI256>(), n));
        let o256 = opt_slice_mut(out.data.cast::<CSiftI256>(), n);
        (p64, p128, p256, o256)
    };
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
    out.vec.r#type = SVEC_NUM256;
    SiftStatus::Ok
}
