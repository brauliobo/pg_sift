//! Thin C-ABI shim for `src/agg/vexpr/{ext_exec,ext_node}.c`, backed by safe
//! `sift_agg_vexpr::ext_ops` and `sift_shred::has_high_byte`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_agg_vexpr::ext_ops::{
    SubstrPlan, cmp_bytes_with_op, concat_strict_valid, copy_valid_masked, drop_dead_valid,
    like_ascii_ic, mask_before_fail, plan_substr, substr_ascii_slice, tail_mask_u16, valid_word,
    words_for_rows,
};
use sift_shred::has_high_byte;

use crate::agg_exec_f2_ffi::expr_str::sift_vx_strview;
use crate::agg_exec_f2_ffi::vexpr_kern::{
    CVexprFail, vx_abs_i16, vx_add_f32, vx_add_i16, vx_div_f32, vx_div_i16, vx_mod_i16, vx_mul_f32,
    vx_mul_i16, vx_neg_i16, vx_sub_f32, vx_sub_i16,
};
use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec, SVEC_DICT32};
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::guard::{opt_slice, opt_slice_mut};

const VOP_ADD: u32 = 4;
const VOP_SUB: u32 = 5;
const VOP_MUL: u32 = 6;
const VOP_DIV: u32 = 7;
const VOP_NEG: u32 = 8;
const VOP_MOD: u32 = 33;

const E_SUBSTR: u8 = 9;

unsafe extern "C" {
    fn pg_mblen(mbstr: *const c_char) -> c_int;
}

#[inline]
unsafe fn vec_valid_opt(v: &CSiftVec, nw: usize) -> Option<&[u64]> {
    if v.all_valid || v.valid.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `v.valid` covers `nw` readable words.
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

/// Loads a string or dictionary column into `d` (`vx_ext_load_str_col`).
///
/// # Safety
/// `d` and `src` must be valid `CSiftVec` pointers for `n` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vx_ext_load_str_col(d: *mut CSiftVec, src: *const CSiftVec, n: u16) {
    // SAFETY: `d` and `src` are valid; buffers cover `n` rows and `nw` words.
    let (dst, s) = unsafe { (&mut *d, &*src) };
    let nw = words_for_rows(n);
    let tail = tail_mask_u16(n);
    // SAFETY: `dst.data` holds `n` writable `CSiftStrView` slots.
    let out = unsafe { opt_slice_mut(dst.data.cast::<CSiftStrView>(), n as usize) };
    dst.all_valid = s.all_valid;
    if s.all_valid {
        dst.valid = ptr::null_mut();
    } else {
        // SAFETY: `dst.valid` and `s.valid` cover `nw` words.
        let (dv, sv) = unsafe { (opt_slice_mut(dst.valid, nw), opt_slice(s.valid, nw)) };
        copy_valid_masked(dv, sv, n);
    }
    if s.r#type == SVEC_DICT32 || !s.dict.is_null() {
        // SAFETY: `s.dict`, `s.data`, and validity words cover `n` rows.
        let (dict, codes, s_valid) = unsafe {
            (
                &*s.dict.cast::<CSiftGranuleDict>(),
                opt_slice(s.data.cast::<u32>(), n as usize),
                vec_valid_opt(s, nw),
            )
        };
        for w in 0..nw {
            let mut m = valid_word(s_valid, w, nw, tail);
            while m != 0 {
                let row = 64 * w + m.trailing_zeros() as usize;
                m &= m - 1;
                let c = codes[row] as usize;
                // SAFETY: `dict.off` covers `c + 1` and `dict.bytes` covers `off0..off1`.
                unsafe {
                    let off0 = *dict.off.add(c) as usize;
                    let off1 = *dict.off.add(c + 1) as usize;
                    out[row] =
                        sift_vx_strview(dict.bytes.add(off0).cast::<u8>(), (off1 - off0) as u32);
                }
            }
        }
    } else if n > 0 {
        // SAFETY: `s.data` holds `n` readable `CSiftStrView` items.
        let src_views = unsafe { opt_slice(s.data.cast::<CSiftStrView>(), n as usize) };
        out.copy_from_slice(src_views);
    }
}

/// Broadcasts string constant `sv` into `d` (`vx_ext_load_str_const`).
///
/// # Safety
/// `d` and `sv` must be valid pointers for `n` rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vx_ext_load_str_const(d: *mut CSiftVec, sv: *const CSiftStrView, n: u16) {
    // SAFETY: `d` and `sv` are valid; `d.data` holds `n` writable `CSiftStrView` slots.
    let (dst, val) = unsafe { (&mut *d, *sv) };
    dst.all_valid = true;
    dst.valid = ptr::null_mut();
    // SAFETY: `dst.data` holds `n` writable `CSiftStrView` elements.
    let out = unsafe { opt_slice_mut(dst.data.cast::<CSiftStrView>(), n as usize) };
    out.fill(val);
}

