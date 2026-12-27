//! Pure-Rust scalar reference implementations for `SiftAggKernels` slots.

use core::mem::MaybeUninit;
use core::slice;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use sift_simd::agg::{
    cmp_f64_scalar, cmp_i32_scalar, cmp_i64_scalar, f8_cmp, hash_i64_scalar, in_set_i64_scalar,
    minmax_f64_scalar, minmax_i64_scalar, sum_f64_scalar, sum_i64_scalar,
};
use sift_simd::bits::mask_to_sel16_scalar;
use sift_simd::popcount_u64;

use super::agg_kern::{
    SiftI128, SiftStrView, add_f64_canon, ak_nw, ak_tail, call_in_set, call_minmax, call_sum_f64,
    call_sum_i64, cmp_op_of, hash_step, i128_of, mask_row_bit, op_holds, sift_i128_of, sv_eq,
    sv_hash, upd_minmax_f64,
};

pub(crate) unsafe extern "C" fn ak_mask_andn_del_sc(dst: *mut u64, del: *const u64, n: u16) -> u16 {
    let nw = ak_nw(n);
    let mut pc = 0u32;
    for w in 0..nw {
        // SAFETY: `w < nw`.
        unsafe {
            let mut v = *dst.add(w) & !*del.add(w);
            if w + 1 == nw {
                v &= ak_tail(n);
            }
            *dst.add(w) = v;
            pc += popcount_u64(v);
        }
    }
    pc as u16
}

pub(crate) unsafe extern "C" fn ak_mask_and_sc(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    n: u16,
) -> u16 {
    let nw = ak_nw(n);
    let mut pc = 0u32;
    for w in 0..nw {
        // SAFETY: `w < nw`.
        unsafe {
            let mut v = *a.add(w) & *b.add(w);
            if w + 1 == nw {
                v &= ak_tail(n);
            }
            *dst.add(w) = v;
            pc += popcount_u64(v);
        }
    }
    pc as u16
}

pub(crate) unsafe extern "C" fn ak_mask_to_sel16_sc(
    sel: *mut u16,
    mask: *const u64,
    n: u16,
) -> u16 {
    if n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `mask` holds `ceil(n/64)` u64s and `sel` holds `n + SIFT_SEL_SLACK`.
    unsafe {
        mask_to_sel16_scalar(
            slice::from_raw_parts_mut(sel, n as usize),
            slice::from_raw_parts(mask, ak_nw(n)),
            n,
        )
    }
}

pub(crate) unsafe extern "C" fn ak_key_present_apply_sc(
    dst: *mut u64,
    kp: *const u64,
    doc_valid: *const u64,
    n: u16,
    negate: bool,
) -> u16 {
    let nw = ak_nw(n);
    let mut pc = 0u32;
    for w in 0..nw {
        // SAFETY: `w < nw`; `doc_valid` only read when `negate`.
        unsafe {
            let m = if negate {
                !*kp.add(w) & *doc_valid.add(w)
            } else {
                *kp.add(w)
            };
            let mut v = *dst.add(w) & m;
            if w + 1 == nw {
                v &= ak_tail(n);
            }
            *dst.add(w) = v;
            pc += popcount_u64(v);
        }
    }
    pc as u16
}

