use crate::guard::{opt_slice, opt_slice_mut};
use crate::hooks::{
    vx_abs_i16, vx_add_f32, vx_add_i16, vx_div_f32, vx_div_i16, vx_mod_i16, vx_mul_f32, vx_mul_i16,
    vx_neg_i16, vx_sub_f32, vx_sub_i16,
};
use crate::plan::consts::{
    VEXPR_ADD_ID as VEXPR_ADD, VEXPR_DIV_ID as VEXPR_DIV, VEXPR_MOD_ID as VEXPR_MOD,
    VEXPR_MUL_ID as VEXPR_MUL, VEXPR_NEG_ID as VEXPR_NEG, VEXPR_SUB_ID as VEXPR_SUB,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::SVEC_DICT32;
use sift_agg_vexpr::ext::{
    SubstrPlan, cmp_bytes_with_op, concat_strict_valid, copy_valid_masked, drop_dead_valid,
    like_ascii_ic, mask_before_fail, plan_substr, substr_ascii_slice, tail_mask_u16, valid_word,
    words_for_rows,
};
use sift_pg_agg_abi::core_vexpr_kern::CVexprFail;
use sift_pg_agg_abi::vector::make_strview;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec};
use sift_pg_base::abi::sift_types::SiftGranuleDict as CSiftGranuleDict;
use sift_shred::has_high_byte;
const E_SUBSTR: u8 = 9;
unsafe extern "C" {
    fn pg_mblen(mbstr: *const c_char) -> c_int;
}
#[inline]
fn vec_valid_opt(v: &CSiftVec, nw: usize) -> Option<&[u64]> {
    if v.all_valid || v.valid.is_null() {
        None
    } else {
        Some(unsafe { opt_slice(v.valid, nw) })
    }
}
#[inline]
fn note_fail(f: &mut CVexprFail, row: i32, kind: u8) {
    if row < f.row {
        f.row = row;
        f.kind = kind;
    }
}
pub unsafe fn vx_ext_load_str_col(d: *mut CSiftVec, src: *const CSiftVec, n: u16) {
    unsafe {
        let (dst, s) = (&mut *d, &*src);
        let nw = words_for_rows(n);
        let tail = tail_mask_u16(n);
        let out = {
            let ptr: *mut CSiftStrView = dst.data.cast();
            opt_slice_mut(ptr, n as usize)
        };
        dst.all_valid = s.all_valid;
        if s.all_valid {
            dst.valid = ptr::null_mut();
        } else {
            let (dv, sv) = (opt_slice_mut(dst.valid, nw), opt_slice(s.valid, nw));
            copy_valid_masked(dv, sv, n);
        }
        if s.r#type == SVEC_DICT32 || !s.dict.is_null() {
            let (dict, codes, s_valid) = (
                &*s.dict.cast::<CSiftGranuleDict>(),
                {
                    let ptr: *const u32 = s.data.cast();
                    opt_slice(ptr, n as usize)
                },
                vec_valid_opt(s, nw),
            );
            for w in 0..nw {
                let mut m = valid_word(s_valid, w, nw, tail);
                while m != 0 {
                    let row = 64 * w + m.trailing_zeros() as usize;
                    m &= m - 1;
                    out[row] = make_strview(dict.value(codes[row]));
                }
            }
        } else if n > 0 {
            let src_views = {
                let ptr: *const CSiftStrView = s.data.cast();
                opt_slice(ptr, n as usize)
            };
            out.copy_from_slice(src_views);
        }
    }
}
pub unsafe fn vx_ext_load_str_const(d: *mut CSiftVec, sv: *const CSiftStrView, n: u16) {
    unsafe {
        let (dst, val) = (&mut *d, *sv);
        dst.all_valid = true;
        dst.valid = ptr::null_mut();
        let out = {
            let ptr: *mut CSiftStrView = dst.data.cast();
            opt_slice_mut(ptr, n as usize)
        };
        out.fill(val);
    }
}
#[derive(Debug)]
pub struct VxExtArithI16Args {
    pub o: *mut i32,
    pub x: *const i32,
    pub y: *const i32,
    pub c: i32,
    pub bk: bool,
    pub code: u32,
    pub chk: *const u64,
    pub n: u16,
    pub f: *mut CVexprFail,
}
pub unsafe fn vx_ext_arith_i16(
    VxExtArithI16Args {
        o,
        x,
        y,
        c,
        bk,
        code,
        chk,
        n,
        f,
    }: VxExtArithI16Args,
) {
    unsafe {
        match code {
            VEXPR_ADD => vx_add_i16(o, x, y, c, bk, chk, n, f),
            VEXPR_SUB => vx_sub_i16(o, x, y, c, bk, chk, n, f),
            VEXPR_MUL => vx_mul_i16(o, x, y, c, bk, chk, n, f),
            VEXPR_DIV => vx_div_i16(o, x, y, c, bk, chk, n, f),
            VEXPR_MOD => vx_mod_i16(o, x, y, c, bk, chk, n, f),
            VEXPR_NEG => vx_neg_i16(o, x, chk, n, f),
            _ => vx_abs_i16(o, x, chk, n, f),
        }
    }
}
#[derive(Debug)]
pub struct VxExtArithF32Args {
    pub o: *mut f64,
    pub x: *const f64,
    pub y: *const f64,
    pub c: f64,
    pub bk: bool,
    pub code: u32,
    pub chk: *const u64,
    pub n: u16,
    pub f: *mut CVexprFail,
}
pub unsafe fn vx_ext_arith_f32(
    VxExtArithF32Args {
        o,
        x,
        y,
        c,
        bk,
        code,
        chk,
        n,
        f,
    }: VxExtArithF32Args,
) {
    unsafe {
        match code {
            VEXPR_ADD => vx_add_f32(o, x, y, c, bk, chk, n, f),
            VEXPR_SUB => vx_sub_f32(o, x, y, c, bk, chk, n, f),
            VEXPR_MUL => vx_mul_f32(o, x, y, c, bk, chk, n, f),
            _ => vx_div_f32(o, x, y, c, bk, chk, n, f),
        }
    }
}
pub unsafe fn sift_rs_vx_before_fail(
    out: *mut u64,
    m: *const u64,
    fail: &CVexprFail,
    nw: c_int,
) -> *const u64 {
    if fail.row == i32::MAX {
        return m;
    }
    let words = nw.max(0) as usize;
    let (dst, src) = unsafe { (opt_slice_mut(out, words), opt_slice(m, words)) };
    mask_before_fail(dst, src, fail.row);
    out.cast_const()
}
pub unsafe fn sift_rs_vx_drop_dead(d: *mut CSiftVec, buf: *mut u64, f: &CVexprFail, n: u16) {
    unsafe {
        let (fail, dst) = (f, &mut *d);
        if fail.row == i32::MAX {
            return;
        }
        let nw = words_for_rows(n);
        let (sv, out) = (vec_valid_opt(dst, nw), opt_slice_mut(buf, nw));
        drop_dead_valid(sv, out, fail.row, n);
        dst.valid = buf;
        dst.all_valid = false;
    }
}
pub unsafe fn sift_rs_vx_cmp_str_byte(
    av_v: &CSiftVec,
    b: *const CSiftVec,
    bc: *const CSiftStrView,
    bk: bool,
    cmp: u32,
    act: *const u64,
    n: u16,
    true_out: *mut u64,
) {
    unsafe {
        let nw = words_for_rows(n);
        let tail = tail_mask_u16(n);
        let n_u = n as usize;
        let (av_vec, av, a_valid, bv, b_valid, bc_bytes, act_s, out_s) = {
            let av_s = {
                let ptr: *const CSiftStrView = av_v.data.cast();
                opt_slice(ptr, n_u)
            };
            let a_val = vec_valid_opt(av_v, nw);
            let (bv_s, b_val) = if bk {
                (&[][..], None)
            } else {
                let bv_v = &*b;
                (
                    {
                        let ptr: *const CSiftStrView = bv_v.data.cast();
                        opt_slice(ptr, n_u)
                    },
                    vec_valid_opt(bv_v, nw),
                )
            };
            let bc_b = if bk { (*bc).as_bytes() } else { &[] };
            (
                av_v,
                av_s,
                a_val,
                bv_s,
                b_val,
                bc_b,
                opt_slice(act, nw),
                opt_slice_mut(true_out, nw),
            )
        };
        let _ = av_vec;
        for w in 0..nw {
            let mut rows = act_s[w]
                & valid_word(a_valid, w, nw, tail)
                & if bk {
                    !0u64
                } else {
                    valid_word(b_valid, w, nw, tail)
                };
            let mut res = 0u64;
            while rows != 0 {
                let bit = rows.trailing_zeros() as usize;
                rows &= rows - 1;
                let row = 64 * w + bit;
                let (ab, bb) = (
                    av[row].as_bytes(),
                    if bk { bc_bytes } else { bv[row].as_bytes() },
                );
                res |= u64::from(cmp_bytes_with_op(ab, bb, cmp)) << bit;
            }
            out_s[w] = res;
        }
    }
}
pub unsafe fn sift_rs_vx_str_substr(
    d: *mut CSiftVec,
    a: &CSiftVec,
    start: &CSiftVec,
    cnt: &CSiftVec,
    has_cnt: bool,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
) {
    unsafe {
        let nw = words_for_rows(n);
        let n_u = n as usize;
        let (inp, st, ln, out, chk_s, fail) = (
            {
                let ptr: *const CSiftStrView = a.data.cast();
                opt_slice(ptr, n_u)
            },
            {
                let ptr: *const i32 = start.data.cast();
                opt_slice(ptr, n_u)
            },
            if has_cnt {
                {
                    let ptr: *const i32 = cnt.data.cast();
                    opt_slice(ptr, n_u)
                }
            } else {
                &[]
            },
            {
                let ptr: *mut CSiftStrView = (*d).data.cast();
                opt_slice_mut(ptr, n_u)
            },
            opt_slice(chk, nw),
            &mut *f,
        );
        let empty_sv = CSiftStrView::empty();
        for (w, &mask_word) in chk_s.iter().enumerate() {
            let mut m = mask_word;
            while m != 0 {
                let row = 64 * w + m.trailing_zeros() as usize;
                m &= m - 1;
                fail.at = row as i32;
                let bytes = inp[row].as_bytes();
                let slen = bytes.len() as u32;
                let s_pos = i64::from(st[row]);
                let l_len = if has_cnt { i64::from(ln[row]) } else { 0 };
                let (s1, take) = match plan_substr(s_pos, l_len, has_cnt) {
                    SubstrPlan::NegLenError => {
                        note_fail(fail, row as i32, E_SUBSTR);
                        out[row] = empty_sv;
                        continue;
                    }
                    SubstrPlan::Empty => {
                        out[row] = empty_sv;
                        continue;
                    }
                    SubstrPlan::Slice { s1, take } => (s1, take),
                };
                let sub: &[u8] = if !has_high_byte(bytes) {
                    let (bstart, blen) = substr_ascii_slice(slen, s1, take, has_cnt);
                    &bytes[bstart..bstart + blen]
                } else {
                    let mut pos = 0u32;
                    let mut skip = s1 - 1;
                    while skip > 0 && pos < slen {
                        let step = (pg_mblen(bytes[pos as usize..].as_ptr().cast()) as u32)
                            .min(slen - pos);
                        pos += step;
                        skip -= 1;
                    }
                    if pos >= slen {
                        &[]
                    } else if !has_cnt {
                        &bytes[pos as usize..]
                    } else {
                        let mut end = pos;
                        let mut left = take;
                        while left > 0 && end < slen {
                            let step = (pg_mblen(bytes[end as usize..].as_ptr().cast()) as u32)
                                .min(slen - end);
                            end += step;
                            left -= 1;
                        }
                        &bytes[pos as usize..end as usize]
                    }
                };
                out[row] = make_strview(sub);
            }
        }
    }
}
pub fn sift_rs_vx_like_ascii_ic(
    shape: u32,
    c_ctype: bool,
    has_ik: bool,
    needle: &[u8],

    s: &[u8],
) -> i32 {
    let (nd, sb) = (needle, s);
    like_ascii_ic(shape, c_ctype, has_ik, nd, sb)
}
pub unsafe fn sift_rs_vx_concat_valid(
    dst: &mut CSiftVec,
    av: &CSiftVec,
    bv: &CSiftVec,
    strict: bool,
    n: u16,
) {
    unsafe {
        if strict {
            dst.all_valid = av.all_valid && bv.all_valid;
            if dst.all_valid {
                dst.valid = ptr::null_mut();
            } else {
                let nw = words_for_rows(n);
                let (a_val, b_val, d_val) = (
                    vec_valid_opt(av, nw),
                    vec_valid_opt(bv, nw),
                    opt_slice_mut(dst.valid, nw),
                );
                concat_strict_valid(a_val, b_val, d_val, n);
            }
        } else {
            dst.all_valid = true;
            dst.valid = ptr::null_mut();
        }
    }
}
pub fn sift_rs_vx_vword(v: &CSiftVec, w: c_int, n: u16) -> u64 {
    let nw = words_for_rows(n);
    let tail = tail_mask_u16(n);
    let v_opt = vec_valid_opt(v, nw);
    valid_word(v_opt, w as usize, nw, tail)
}