/// Dispatches 16-bit integer arithmetic opcodes (`vx_ext_arith_i16`).
///
/// # Safety
/// All pointers must be valid for `n` lanes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vx_ext_arith_i16(
    o: *mut i32,
    x: *const i32,
    y: *const i32,
    c: i32,
    bk: bool,
    code: u32,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
) {
    // SAFETY: delegates directly to validated `vexpr_kern` kernels.
    unsafe {
        match code {
            VOP_ADD => vx_add_i16(o, x, y, c, bk, chk, n, f),
            VOP_SUB => vx_sub_i16(o, x, y, c, bk, chk, n, f),
            VOP_MUL => vx_mul_i16(o, x, y, c, bk, chk, n, f),
            VOP_DIV => vx_div_i16(o, x, y, c, bk, chk, n, f),
            VOP_MOD => vx_mod_i16(o, x, y, c, bk, chk, n, f),
            VOP_NEG => vx_neg_i16(o, x, chk, n, f),
            _ => vx_abs_i16(o, x, chk, n, f),
        }
    }
}

/// Dispatches 32-bit float arithmetic opcodes (`vx_ext_arith_f32`).
///
/// # Safety
/// All pointers must be valid for `n` lanes.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn vx_ext_arith_f32(
    o: *mut f64,
    x: *const f64,
    y: *const f64,
    c: f64,
    bk: bool,
    code: u32,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
) {
    // SAFETY: delegates directly to validated `vexpr_kern` kernels.
    unsafe {
        match code {
            VOP_ADD => vx_add_f32(o, x, y, c, bk, chk, n, f),
            VOP_SUB => vx_sub_f32(o, x, y, c, bk, chk, n, f),
            VOP_MUL => vx_mul_f32(o, x, y, c, bk, chk, n, f),
            _ => vx_div_f32(o, x, y, c, bk, chk, n, f),
        }
    }
}

/// Masks `m` down to rows strictly before `f->row` (`sift_rs_vx_before_fail`).
///
/// # Safety
/// `out`, `m`, and `f` must be valid pointers for `nw` words.
pub(crate) unsafe fn sift_rs_vx_before_fail(
    out: *mut u64,
    m: *const u64,
    f: *const CVexprFail,
    nw: c_int,
) -> *const u64 {
    // SAFETY: `f` is valid.
    let fail = unsafe { &*f };
    if fail.row == i32::MAX {
        return m;
    }
    let words = nw.max(0) as usize;
    // SAFETY: `out` and `m` cover `words` words.
    let (dst, src) = unsafe { (opt_slice_mut(out, words), opt_slice(m, words)) };
    mask_before_fail(dst, src, fail.row);
    out.cast_const()
}

/// Clears validity bits at or past `f->row` (`sift_rs_vx_drop_dead`).
///
/// # Safety
/// `d`, `buf`, and `f` must be valid pointers for `n` rows.
pub(crate) unsafe fn sift_rs_vx_drop_dead(
    d: *mut CSiftVec,
    buf: *mut u64,
    f: *const CVexprFail,
    n: u16,
) {
    // SAFETY: `f` and `d` are valid.
    let (fail, dst) = unsafe { (&*f, &mut *d) };
    if fail.row == i32::MAX {
        return;
    }
    let nw = words_for_rows(n);
    // SAFETY: `dst.valid` (when non-null) and `buf` cover `nw` words.
    let (sv, out) = unsafe { (vec_valid_opt(dst, nw), opt_slice_mut(buf, nw)) };
    drop_dead_valid(sv, out, fail.row, n);
    dst.valid = buf;
    dst.all_valid = false;
}