pub(crate) unsafe extern "C" fn ak_cmp_i32_sc(
    out: *mut u64,
    v: *const i32,
    n: u16,
    op: u32,
    c: i32,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v[..n]` and `out[..ceil(n/64)]`.
    unsafe {
        cmp_i32_scalar(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

pub(crate) unsafe extern "C" fn ak_cmp_i64_sc(
    out: *mut u64,
    v: *const i64,
    n: u16,
    op: u32,
    c: i64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v[..n]` and `out[..ceil(n/64)]`.
    unsafe {
        cmp_i64_scalar(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

pub(crate) unsafe extern "C" fn ak_cmp_f64_sc(
    out: *mut u64,
    v: *const f64,
    n: u16,
    op: u32,
    c: f64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v[..n]` and `out[..ceil(n/64)]`.
    unsafe {
        cmp_f64_scalar(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            cmp_op_of(op),
            c,
        );
    }
}

#[inline]
pub(super) fn write_mask<T>(
    out: &mut [MaybeUninit<u64>],
    values: &[T],
    matches: impl Fn(&T) -> bool,
) {
    let pack = |chunk: &[T]| {
        chunk
            .iter()
            .enumerate()
            .fold(0, |word, (bit, v)| word | (u64::from(matches(v)) << bit))
    };
    let (words, tail) = values.as_chunks::<64>();
    for (dst, chunk) in out.iter_mut().zip(words) {
        dst.write(pack(chunk));
    }
    if !tail.is_empty() {
        out[words.len()].write(pack(tail));
    }
}

#[inline]
fn compare_pairs<T: Copy>(
    out: &mut [MaybeUninit<u64>],
    a: &[T],
    b: &[T],
    op: u32,
    cmp: impl Fn(T, T) -> i32,
) {
    for ((dst, left), right) in out.iter_mut().zip(a.chunks(64)).zip(b.chunks(64)) {
        let mut word = 0;
        for (bit, (&x, &y)) in left.iter().zip(right).enumerate() {
            word |= u64::from(op_holds(op, cmp(x, y))) << bit;
        }
        dst.write(word);
    }
}

pub(crate) unsafe extern "C" fn ak_cmp_i128_sc(
    out: *mut u64,
    v: *const SiftI128,
    n: u16,
    op: u32,
    c: SiftI128,
) {
    let cv = i128_of(c);
    // SAFETY: the input arrays cover their declared lengths and the output holds ceil(n/64) words.
    unsafe {
        let out = opt_slice_mut(out.cast::<MaybeUninit<u64>>(), ak_nw(n));
        let values = opt_slice(v, n as usize);
        write_mask(out, values, |&value| {
            let x = i128_of(value);
            op_holds(op, i32::from(x > cv) - i32::from(x < cv))
        });
    }
}

pub(crate) unsafe extern "C" fn ak_cmp2_i32_sc(
    out: *mut u64,
    a: *const i32,
    b: *const i32,
    n: u16,
    op: u32,
) {
    // SAFETY: the input arrays cover their declared lengths and the output holds ceil(n/64) words.
    unsafe {
        let out = opt_slice_mut(out.cast::<MaybeUninit<u64>>(), ak_nw(n));
        let a = opt_slice(a, n as usize);
        let b = opt_slice(b, n as usize);
        compare_pairs(out, a, b, op, |x, y| i32::from(x > y) - i32::from(x < y));
    }
}

pub(crate) unsafe extern "C" fn ak_cmp2_i64_sc(
    out: *mut u64,
    a: *const i64,
    b: *const i64,
    n: u16,
    op: u32,
) {
    // SAFETY: the input arrays cover their declared lengths and the output holds ceil(n/64) words.
    unsafe {
        let out = opt_slice_mut(out.cast::<MaybeUninit<u64>>(), ak_nw(n));
        let a = opt_slice(a, n as usize);
        let b = opt_slice(b, n as usize);
        compare_pairs(out, a, b, op, |x, y| i32::from(x > y) - i32::from(x < y));
    }
}

pub(crate) unsafe extern "C" fn ak_cmp2_f64_sc(
    out: *mut u64,
    a: *const f64,
    b: *const f64,
    n: u16,
    op: u32,
) {
    // SAFETY: the input arrays cover their declared lengths and the output holds ceil(n/64) words.
    unsafe {
        let out = opt_slice_mut(out.cast::<MaybeUninit<u64>>(), ak_nw(n));
        let a = opt_slice(a, n as usize);
        let b = opt_slice(b, n as usize);
        compare_pairs(out, a, b, op, f8_cmp);
    }
}

pub(crate) unsafe extern "C" fn ak_lut_u32_sc(
    out: *mut u64,
    v: *const u32,
    n: u16,
    base: u32,
    nlut: u32,
    lut: *const u8,
) {
    // SAFETY: the input arrays cover their declared lengths and the output holds ceil(n/64) words.
    unsafe {
        let out = opt_slice_mut(out.cast::<MaybeUninit<u64>>(), ak_nw(n));
        let values = opt_slice(v, n as usize);
        let lut = opt_slice(lut, nlut as usize);
        write_mask(out, values, |&x| {
            lut.get(x.wrapping_sub(base) as usize)
                .is_some_and(|&v| v != 0)
        });
    }
}

pub(crate) unsafe extern "C" fn ak_in_set_i64_sc(
    out: *mut u64,
    v: *const i64,
    n: u16,
    set: *const i64,
    nset: u8,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_in_set(out, v, n, set, nset, in_set_i64_scalar) };
}

pub(crate) unsafe extern "C" fn ak_cmp_strview_eq_sc(
    out: *mut u64,
    v: *const SiftStrView,
    valid: *const u64,
    n: u16,
    target: SiftStrView,
) {
    let nw = ak_nw(n);
    for w in 0..nw {
        let mut word = 0u64;
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        for i in start..end {
            // SAFETY: `sv_eq` only dereferences when `mask_row_bit(valid, i)` is true.
            let hit = unsafe { mask_row_bit(valid, i) && sv_eq(&*v.add(i), &target) };
            word |= u64::from(hit) << (i & 63);
        }
        // SAFETY: `w < nw`.
        unsafe { *out.add(w) = word };
    }
}

pub(crate) unsafe extern "C" fn ak_stream_run_ne_i64_sc(
    out: *mut u64,
    v: *const i64,
    valid: *const u64,
    n: u16,
) {
    let nw = ak_nw(n);
    for w in 0..nw {
        let mut word = 0u64;
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        for i in start..end {
            let ne = if i == 0 {
                true
            } else if !valid.is_null() {
                // SAFETY: `i < n` and `valid` covers `0..n`.
                unsafe {
                    let vi = mask_row_bit(valid, i);
                    let vp = mask_row_bit(valid, i - 1);
                    vi != vp || (vi && *v.add(i) != *v.add(i - 1))
                }
            } else {
                // SAFETY: `i < n`.
                unsafe { *v.add(i) != *v.add(i - 1) }
            };
            word |= u64::from(ne) << (i & 63);
        }
        // SAFETY: `w < nw`.
        unsafe { *out.add(w) = word };
    }
}

pub(crate) unsafe extern "C" fn ak_hash_i32_sc(
    h: *mut u64,
    v: *const i32,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `h[i]` and `v[r]` are valid.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            *h.add(i) = hash_step(*h.add(i), i64::from(*v.add(r)) as u64, mix);
        }
    }
}

pub(crate) unsafe extern "C" fn ak_hash_i64_sc(
    h: *mut u64,
    v: *const i64,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    if n == 0 {
        return;
    }
    if sel.is_null() {
        // SAFETY: caller guarantees `h[..n]` and `v[..n]`.
        unsafe {
            hash_i64_scalar(
                slice::from_raw_parts_mut(h, n as usize),
                slice::from_raw_parts(v, n as usize),
                None,
                mix,
            );
        }
        return;
    }
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `sel[i]` is valid in `v`.
        unsafe {
            let r = usize::from(*sel.add(i));
            *h.add(i) = hash_step(*h.add(i), *v.add(r) as u64, mix);
        }
    }
}

pub(crate) unsafe extern "C" fn ak_hash_i128_sc(
    h: *mut u64,
    v: *const SiftI128,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `h[i]` and `v[r]` are valid.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let x = *v.add(r);
            *h.add(i) = hash_step(hash_step(*h.add(i), x.lo, mix), x.hi as u64, true);
        }
    }
}

pub(crate) unsafe extern "C" fn ak_hash_strview_sc(
    h: *mut u64,
    v: *const SiftStrView,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `h[i]` and `v[r]` are valid.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            *h.add(i) = sv_hash(*h.add(i), &*v.add(r), mix);
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_i32_sc(v: *const i32, mask: *const u64, n: u16) -> i64 {
    let mut s = 0i64;
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        unsafe {
            if mask_row_bit(mask, i) {
                s = s.wrapping_add(i64::from(*v.add(i)));
            }
        }
    }
    s
}

pub(crate) unsafe extern "C" fn ak_sum_i64_to_i128_sc(
    v: *const i64,
    mask: *const u64,
    n: u16,
    init: SiftI128,
) -> SiftI128 {
    // SAFETY: forwards validated arguments.
    unsafe { call_sum_i64(v, mask, n, init, sum_i64_scalar) }
}

pub(crate) unsafe extern "C" fn ak_sum_i64_checked_sc(
    v: *const i64,
    mask: *const u64,
    n: u16,
    out: *mut i64,
) -> bool {
    // SAFETY: forwards validated arguments.
    let s = unsafe { ak_sum_i64_to_i128_sc(v, mask, n, SiftI128::default()) };
    if s.hi != ((s.lo as i64) >> 63) {
        return false;
    }
    // SAFETY: caller guarantees `out` is writable.
    unsafe { *out = s.lo as i64 };
    true
}

pub(crate) unsafe extern "C" fn ak_sum_i128_sc(
    v: *const SiftI128,
    mask: *const u64,
    n: u16,
    init: SiftI128,
) -> SiftI128 {
    let mut s = i128_of(init);
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        unsafe {
            if mask_row_bit(mask, i) {
                s = s.wrapping_add(i128_of(*v.add(i)));
            }
        }
    }
    sift_i128_of(s)
}

pub(crate) unsafe extern "C" fn ak_sum_f64_fast_sc(
    v: *const f64,
    mask: *const u64,
    n: u16,
    init: f64,
) -> f64 {
    // SAFETY: forwards validated arguments.
    unsafe { call_sum_f64(v, mask, n, init, sum_f64_scalar) }
}

pub(crate) unsafe extern "C" fn ak_minmax_i32_sc(
    mn: *mut i32,
    mx: *mut i32,
    v: *const i32,
    mask: *const u64,
    n: u16,
) -> bool {
    let mut any = false;
    let mut lo = 0i32;
    let mut hi = 0i32;
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        unsafe {
            if mask_row_bit(mask, i) {
                let x = *v.add(i);
                if !any || x < lo {
                    lo = x;
                }
                if !any || x > hi {
                    hi = x;
                }
                any = true;
            }
        }
    }
    if any {
        // SAFETY: caller guarantees `mn` and `mx` are writable.
        unsafe {
            *mn = lo;
            *mx = hi;
        }
    }
    any
}

pub(crate) unsafe extern "C" fn ak_minmax_i64_sc(
    mn: *mut i64,
    mx: *mut i64,
    v: *const i64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: forwards validated arguments.
    unsafe { call_minmax(mn, mx, v, mask, n, minmax_i64_scalar) }
}

pub(crate) unsafe extern "C" fn ak_minmax_i128_sc(
    mn: *mut SiftI128,
    mx: *mut SiftI128,
    v: *const SiftI128,
    mask: *const u64,
    n: u16,
) -> bool {
    let mut any = false;
    let mut lo = 0i128;
    let mut hi = 0i128;
    for i in 0..(n as usize) {
        // SAFETY: `i < n`.
        unsafe {
            if mask_row_bit(mask, i) {
                let x = i128_of(*v.add(i));
                if !any || x < lo {
                    lo = x;
                }
                if !any || x > hi {
                    hi = x;
                }
                any = true;
            }
        }
    }
    if any {
        // SAFETY: caller guarantees `mn` and `mx` are writable.
        unsafe {
            *mn = sift_i128_of(lo);
            *mx = sift_i128_of(hi);
        }
    }
    any
}

pub(crate) unsafe extern "C" fn ak_minmax_f64_sc(
    mn: *mut f64,
    mx: *mut f64,
    v: *const f64,
    mask: *const u64,
    n: u16,
) -> bool {
    // SAFETY: forwards validated arguments.
    unsafe { call_minmax(mn, mx, v, mask, n, minmax_f64_scalar) }
}

pub(crate) unsafe extern "C" fn ak_count_gid_sc(
    cnt: *mut i64,
    gid: *const u32,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `gid[r]` is valid in `cnt`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *cnt.add(g) = (*cnt.add(g)).wrapping_add(1);
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_gid_i32_sc(
    acc: *mut i64,
    gid: *const u32,
    v: *const i32,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `acc[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *acc.add(g) = (*acc.add(g)).wrapping_add(i64::from(*v.add(r)));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_gid_i64_sc(
    acc: *mut i64,
    gid: *const u32,
    v: *const i64,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `acc[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *acc.add(g) = (*acc.add(g)).wrapping_add(*v.add(r));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_gid_i64_to_i128_sc(
    acc: *mut SiftI128,
    gid: *const u32,
    v: *const i64,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `acc[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *acc.add(g) = sift_i128_of(i128_of(*acc.add(g)).wrapping_add(i128::from(*v.add(r))));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_gid_i128_sc(
    acc: *mut SiftI128,
    gid: *const u32,
    v: *const SiftI128,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `acc[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *acc.add(g) = sift_i128_of(i128_of(*acc.add(g)).wrapping_add(i128_of(*v.add(r))));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_sum_gid_f64_fast_sc(
    acc: *mut f64,
    gid: *const u32,
    v: *const f64,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `acc[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            *acc.add(g) = add_f64_canon(*acc.add(g), *v.add(r));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_minmax_gid_i64_sc(
    mn: *mut i64,
    mx: *mut i64,
    gid: *const u32,
    v: *const i64,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `mn[g]`, `mx[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            let x = *v.add(r);
            if x < *mn.add(g) {
                *mn.add(g) = x;
            }
            if x > *mx.add(g) {
                *mx.add(g) = x;
            }
        }
    }
}

pub(crate) unsafe extern "C" fn ak_minmax_gid_f64_sc(
    mn: *mut f64,
    mx: *mut f64,
    gid: *const u32,
    v: *const f64,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees valid `gid[r]`, `v[r]`, `mn[g]`, `mx[g]`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let g = *gid.add(r) as usize;
            upd_minmax_f64(mn, mx, g, *v.add(r));
        }
    }
}

pub(crate) unsafe extern "C" fn ak_lin_i64_sc(
    dst: *mut i64,
    a: *const i64,
    ka: i32,
    b: *const i64,
    kb: i32,
    n: u16,
) {
    let ka64 = i64::from(ka) as u64;
    let kb64 = i64::from(kb) as u64;
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `a`, `b`, `dst` hold `n` i64s.
        unsafe {
            let av = (*a.add(i) as u64).wrapping_mul(ka64);
            let bv = (*b.add(i) as u64).wrapping_mul(kb64);
            *dst.add(i) = av.wrapping_add(bv) as i64;
        }
    }
}

pub(crate) unsafe extern "C" fn ak_mulw_i64_sc(
    dst: *mut i64,
    a: *const i64,
    b: *const i64,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `a`, `b`, `dst` hold `n` i64s.
        unsafe { *dst.add(i) = (*a.add(i) as u64).wrapping_mul(*b.add(i) as u64) as i64 };
    }
}

pub(crate) unsafe extern "C" fn ak_dict_pair_gid_sc(
    gid: *mut u32,
    c0: *const u32,
    valid0: *const u64,
    null0: u32,
    c1: *const u32,
    valid1: *const u64,
    null1: u32,
    dom1: u32,
    sel: *const u16,
    n: u16,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `c0`, `c1`, `gid` cover active rows `r`.
        unsafe {
            let r = if sel.is_null() {
                i
            } else {
                usize::from(*sel.add(i))
            };
            let v0 = if mask_row_bit(valid0, r) {
                *c0.add(r)
            } else {
                null0
            };
            let v1 = if mask_row_bit(valid1, r) {
                *c1.add(r)
            } else {
                null1
            };
            *gid.add(r) = v0.wrapping_mul(dom1).wrapping_add(v1);
        }
    }
}
