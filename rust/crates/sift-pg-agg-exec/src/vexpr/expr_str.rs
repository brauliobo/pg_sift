use crate::abi::vec::{CSiftBatchSel, CSiftStrView, SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_STRVIEW, make_strview};
use crate::consts::{SIFT_AGG_ELSE_BYTES, SIFT_AGG_MAX_CASE, SVD_CASE_STR, SVD_STRLEN, SVD_URL_HOST};
use crate::guard::opt_slice;
use crate::shared::exec_abi_vec::{CSiftVec, CSiftVecParts};
pub use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::views::{VecView, VecViewMut};
use core::ffi::c_int;
use sift_abi::HostMemCtx;
use sift_abi::agg::DERIVE_EXTRACT as SVD_EXTRACT;
use sift_agg_vexpr::ext::{check_affine_range, eval_derive_extract, prepare_strlen_valid, set_valid_bit};
use sift_agg_vexpr::{url_host, utf8_char_len};
pub use sift_pg_base::abi::agg_types::CSiftAggDerive;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};
/// C-ABI mirror of `SiftVxOut` in `src/agg/expr/pg.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVxOut {
    pub vec: CSiftVec,
    pub data: *mut u8,
    pub valid: [u64; VEC_WORDS],
    pub nan: [u64; VEC_WORDS],
}
#[cfg(feature = "host-pg")]
pub fn sift_vx_str_init() {}
pub fn sift_vx_utf8_len(p: &[u8]) -> u32 {
    utf8_char_len(p) as u32
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_strview(p: *const u8, len: u32) -> CSiftStrView {
    if p.is_null() {
        return CSiftStrView { len, ..CSiftStrView::empty() };
    }
    make_strview(unsafe { crate::guard::opt_slice(p, len as usize) })
}
#[cfg(feature = "host-pg")]
pub unsafe fn sift_vx_out_init_sized(
    o: *mut CSiftVxOut,
    cx: McxtRef<'_>,
    elem_bytes: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if let Some(o) = o.as_mut() {
            init_output(o, cx.as_ptr().as_ref(), elem_bytes)?;
        }
    }
    Ok(())
}
crate::pg_safe_fns! {
    init_output(o: &mut CSiftVxOut, cx: Option<&HostMemCtx>, elem_bytes: usize) -> Result<(), sift_host::SiftError> => {
    {
        sift_pg_base::guard::opt_slice_mut(core::ptr::from_mut(o).cast::<u8>(), size_of::<CSiftVxOut>()).fill(0);
        let total = VEC_LEN.saturating_mul(elem_bytes).saturating_add(VEC_PAD);
        let cx_ptr = cx.map_or(core::ptr::null_mut(), |c| core::ptr::from_ref(c).cast_mut());
        o.data = palloc_aligned_in_checked(cx_ptr, total, VEC_ALIGN, true)?.cast();
    };
    Ok(())
};
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vx_out_init(o: *mut CSiftVxOut, cx: *mut HostMemCtx) {
    unsafe {
        if let Some(o) = o.as_mut() {
            sift_pg_base::pg::error::callback_result(init_output(o, cx.as_ref(), 32));
        }
    }
}
crate::pg_safe_fns! {
#[inline]
    make_out_vec(o: &mut CSiftVxOut, n_raw: u16, all_valid: bool, vtype: u32) => {
    let valid_ptr = o.valid.as_mut_ptr();
    // SAFETY: `o.data` and `o.valid` are initialized for `n_raw` lanes by `sift_vx_out_init_sized`.
    o.vec = {
        sift_pg_base::pg::error::callback_result(CSiftVec::from_parts(CSiftVecParts {
            data: o.data,
            valid: valid_ptr,
            len: n_raw,
            all_valid,
            r#type: vtype,
            dense: true,
            ..Default::default()
        }))
    };
};
}
macro_rules! with_int_col {
    ($v:expr, |$get:ident| $body:expr) => {
        match $v.ty() {
            SVEC_I32 => {
                let s = $v.i32s();
                let $get = |r: usize| i64::from(s[r]);
                $body
            }
            SVEC_BOOL => {
                let s = $v.u8s();
                let $get = |r: usize| i64::from(s[r]);
                $body
            }
            _ => {
                let s = $v.i64s();
                let $get = |r: usize| s[r];
                $body
            }
        }
    };
}
fn filter_eq_mask(hold: &mut [u64], n_raw: usize, v: &VecView<'_>, target: i64) {
    if let Some(vs) = v.valid() {
        for (hw, &vw) in hold.iter_mut().zip(vs) {
            *hw &= vw;
        }
    }
    with_int_col!(v, |get| {
        for (w, hw) in hold.iter_mut().enumerate() {
            let (mut bits, mut out) = (*hw, 0u64);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let r = w * 64 + bit;
                if r < n_raw && get(r) == target {
                    out |= 1u64 << bit;
                }
            }
            *hw = out;
        }
    });
}
pub unsafe extern "C" fn sift_vx_derive(
    d: *const CSiftAggDerive,
    src: *const CSiftVec,
    cond: *const *mut CSiftVec,
    bs: *const CSiftBatchSel,
    out: *mut CSiftVxOut,
) {
    // SAFETY: caller passes valid `d`, `src`, `bs`, writable `out`, and `cond` for `SVD_CASE_STR`.
    unsafe {
        let (Some(d_ref), Some(src_ref), Some(bs_ref), Some(o)) = (d.as_ref(), src.as_ref(), bs.as_ref(), out.as_mut())
        else {
            return;
        };
        let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
        let nw = n_raw.div_ceil(64);
        let src_v = VecView::with_len(src_ref, n_raw);
        let all_valid = bs_ref.all_active && src_v.all_valid();
        let src_valid = src_v.valid();
        o.valid.fill(0);
        let ty = match d_ref.kind {
            SVD_STRLEN | SVD_EXTRACT => SVEC_I64,
            SVD_URL_HOST | SVD_CASE_STR => SVEC_STRVIEW,
            _ => return,
        };
        make_out_vec(o, bs_ref.n_raw, all_valid, ty);
        let mut output = VecViewMut::with_len(&mut o.vec, n_raw);
        match d_ref.kind {
            SVD_STRLEN => {
                let (sv, oi) = (src_v.strviews(), output.i64s_mut());
                o.valid = prepare_strlen_valid(&bs_ref.mask, src_valid, n_raw, oi);
                if !d_ref.utf8 && all_valid {
                    for (dst, s) in oi.iter_mut().zip(sv) {
                        *dst = i64::from(s.len);
                    }
                } else {
                    for (w, &vw) in o.valid.iter().enumerate().take(nw) {
                        let mut v = vw;
                        while v != 0 {
                            let r = w * 64 + v.trailing_zeros() as usize;
                            v &= v - 1;
                            if r < n_raw {
                                oi[r] = if d_ref.utf8 {
                                    utf8_char_len(sv[r].as_bytes()) as i64
                                } else {
                                    i64::from(sv[r].len)
                                };
                            }
                        }
                    }
                }
            }
            SVD_URL_HOST => {
                let (sv, ov) = (src_v.strviews(), output.slice_mut::<CSiftStrView>());
                for (w, &mw) in bs_ref.mask.iter().enumerate().take(nw) {
                    let mut bits = mw;
                    while bits != 0 {
                        let r = w * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        if r >= n_raw {
                            continue;
                        }
                        let ok = src_valid.is_none_or(|vs| ((vs[w] >> (r & 63)) & 1) != 0);
                        ov[r] = if ok {
                            let (host_slice, matched) = url_host(sv[r].as_bytes());
                            if matched { make_strview(host_slice) } else { sv[r] }
                        } else {
                            sv[r]
                        };
                        set_valid_bit(&mut o.valid, r, ok);
                    }
                }
            }
            SVD_EXTRACT => {
                let oi = output.i64s_mut();
                let (all_ok, valid) = with_int_col!(&src_v, |get| eval_derive_extract(
                    &bs_ref.mask,
                    src_valid,
                    n_raw,
                    d_ref.aux,
                    get,
                    oi
                ));
                o.valid = valid;
                o.vec.all_valid = all_ok && bs_ref.all_active;
            }
            SVD_CASE_STR => {
                let else_len = d_ref.else_len.clamp(0, SIFT_AGG_ELSE_BYTES as c_int) as usize;
                let ncond = d_ref.ncond.clamp(0, SIFT_AGG_MAX_CASE as c_int) as usize;
                let (sv, ov, else_view, conds) = (
                    src_v.strviews(),
                    output.slice_mut::<CSiftStrView>(),
                    make_strview(&d_ref.else_bytes[..else_len]),
                    opt_slice(cond, ncond),
                );
                let mut hold = [0u64; VEC_WORDS];
                hold[..nw].copy_from_slice(&bs_ref.mask[..nw]);
                for (i, &cptr) in conds.iter().enumerate() {
                    filter_eq_mask(&mut hold[..nw], n_raw, &VecView::with_len(&*cptr, n_raw), d_ref.cval[i]);
                }
                for (w, &mw) in bs_ref.mask.iter().enumerate().take(nw) {
                    let mut bits = mw;
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let r = w * 64 + bit;
                        if r < n_raw {
                            let matched = ((hold[w] >> bit) & 1) != 0;
                            ov[r] = if matched { sv[r] } else { else_view };
                            set_valid_bit(
                                &mut o.valid,
                                r,
                                !matched || src_valid.is_none_or(|vs| ((vs[w] >> bit) & 1) != 0),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}
pub extern "C" fn sift_vx_affine_check_range(
    key: Option<&CSiftVec>,
    bs: Option<&CSiftBatchSel>,
    lo: i64,
    hi: i64,
) -> bool {
    let (Some(key_ref), Some(bs_ref)) = (key, bs) else {
        return true;
    };
    let n_raw = usize::from(bs_ref.n_raw).min(VEC_LEN);
    // SAFETY: caller passes valid `key` covering `bs.n_raw` rows.
    let kv = VecView::with_len(key_ref, n_raw);
    with_int_col!(&kv, |get| check_affine_range(&bs_ref.mask, kv.valid(), n_raw, lo, hi, get))
}