/// Pure bytewise string comparison (`sift_rs_vx_cmp_str_byte`).
///
/// # Safety
/// `a`, `act`, `true_out` (and `b` or `bc`) must be valid for `n` rows.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vx_cmp_str_byte(
    a: *const CSiftVec,
    b: *const CSiftVec,
    bc: *const CSiftStrView,
    bk: bool,
    cmp: u32,
    act: *const u64,
    n: u16,
    true_out: *mut u64,
) {
    let nw = words_for_rows(n);
    let tail = tail_mask_u16(n);
    let n_u = n as usize;
    // SAFETY: `a`, `act`, `true_out`, and `b` or `bc` are valid for `n` rows / `nw` words.
    let (av_vec, av, a_valid, bv, b_valid, bc_bytes, act_s, out_s) = unsafe {
        let av_v = &*a;
        let av_s = opt_slice(av_v.data.cast::<CSiftStrView>(), n_u);
        let a_val = vec_valid_opt(av_v, nw);
        let (bv_s, b_val) = if bk {
            (&[][..], None)
        } else {
            let bv_v = &*b;
            (
                opt_slice(bv_v.data.cast::<CSiftStrView>(), n_u),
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
            // SAFETY: `av[row]` (and `bv[row]` when `!bk`) hold valid string bytes.
            let (ab, bb) = unsafe {
                (
                    av[row].as_bytes(),
                    if bk { bc_bytes } else { bv[row].as_bytes() },
                )
            };
            res |= u64::from(cmp_bytes_with_op(ab, bb, cmp)) << bit;
        }
        out_s[w] = res;
    }
}

/// Evaluates vectorized `substr`/`substring` (`sift_rs_vx_str_substr`).
///
/// # Safety
/// All vector pointers, `chk`, and `f` must be valid for `n` rows.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_vx_str_substr(
    d: *mut CSiftVec,
    a: *const CSiftVec,
    start: *const CSiftVec,
    cnt: *const CSiftVec,
    has_cnt: bool,
    chk: *const u64,
    n: u16,
    f: *mut CVexprFail,
) {
    let nw = words_for_rows(n);
    let n_u = n as usize;
    // SAFETY: input/output vectors, `chk`, and `f` are valid for `n` rows / `nw` words.
    let (inp, st, ln, out, chk_s, fail) = unsafe {
        (
            opt_slice((*a).data.cast::<CSiftStrView>(), n_u),
            opt_slice((*start).data.cast::<i32>(), n_u),
            if has_cnt {
                opt_slice((*cnt).data.cast::<i32>(), n_u)
            } else {
                &[]
            },
            opt_slice_mut((*d).data.cast::<CSiftStrView>(), n_u),
            opt_slice(chk, nw),
            &mut *f,
        )
    };
    let empty_sv = CSiftStrView::empty();

    for (w, &mask_word) in chk_s.iter().enumerate() {
        let mut m = mask_word;
        while m != 0 {
            let row = 64 * w + m.trailing_zeros() as usize;
            m &= m - 1;
            fail.at = row as i32;
            // SAFETY: `inp[row]` holds valid string bytes.
            let bytes = unsafe { inp[row].as_bytes() };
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
                    // SAFETY: `pg_mblen` reads valid byte at `pos < slen`.
                    let step = (unsafe { pg_mblen(bytes[pos as usize..].as_ptr().cast()) } as u32)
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
                        // SAFETY: `pg_mblen` reads valid byte at `end < slen`.
                        let step = (unsafe { pg_mblen(bytes[end as usize..].as_ptr().cast()) }
                            as u32)
                            .min(slen - end);
                        end += step;
                        left -= 1;
                    }
                    &bytes[pos as usize..end as usize]
                }
            };
            // SAFETY: `sub` is a valid subslice of `bytes`.
            out[row] = unsafe { sift_vx_strview(sub.as_ptr(), sub.len() as u32) };
        }
    }
}

/// Pure ASCII case-insensitive prefix/equal/suffix check for LIKE/ILIKE.
/// Returns `0` = no, `1` = yes, `-1` = need PG fallback.
///
/// # Safety
/// `s` has `slen` bytes and `needle` has `nlen` lowercased ASCII bytes.
pub(crate) unsafe fn sift_rs_vx_like_ascii_ic(
    shape: u32,
    c_ctype: bool,
    has_ik: bool,
    needle: *const u8,
    nlen: u32,
    s: *const u8,
    slen: u32,
) -> i32 {
    // SAFETY: `needle` and `s` hold `nlen` and `slen` readable bytes when non-null.
    let (nd, sb) = unsafe {
        (
            opt_slice(needle, nlen as usize),
            opt_slice(s, slen as usize),
        )
    };
    like_ascii_ic(shape, c_ctype, has_ik, nd, sb)
}

/// Initializes validity mask for `vx_ext_str_concat` (`sift_rs_vx_concat_valid`).
///
/// # Safety
/// `d`, `a`, `b` must be valid `CSiftVec` pointers for `n` rows.
pub unsafe extern "C" fn sift_rs_vx_concat_valid(
    d: *mut CSiftVec,
    a: *const CSiftVec,
    b: *const CSiftVec,
    strict: bool,
    n: u16,
) {
    // SAFETY: `d`, `a`, `b` are valid.
    let (dst, av, bv) = unsafe { (&mut *d, &*a, &*b) };
    if strict {
        dst.all_valid = av.all_valid && bv.all_valid;
        if dst.all_valid {
            dst.valid = ptr::null_mut();
        } else {
            let nw = words_for_rows(n);
            // SAFETY: validity arrays cover `nw` words.
            let (a_val, b_val, d_val) = unsafe {
                (
                    vec_valid_opt(av, nw),
                    vec_valid_opt(bv, nw),
                    opt_slice_mut(dst.valid, nw),
                )
            };
            concat_strict_valid(a_val, b_val, d_val, n);
        }
    } else {
        dst.all_valid = true;
        dst.valid = ptr::null_mut();
    }
}

/// Helper to test whether `a` is valid at word `w`, exposing `ext_vword` (`sift_rs_vx_vword`).
///
/// # Safety
/// `v` must be a valid `CSiftVec` pointer for `n` rows.
pub(crate) unsafe fn sift_rs_vx_vword(v: *const CSiftVec, w: c_int, n: u16) -> u64 {
    let nw = words_for_rows(n);
    let tail = tail_mask_u16(n);
    // SAFETY: `v` is valid for `nw` words.
    let v_opt = unsafe { vec_valid_opt(&*v, nw) };
    valid_word(v_opt, w as usize, nw, tail)
}

/// Unused-import guard for `c_void` if needed externally.
pub const _VEXPR_EXT_READY: usize = core::mem::size_of::<*mut c_void>();
