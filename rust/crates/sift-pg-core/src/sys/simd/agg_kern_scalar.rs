use super::agg_kern::{
    SiftI128, SiftStrView, add_f64_canon, ak_nw, call_in_set, call_minmax, call_sum_f64,
    call_sum_i64, cmp_op_of, hash_step, i128_of, mask_row_bit, mask_tail_finish, op_holds,
    sift_i128_of, sv_eq, sv_hash, upd_minmax_f64,
};
use core::mem::MaybeUninit;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_simd::agg::{
    cmp_f64_scalar, cmp_i32_scalar, cmp_i64_scalar, f8_cmp, in_set_i64_scalar, minmax_f64_scalar,
    minmax_i64_scalar, sum_f64_scalar, sum_i64_scalar,
};
use sift_simd::bits::mask_to_sel16_scalar;
pub(crate) unsafe extern "C" fn ak_mask_andn_del_sc(dst: *mut u64, del: *const u64, n: u16) -> u16 {
    unsafe { mask_tail_finish(dst, dst, del, core::ptr::null(), 0, n, true, 0) }
}
pub(crate) unsafe extern "C" fn ak_mask_and_sc(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    n: u16,
) -> u16 {
    unsafe { mask_tail_finish(dst, a, b, core::ptr::null(), 0, n, false, 0) }
}
pub(crate) unsafe extern "C" fn ak_mask_to_sel16_sc(
    sel: *mut u16,
    mask: *const u64,
    n: u16,
) -> u16 {
    if n == 0 {
        return 0;
    }
    unsafe {
        mask_to_sel16_scalar(
            sift_pg_base::guard::opt_slice_mut(sel, n as usize),
            sift_pg_base::guard::opt_slice(mask, ak_nw(n)),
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
    let valid = if negate { doc_valid } else { core::ptr::null() };
    unsafe { mask_tail_finish(dst, dst, kp, valid, 0, n, negate, 0) }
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
    unsafe {
        cmp_i32_scalar(
            sift_pg_base::guard::opt_slice_mut(out, ak_nw(n)),
            sift_pg_base::guard::opt_slice(v, n as usize),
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
    unsafe {
        cmp_i64_scalar(
            sift_pg_base::guard::opt_slice_mut(out, ak_nw(n)),
            sift_pg_base::guard::opt_slice(v, n as usize),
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
    unsafe {
        cmp_f64_scalar(
            sift_pg_base::guard::opt_slice_mut(out, ak_nw(n)),
            sift_pg_base::guard::opt_slice(v, n as usize),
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
    unsafe { call_in_set(out, v, n, set, nset, in_set_i64_scalar) };
}
pub(crate) unsafe extern "C" fn ak_cmp_strview_eq_sc(
    out: *mut u64,
    v: *const SiftStrView,
    valid: *const u64,
    n: u16,
    target: SiftStrView,
) {
    unsafe {
        let out = opt_slice_mut(out, ak_nw(n));
        let values = opt_slice(v, n as usize);
        for (w, (dst, chunk)) in out.iter_mut().zip(values.chunks(64)).enumerate() {
            let start = w * 64;
            let mut word = 0u64;
            for (bit, sv) in chunk.iter().enumerate() {
                let hit = mask_row_bit(valid, start + bit) && sv_eq(sv, &target);
                word |= u64::from(hit) << bit;
            }
            *dst = word;
        }
    }
}
pub(crate) unsafe extern "C" fn ak_stream_run_ne_i64_sc(
    out: *mut u64,
    v: *const i64,
    valid: *const u64,
    n: u16,
) {
    unsafe {
        let out = opt_slice_mut(out, ak_nw(n));
        let values = opt_slice(v, n as usize);
        for (w, dst) in out.iter_mut().enumerate() {
            let (mut word, start) = (0u64, w * 64);
            let end = values.len().min(start + 64);
            for i in start..end {
                let ne = if i == 0 {
                    true
                } else if !valid.is_null() {
                    let vi = mask_row_bit(valid, i);
                    let vp = mask_row_bit(valid, i - 1);
                    vi != vp || (vi && values[i] != values[i - 1])
                } else {
                    values[i] != values[i - 1]
                };
                word |= u64::from(ne) << (i & 63);
            }
            *dst = word;
        }
    }
}
#[inline]
fn selected_rows(sel: &[u16], n: u16, mut visit: impl FnMut(usize)) {
    if sel.is_empty() {
        (0..usize::from(n)).for_each(visit);
    } else {
        for &row in sel {
            visit(usize::from(row));
        }
    }
}
#[inline]
unsafe fn hash_rows<T>(
    h: *mut u64,
    v: *const T,
    sel: *const u16,
    n: u16,
    mix: bool,
    hash: impl Fn(u64, &T) -> u64,
) {
    unsafe {
        let rows = opt_slice(sel, n.into());
        if mix {
            let hashes = opt_slice_mut(h, n.into());
            if rows.is_empty() {
                for (dst, value) in hashes.iter_mut().zip(opt_slice(v, n.into())) {
                    *dst = hash(*dst, value);
                }
            } else {
                for (dst, &row) in hashes.iter_mut().zip(rows) {
                    *dst = hash(*dst, &*v.add(usize::from(row)));
                }
            }
        } else {
            let hashes = opt_slice_mut(h.cast::<MaybeUninit<u64>>(), n.into());
            if rows.is_empty() {
                for (dst, value) in hashes.iter_mut().zip(opt_slice(v, n.into())) {
                    dst.write(hash(0, value));
                }
            } else {
                for (dst, &row) in hashes.iter_mut().zip(rows) {
                    dst.write(hash(0, &*v.add(usize::from(row))));
                }
            }
        }
    }
}
pub(crate) unsafe extern "C" fn ak_hash_i32_sc(
    h: *mut u64,
    v: *const i32,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    unsafe {
        hash_rows(h, v, sel, n, mix, |h, &x| {
            hash_step(h, i64::from(x) as u64, mix)
        })
    }
}
pub(crate) unsafe extern "C" fn ak_hash_i64_sc(
    h: *mut u64,
    v: *const i64,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    unsafe { hash_rows(h, v, sel, n, mix, |h, &x| hash_step(h, x as u64, mix)) }
}
pub(crate) unsafe extern "C" fn ak_hash_i128_sc(
    h: *mut u64,
    v: *const SiftI128,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    unsafe {
        hash_rows(h, v, sel, n, mix, |h, &x| {
            hash_step(hash_step(h, x.lo, mix), x.hi as u64, true)
        })
    }
}
pub(crate) unsafe extern "C" fn ak_hash_strview_sc(
    h: *mut u64,
    v: *const SiftStrView,
    sel: *const u16,
    n: u16,
    mix: bool,
) {
    unsafe { hash_rows(h, v, sel, n, mix, |h, x| sv_hash(h, x, mix)) }
}
pub(crate) unsafe extern "C" fn ak_sum_i32_sc(v: *const i32, mask: *const u64, n: u16) -> i64 {
    let mut s = 0i64;
    unsafe {
        for (i, &x) in opt_slice(v, n as usize).iter().enumerate() {
            if mask_row_bit(mask, i) {
                s = s.wrapping_add(i64::from(x));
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
    unsafe { call_sum_i64(v, mask, n, init, sum_i64_scalar) }
}
pub(crate) unsafe extern "C" fn ak_sum_i64_checked_sc(
    v: *const i64,
    mask: *const u64,
    n: u16,
    out: *mut i64,
) -> bool {
    unsafe {
        let s = ak_sum_i64_to_i128_sc(v, mask, n, SiftI128::default());
        if s.hi != ((s.lo as i64) >> 63) {
            return false;
        }
        *out = s.lo as i64;
        true
    }
}
pub(crate) unsafe extern "C" fn ak_sum_i128_sc(
    v: *const SiftI128,
    mask: *const u64,
    n: u16,
    init: SiftI128,
) -> SiftI128 {
    let mut s = i128_of(init);
    unsafe {
        for (i, &x) in opt_slice(v, n as usize).iter().enumerate() {
            if mask_row_bit(mask, i) {
                s = s.wrapping_add(i128_of(x));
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
    unsafe { call_sum_f64(v, mask, n, init, sum_f64_scalar) }
}
#[inline]
fn minmax_masked<T: Copy, U: Copy + Ord>(
    values: &[T],
    mask: &[u64],
    decode: impl Fn(T) -> U,
) -> Option<(U, U)> {
    let mut acc: Option<(U, U)> = None;
    for (i, &val) in values.iter().enumerate() {
        let keep = mask.is_empty() || ((mask[i >> 6] >> (i & 63)) & 1) != 0;
        if keep {
            let x = decode(val);
            acc = Some(match acc {
                Some((lo, hi)) => (lo.min(x), hi.max(x)),
                None => (x, x),
            });
        }
    }
    acc
}
pub(crate) unsafe extern "C" fn ak_minmax_i32_sc(
    mn: *mut i32,
    mx: *mut i32,
    v: *const i32,
    mask: *const u64,
    n: u16,
) -> bool {
    unsafe {
        let m = if mask.is_null() {
            &[]
        } else {
            opt_slice(mask, ak_nw(n))
        };
        if let Some((lo, hi)) = minmax_masked(opt_slice(v, n as usize), m, |x| x) {
            *mn = lo;
            *mx = hi;
            true
        } else {
            false
        }
    }
}
pub(crate) unsafe extern "C" fn ak_minmax_i64_sc(
    mn: *mut i64,
    mx: *mut i64,
    v: *const i64,
    mask: *const u64,
    n: u16,
) -> bool {
    unsafe { call_minmax(mn, mx, v, mask, n, minmax_i64_scalar) }
}
pub(crate) unsafe extern "C" fn ak_minmax_i128_sc(
    mn: *mut SiftI128,
    mx: *mut SiftI128,
    v: *const SiftI128,
    mask: *const u64,
    n: u16,
) -> bool {
    unsafe {
        let m = if mask.is_null() {
            &[]
        } else {
            opt_slice(mask, ak_nw(n))
        };
        if let Some((lo, hi)) = minmax_masked(opt_slice(v, n as usize), m, i128_of) {
            *mn = sift_i128_of(lo);
            *mx = sift_i128_of(hi);
            true
        } else {
            false
        }
    }
}
pub(crate) unsafe extern "C" fn ak_minmax_f64_sc(
    mn: *mut f64,
    mx: *mut f64,
    v: *const f64,
    mask: *const u64,
    n: u16,
) -> bool {
    unsafe { call_minmax(mn, mx, v, mask, n, minmax_f64_scalar) }
}
pub(crate) unsafe extern "C" fn ak_count_gid_sc(
    cnt: *mut i64,
    gid: *const u32,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *cnt.add(g);
            *slot = slot.wrapping_add(1);
        });
    }
}
pub(crate) unsafe extern "C" fn ak_sum_gid_i32_sc(
    acc: *mut i64,
    gid: *const u32,
    v: *const i32,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *acc.add(g);
            *slot = slot.wrapping_add(i64::from(*v.add(r)));
        });
    }
}
pub(crate) unsafe extern "C" fn ak_sum_gid_i64_sc(
    acc: *mut i64,
    gid: *const u32,
    v: *const i64,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *acc.add(g);
            *slot = slot.wrapping_add(*v.add(r));
        });
    }
}
pub(crate) unsafe extern "C" fn ak_sum_gid_i64_to_i128_sc(
    acc: *mut SiftI128,
    gid: *const u32,
    v: *const i64,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *acc.add(g);
            *slot = sift_i128_of(i128_of(*slot).wrapping_add(i128::from(*v.add(r))));
        });
    }
}
pub(crate) unsafe extern "C" fn ak_sum_gid_i128_sc(
    acc: *mut SiftI128,
    gid: *const u32,
    v: *const SiftI128,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *acc.add(g);
            *slot = sift_i128_of(i128_of(*slot).wrapping_add(i128_of(*v.add(r))));
        });
    }
}
pub(crate) unsafe extern "C" fn ak_sum_gid_f64_fast_sc(
    acc: *mut f64,
    gid: *const u32,
    v: *const f64,
    sel: *const u16,
    n: u16,
) {
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let slot = &mut *acc.add(g);
            *slot = add_f64_canon(*slot, *v.add(r));
        });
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
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            let x = *v.add(r);
            if x < *mn.add(g) {
                *mn.add(g) = x;
            }
            if x > *mx.add(g) {
                *mx.add(g) = x;
            }
        });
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
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
            let g = *gid.add(r) as usize;
            upd_minmax_f64(mn, mx, g, *v.add(r));
        });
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
    let (ka64, kb64) = (i64::from(ka) as u64, i64::from(kb) as u64);
    unsafe {
        let dst = opt_slice_mut(dst, n as usize);
        let a = opt_slice(a, n as usize);
        let b = opt_slice(b, n as usize);
        for ((out, &av_raw), &bv_raw) in dst.iter_mut().zip(a).zip(b) {
            let av = (av_raw as u64).wrapping_mul(ka64);
            let bv = (bv_raw as u64).wrapping_mul(kb64);
            *out = av.wrapping_add(bv) as i64;
        }
    }
}
pub(crate) unsafe extern "C" fn ak_mulw_i64_sc(
    dst: *mut i64,
    a: *const i64,
    b: *const i64,
    n: u16,
) {
    unsafe {
        let dst = opt_slice_mut(dst, n as usize);
        let a = opt_slice(a, n as usize);
        let b = opt_slice(b, n as usize);
        for ((out, &av), &bv) in dst.iter_mut().zip(a).zip(b) {
            *out = (av as u64).wrapping_mul(bv as u64) as i64;
        }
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
    unsafe {
        selected_rows(opt_slice(sel, n.into()), n, |r| {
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
        });
    }
}
