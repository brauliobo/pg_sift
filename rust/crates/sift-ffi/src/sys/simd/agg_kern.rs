//! Shared types, helpers, SBBF dispatch wrappers, and exported C-ABI tables
//! for `SiftAggKernels` (`src/agg/kern/{avx2*,avx512*,neon*}.c`).

use core::ffi::c_void;
use core::ptr;
use core::slice;
pub(crate) use sift_abi::agg::SIFT_VEC_LEN;

use sift_simd::agg::{CmpOp, crc32c_update, hash1};
use sift_simd::popcount_u64;

use crate::sketches::sift_sbbf_ops_for;

use super::agg_kern_scalar::{
    ak_cmp_f64_sc, ak_cmp_i32_sc, ak_cmp_i64_sc, ak_cmp_i128_sc, ak_cmp_strview_eq_sc,
    ak_cmp2_f64_sc, ak_cmp2_i32_sc, ak_cmp2_i64_sc, ak_count_gid_sc, ak_dict_pair_gid_sc,
    ak_hash_i32_sc, ak_hash_i64_sc, ak_hash_i128_sc, ak_hash_strview_sc, ak_in_set_i64_sc,
    ak_key_present_apply_sc, ak_lin_i64_sc, ak_lut_u32_sc, ak_mask_and_sc, ak_mask_andn_del_sc,
    ak_mask_to_sel16_sc, ak_minmax_f64_sc, ak_minmax_gid_f64_sc, ak_minmax_gid_i64_sc,
    ak_minmax_i32_sc, ak_minmax_i64_sc, ak_minmax_i128_sc, ak_mulw_i64_sc, ak_stream_run_ne_i64_sc,
    ak_sum_f64_fast_sc, ak_sum_gid_f64_fast_sc, ak_sum_gid_i32_sc, ak_sum_gid_i64_sc,
    ak_sum_gid_i64_to_i128_sc, ak_sum_gid_i128_sc, ak_sum_i32_sc, ak_sum_i64_checked_sc,
    ak_sum_i64_to_i128_sc, ak_sum_i128_sc,
};

/// C-ABI mirror of `SiftI128` in `src/agg/vec.h`.
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftI128 {
    pub lo: u64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftStrView` in `src/agg/vec.h`.
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftStrView {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: u64,
}

/// C-ABI mirror of `SiftAggKernels` in `src/agg/kern/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggKernels {
    pub mask_andn_del: unsafe extern "C" fn(dst: *mut u64, del: *const u64, n: u16) -> u16,
    pub mask_and: unsafe extern "C" fn(dst: *mut u64, a: *const u64, b: *const u64, n: u16) -> u16,
    pub mask_to_sel16: unsafe extern "C" fn(sel: *mut u16, mask: *const u64, n: u16) -> u16,
    pub key_present_apply: unsafe extern "C" fn(
        dst: *mut u64,
        kp: *const u64,
        doc_valid: *const u64,
        n: u16,
        negate: bool,
    ) -> u16,
    pub cmp_i32: unsafe extern "C" fn(out: *mut u64, v: *const i32, n: u16, op: u32, c: i32),
    pub cmp_i64: unsafe extern "C" fn(out: *mut u64, v: *const i64, n: u16, op: u32, c: i64),
    pub cmp_f64: unsafe extern "C" fn(out: *mut u64, v: *const f64, n: u16, op: u32, c: f64),
    pub cmp_i128:
        unsafe extern "C" fn(out: *mut u64, v: *const SiftI128, n: u16, op: u32, c: SiftI128),
    pub cmp2_i32:
        unsafe extern "C" fn(out: *mut u64, a: *const i32, b: *const i32, n: u16, op: u32),
    pub cmp2_i64:
        unsafe extern "C" fn(out: *mut u64, a: *const i64, b: *const i64, n: u16, op: u32),
    pub cmp2_f64:
        unsafe extern "C" fn(out: *mut u64, a: *const f64, b: *const f64, n: u16, op: u32),
    pub lut_u32: unsafe extern "C" fn(
        out: *mut u64,
        v: *const u32,
        n: u16,
        base: u32,
        nlut: u32,
        lut: *const u8,
    ),
    pub in_set_i64:
        unsafe extern "C" fn(out: *mut u64, v: *const i64, n: u16, set: *const i64, nset: u8),
    pub cmp_strview_eq: unsafe extern "C" fn(
        out: *mut u64,
        v: *const SiftStrView,
        valid: *const u64,
        n: u16,
        target: SiftStrView,
    ),
    pub stream_run_ne_i64:
        unsafe extern "C" fn(out: *mut u64, v: *const i64, valid: *const u64, n: u16),
    pub hash_i32:
        unsafe extern "C" fn(h: *mut u64, v: *const i32, sel: *const u16, n: u16, mix: bool),
    pub hash_i64:
        unsafe extern "C" fn(h: *mut u64, v: *const i64, sel: *const u16, n: u16, mix: bool),
    pub hash_i128:
        unsafe extern "C" fn(h: *mut u64, v: *const SiftI128, sel: *const u16, n: u16, mix: bool),
    pub hash_strview: unsafe extern "C" fn(
        h: *mut u64,
        v: *const SiftStrView,
        sel: *const u16,
        n: u16,
        mix: bool,
    ),
    pub sum_i32: unsafe extern "C" fn(v: *const i32, mask: *const u64, n: u16) -> i64,
    pub sum_i64_checked:
        unsafe extern "C" fn(v: *const i64, mask: *const u64, n: u16, out: *mut i64) -> bool,
    pub sum_i64_to_i128:
        unsafe extern "C" fn(v: *const i64, mask: *const u64, n: u16, init: SiftI128) -> SiftI128,
    pub sum_i128: unsafe extern "C" fn(
        v: *const SiftI128,
        mask: *const u64,
        n: u16,
        init: SiftI128,
    ) -> SiftI128,
    pub sum_f64_fast:
        unsafe extern "C" fn(v: *const f64, mask: *const u64, n: u16, init: f64) -> f64,
    pub minmax_i32: unsafe extern "C" fn(
        mn: *mut i32,
        mx: *mut i32,
        v: *const i32,
        mask: *const u64,
        n: u16,
    ) -> bool,
    pub minmax_i64: unsafe extern "C" fn(
        mn: *mut i64,
        mx: *mut i64,
        v: *const i64,
        mask: *const u64,
        n: u16,
    ) -> bool,
    pub minmax_i128: unsafe extern "C" fn(
        mn: *mut SiftI128,
        mx: *mut SiftI128,
        v: *const SiftI128,
        mask: *const u64,
        n: u16,
    ) -> bool,
    pub minmax_f64: unsafe extern "C" fn(
        mn: *mut f64,
        mx: *mut f64,
        v: *const f64,
        mask: *const u64,
        n: u16,
    ) -> bool,
    pub count_gid: unsafe extern "C" fn(cnt: *mut i64, gid: *const u32, sel: *const u16, n: u16),
    pub sum_gid_i32: unsafe extern "C" fn(
        acc: *mut i64,
        gid: *const u32,
        v: *const i32,
        sel: *const u16,
        n: u16,
    ),
    pub sum_gid_i64: unsafe extern "C" fn(
        acc: *mut i64,
        gid: *const u32,
        v: *const i64,
        sel: *const u16,
        n: u16,
    ),
    pub sum_gid_i64_to_i128: unsafe extern "C" fn(
        acc: *mut SiftI128,
        gid: *const u32,
        v: *const i64,
        sel: *const u16,
        n: u16,
    ),
    pub sum_gid_i128: unsafe extern "C" fn(
        acc: *mut SiftI128,
        gid: *const u32,
        v: *const SiftI128,
        sel: *const u16,
        n: u16,
    ),
    pub sum_gid_f64_fast: unsafe extern "C" fn(
        acc: *mut f64,
        gid: *const u32,
        v: *const f64,
        sel: *const u16,
        n: u16,
    ),
    pub minmax_gid_i64: unsafe extern "C" fn(
        mn: *mut i64,
        mx: *mut i64,
        gid: *const u32,
        v: *const i64,
        sel: *const u16,
        n: u16,
    ),
    pub minmax_gid_f64: unsafe extern "C" fn(
        mn: *mut f64,
        mx: *mut f64,
        gid: *const u32,
        v: *const f64,
        sel: *const u16,
        n: u16,
    ),
    pub lin_i64:
        unsafe extern "C" fn(dst: *mut i64, a: *const i64, ka: i32, b: *const i64, kb: i32, n: u16),
    pub mulw_i64: unsafe extern "C" fn(dst: *mut i64, a: *const i64, b: *const i64, n: u16),
    pub mask_and_gran:
        unsafe extern "C" fn(dst: *mut u64, a: *const u64, b: *const u64, n: u16) -> u16,
    pub dict_pair_gid: unsafe extern "C" fn(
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
    ),
    pub sbbf_probe_any: unsafe extern "C" fn(
        blocks: *const c_void,
        nblocks: u32,
        hashes: *const u64,
        nhashes: u32,
    ) -> bool,
    pub sbbf_probe_all: unsafe extern "C" fn(
        blocks: *const c_void,
        nblocks: u32,
        hashes: *const u64,
        nhashes: u32,
    ) -> bool,
    pub sbbf_probe_vec_hash: unsafe extern "C" fn(
        blocks: *const c_void,
        nblocks: u32,
        hashes: *const u64,
        io_mask: *mut u64,
        n: u16,
    ) -> u16,
    pub sbbf_probe_vec_i64: unsafe extern "C" fn(
        blocks: *const c_void,
        nblocks: u32,
        min_key: i64,
        max_key: i64,
        keys: *const i64,
        io_mask: *mut u64,
        n: u16,
    ) -> u16,
}

#[inline(always)]
pub(crate) const fn ak_nw(n: u16) -> usize {
    (n as usize).div_ceil(64)
}

#[inline(always)]
pub(crate) const fn ak_tail(n: u16) -> u64 {
    let rem = n & 63;
    if rem != 0 {
        (1u64 << rem) - 1
    } else {
        u64::MAX
    }
}

#[inline(always)]
pub(crate) const fn cmp_op_of(op: u32) -> CmpOp {
    match op {
        0 => CmpOp::Eq,
        1 => CmpOp::Ne,
        2 => CmpOp::Lt,
        3 => CmpOp::Le,
        4 => CmpOp::Gt,
        _ => CmpOp::Ge,
    }
}

#[inline(always)]
pub(crate) const fn op_holds(op: u32, cmp: i32) -> bool {
    match op {
        0 => cmp == 0,
        1 => cmp != 0,
        2 => cmp < 0,
        3 => cmp <= 0,
        4 => cmp > 0,
        _ => cmp >= 0,
    }
}

#[inline(always)]
pub(crate) const fn i128_of(x: SiftI128) -> i128 {
    ((x.hi as i128) << 64) | (x.lo as u128 as i128)
}

#[inline(always)]
pub(crate) const fn sift_i128_of(x: i128) -> SiftI128 {
    SiftI128 {
        lo: x as u64,
        hi: (x >> 64) as i64,
    }
}

#[inline(always)]
pub(crate) const fn hash_step(h: u64, x: u64, mix: bool) -> u64 {
    hash1(if mix { h.rotate_left(5) ^ x } else { x })
}

#[inline(always)]
pub(crate) fn sv_hdr(v: &SiftStrView) -> u64 {
    u64::from(v.len)
        | (u64::from(v.prefix[0]) << 32)
        | (u64::from(v.prefix[1]) << 40)
        | (u64::from(v.prefix[2]) << 48)
        | (u64::from(v.prefix[3]) << 56)
}

#[inline(always)]
pub(crate) unsafe fn sv_eq(a: &SiftStrView, b: &SiftStrView) -> bool {
    if sv_hdr(a) != sv_hdr(b) {
        return false;
    }
    if a.len <= 12 {
        return a.u == b.u;
    }
    let pa = (a.u as usize as *const u8).wrapping_add(4);
    let pb = (b.u as usize as *const u8).wrapping_add(4);
    let rem = (a.len - 4) as usize;
    // SAFETY: caller guarantees valid string pointers for `a.len` bytes when `len > 12`.
    unsafe { slice::from_raw_parts(pa, rem) == slice::from_raw_parts(pb, rem) }
}

#[inline(always)]
fn word_at(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}

/// Exact 3-lane CRC32C byte hash matching `sift_aggk_hash_bytes` in `src/agg/kern/hash.c`.
pub(crate) fn agg_hash_bytes(bytes: &[u8]) -> u64 {
    let total = bytes.len() as u32;
    let w0 = word_at(bytes);
    let r = if bytes.len() > 8 { &bytes[8..] } else { &[] };
    agg_hash_core(w0, r, total)
}

#[inline(always)]
pub(crate) fn agg_hash_core(w0: u64, mut r: &[u8], total: u32) -> u64 {
    const HASH_S0: u32 = 0x9E37_79B9;
    const HASH_S1: u32 = 0x85EB_CA6B;
    const HASH_S2: u32 = 0xC2B2_AE35;
    let mut c0 = crc32c_update(HASH_S0, &w0.to_le_bytes());
    let mut c1 = HASH_S1;
    let mut c2 = HASH_S2;
    while r.len() >= 24 {
        c1 = crc32c_update(c1, &r[0..8]);
        c2 = crc32c_update(c2, &r[8..16]);
        c0 = crc32c_update(c0, &r[16..24]);
        r = &r[24..];
    }
    if !r.is_empty() {
        c1 = crc32c_update(c1, &word_at(r).to_le_bytes());
    }
    if r.len() > 8 {
        c2 = crc32c_update(c2, &word_at(&r[8..]).to_le_bytes());
    }
    if r.len() > 16 {
        c0 = crc32c_update(c0, &word_at(&r[16..]).to_le_bytes());
    }
    hash1(
        ((u64::from(c1) << 32) | u64::from(c0))
            ^ u64::from(c2).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::from(total),
    )
}

#[inline(always)]
pub(crate) unsafe fn sv_hash(h: u64, v: &SiftStrView, mix: bool) -> u64 {
    if v.len > 12 {
        let p = v.u as usize as *const u8;
        // SAFETY: caller guarantees `v.u` points to `v.len` readable bytes.
        let bytes = unsafe { slice::from_raw_parts(p, v.len as usize) };
        return hash_step(h, agg_hash_bytes(bytes), mix);
    }
    hash_step(hash_step(h, sv_hdr(v), mix), v.u, true)
}

#[inline(always)]
pub(crate) unsafe fn mask_row_bit(mask: *const u64, i: usize) -> bool {
    if mask.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `mask` covers bit `i`.
    unsafe { ((*mask.add(i >> 6) >> (i & 63)) & 1) != 0 }
}

#[inline(always)]
pub(crate) fn add_f64_canon(a: f64, b: f64) -> f64 {
    let s = a + b;
    if s.is_nan() {
        f64::from_bits(0x7FF8_0000_0000_0000)
    } else {
        s
    }
}

#[inline(always)]
pub(crate) unsafe fn upd_minmax_f64(mn: *mut f64, mx: *mut f64, g: usize, v: f64) {
    // SAFETY: caller guarantees `g` is in bounds of `mn` and `mx`.
    unsafe {
        let a = *mn.add(g);
        let b = *mx.add(g);
        let nan = v.is_nan();
        let lt = !(a < v || (nan && !a.is_nan())) || (nan && a > b);
        let gt = !(v < b || (b.is_nan() && !nan));
        if lt {
            *mn.add(g) = v;
        }
        if gt {
            *mx.add(g) = v;
        }
    }
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn mask_op_vec<V: Copy, A, const STEP: usize>(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    c: *const u64,
    n: u16,
    andn: bool,
    mut acc: A,
    load: impl Fn(*const u64) -> V,
    store: impl Fn(*mut u64, V),
    v_and: impl Fn(V, V) -> V,
    v_andnot: impl Fn(V, V) -> V,
    mut on_vec: impl FnMut(&mut A, V),
    finish_pc: impl FnOnce(A) -> u64,
) -> u16 {
    let full = ak_nw(n).saturating_sub(usize::from((n & 63) != 0));
    let mut w = 0usize;
    while w + STEP <= full {
        // SAFETY: `w + STEP <= full` keeps all vector loads/stores in bounds.
        unsafe {
            let va = load(a.add(w));
            let vb = load(b.add(w));
            let mut x = if andn {
                v_andnot(vb, va)
            } else {
                v_and(va, vb)
            };
            if !c.is_null() {
                x = v_and(x, load(c.add(w)));
            }
            store(dst.add(w), x);
            on_vec(&mut acc, x);
        }
        w += STEP;
    }
    // SAFETY: forwards remaining words to scalar tail helper.
    unsafe { mask_tail_finish(dst, a, b, c, w, n, andn, finish_pc(acc)) }
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn mask_tail_finish(
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    c: *const u64,
    mut w: usize,
    n: u16,
    andn: bool,
    mut pc: u64,
) -> u16 {
    let nw = ak_nw(n);
    while w < nw {
        // SAFETY: `w < nw`; `c` only read when non-null.
        unsafe {
            let av = *a.add(w);
            let bv = *b.add(w);
            let mut v = if andn { av & !bv } else { av & bv };
            if !c.is_null() {
                v &= *c.add(w);
            }
            if w + 1 == nw {
                v &= ak_tail(n);
            }
            *dst.add(w) = v;
            pc += u64::from(popcount_u64(v));
        }
        w += 1;
    }
    pc as u16
}

#[inline(always)]
pub(crate) unsafe fn call_in_set(
    out: *mut u64,
    v: *const i64,
    n: u16,
    set: *const i64,
    nset: u8,
    f: impl FnOnce(&mut [u64], &[i64], &[i64]),
) {
    if n == 0 {
        return;
    }
    let set_s = if nset == 0 || set.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `set` holds `nset` i64s.
        unsafe { slice::from_raw_parts(set, usize::from(nset)) }
    };
    // SAFETY: caller guarantees `out[..ceil(n/64)]` and `v[..n]`.
    unsafe {
        f(
            slice::from_raw_parts_mut(out, ak_nw(n)),
            slice::from_raw_parts(v, n as usize),
            set_s,
        );
    }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn call_hash_i64_sel(
    h: *mut u64,
    v: *const i64,
    sel: *const u16,
    n: u16,
    mix: bool,
    f: impl FnOnce(&mut [u64], &[i64], Option<&[u16]>, bool),
) {
    if n == 0 {
        return;
    }
    if sel.is_null() {
        // SAFETY: caller guarantees `h[..n]` and `v[..n]`.
        unsafe {
            f(
                slice::from_raw_parts_mut(h, n as usize),
                slice::from_raw_parts(v, n as usize),
                None,
                mix,
            );
        }
        return;
    }
    // SAFETY: caller guarantees `sel` holds `n` u16 indices.
    let sel_s = unsafe { slice::from_raw_parts(sel, n as usize) };
    let max_idx = sel_s.iter().copied().map(usize::from).max().unwrap_or(0);
    // SAFETY: caller guarantees `v` covers `0..=max_idx`.
    unsafe {
        f(
            slice::from_raw_parts_mut(h, n as usize),
            slice::from_raw_parts(v, max_idx + 1),
            Some(sel_s),
            mix,
        );
    }
}

#[inline(always)]
pub(crate) unsafe fn call_sum_i64(
    v: *const i64,
    mask: *const u64,
    n: u16,
    init: SiftI128,
    f: impl FnOnce(&[i64], Option<&[u64]>) -> i128,
) -> SiftI128 {
    if n == 0 {
        return init;
    }
    let ms = if mask.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `mask` covers `n` bits.
        Some(unsafe { slice::from_raw_parts(mask, ak_nw(n)) })
    };
    // SAFETY: caller guarantees `v[..n]`.
    let s = f(unsafe { slice::from_raw_parts(v, n as usize) }, ms);
    sift_i128_of(i128_of(init).wrapping_add(s))
}

#[inline(always)]
pub(crate) unsafe fn call_sum_f64(
    v: *const f64,
    mask: *const u64,
    n: u16,
    init: f64,
    f: impl FnOnce(&[f64], Option<&[u64]>, f64) -> f64,
) -> f64 {
    let ms = if mask.is_null() || n == 0 {
        None
    } else {
        // SAFETY: caller guarantees `mask` covers `n` bits.
        Some(unsafe { slice::from_raw_parts(mask, ak_nw(n)) })
    };
    let vs = if n == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `v[..n]`.
        unsafe { slice::from_raw_parts(v, n as usize) }
    };
    f(vs, ms, init)
}

#[inline(always)]
pub(crate) unsafe fn call_minmax<T: Copy>(
    mn: *mut T,
    mx: *mut T,
    v: *const T,
    mask: *const u64,
    n: u16,
    f: impl FnOnce(&[T], Option<&[u64]>) -> Option<(T, T)>,
) -> bool {
    if n == 0 {
        return false;
    }
    let ms = if mask.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `mask` covers `n` bits.
        Some(unsafe { slice::from_raw_parts(mask, ak_nw(n)) })
    };
    // SAFETY: caller guarantees `v[..n]`.
    if let Some((lo, hi)) = f(unsafe { slice::from_raw_parts(v, n as usize) }, ms) {
        // SAFETY: caller guarantees `mn` and `mx` are writable.
        unsafe {
            *mn = lo;
            *mx = hi;
        }
        true
    } else {
        false
    }
}

#[inline(always)]
pub(crate) unsafe fn mask_and_gran_with(
    mask_and_fn: unsafe extern "C" fn(*mut u64, *const u64, *const u64, u16) -> u16,
    dst: *mut u64,
    a: *const u64,
    b: *const u64,
    n: u16,
) -> u16 {
    let mut pc = 0u32;
    let mut from = 0u32;
    while from < u32::from(n) {
        let len = (u32::from(n) - from).min(SIFT_VEC_LEN as u32) as u16;
        let off = (from / 64) as usize;
        // SAFETY: caller guarantees `dst`, `a`, `b` cover `n` bits.
        pc += u32::from(unsafe { mask_and_fn(dst.add(off), a.add(off), b.add(off), len) });
        from += SIFT_VEC_LEN as u32;
    }
    pc as u16
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn sbbf_probe_vec_i64_with(
    level: u32,
    cmp_i64_fn: unsafe extern "C" fn(*mut u64, *const i64, u16, u32, i64),
    hash_i64_fn: unsafe extern "C" fn(*mut u64, *const i64, *const u16, u16, bool),
    blocks: *const c_void,
    nblocks: u32,
    min_key: i64,
    max_key: i64,
    keys: *const i64,
    io_mask: *mut u64,
    n: u16,
) -> u16 {
    let ops = sift_sbbf_ops_for(level);
    let nw = ak_nw(n);
    let mut left = 0u32;
    for w in 0..nw {
        let len = (n as usize - w * 64).min(64) as u16;
        let mut ge = 0u64;
        let mut le = 0u64;
        // SAFETY: `keys.add(w * 64)` holds `len` i64s; `io_mask.add(w)` is valid.
        unsafe {
            cmp_i64_fn(&mut ge, keys.add(w * 64), len, 5, min_key);
            cmp_i64_fn(&mut le, keys.add(w * 64), len, 3, max_key);
            let slot = io_mask.add(w);
            *slot &= ge & le & ak_tail(len);
            if *slot != 0 {
                let mut h = [0u64; 64];
                hash_i64_fn(h.as_mut_ptr(), keys.add(w * 64), ptr::null(), len, false);
                *slot = ((*ops).probe_word)(blocks, nblocks, h.as_ptr(), *slot);
            }
            left += popcount_u64(*slot);
        }
    }
    left as u16
}

macro_rules! def_sbbf_slots {
    ($mod_name:ident, $level:expr, $mask_and:path, $cmp_i64:path, $hash_i64:path) => {
        pub(crate) mod $mod_name {
            use core::ffi::c_void;

            use crate::sketches::{
                sift_sbbf_ops_for, sift_sbbf_probe_all_at, sift_sbbf_probe_any_at,
                sift_sbbf_probe_batch_at,
            };
            use crate::sys::simd::agg_kern::{mask_and_gran_with, sbbf_probe_vec_i64_with};

            pub(crate) unsafe extern "C" fn mask_and_gran(
                dst: *mut u64,
                a: *const u64,
                b: *const u64,
                n: u16,
            ) -> u16 {
                // SAFETY: forwards validated arguments.
                unsafe { mask_and_gran_with($mask_and, dst, a, b, n) }
            }

            pub(crate) unsafe extern "C" fn sbbf_probe_any(
                blocks: *const c_void,
                nblocks: u32,
                hashes: *const u64,
                nhashes: u32,
            ) -> bool {
                // SAFETY: forwards validated arguments to SBBF ops for this level.
                unsafe {
                    sift_sbbf_probe_any_at(
                        sift_sbbf_ops_for($level),
                        blocks,
                        nblocks,
                        hashes,
                        nhashes,
                    )
                }
            }

            pub(crate) unsafe extern "C" fn sbbf_probe_all(
                blocks: *const c_void,
                nblocks: u32,
                hashes: *const u64,
                nhashes: u32,
            ) -> bool {
                // SAFETY: forwards validated arguments to SBBF ops for this level.
                unsafe {
                    sift_sbbf_probe_all_at(
                        sift_sbbf_ops_for($level),
                        blocks,
                        nblocks,
                        hashes,
                        nhashes,
                    )
                }
            }

            pub(crate) unsafe extern "C" fn sbbf_probe_vec_hash(
                blocks: *const c_void,
                nblocks: u32,
                hashes: *const u64,
                io_mask: *mut u64,
                n: u16,
            ) -> u16 {
                // SAFETY: forwards validated arguments to SBBF ops for this level.
                unsafe {
                    sift_sbbf_probe_batch_at(
                        sift_sbbf_ops_for($level),
                        blocks,
                        nblocks,
                        hashes,
                        io_mask,
                        n,
                    )
                }
            }

            pub(crate) unsafe extern "C" fn sbbf_probe_vec_i64(
                blocks: *const c_void,
                nblocks: u32,
                min_key: i64,
                max_key: i64,
                keys: *const i64,
                io_mask: *mut u64,
                n: u16,
            ) -> u16 {
                // SAFETY: forwards validated arguments.
                unsafe {
                    sbbf_probe_vec_i64_with(
                        $level, $cmp_i64, $hash_i64, blocks, nblocks, min_key, max_key, keys,
                        io_mask, n,
                    )
                }
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use def_sbbf_slots;

def_sbbf_slots!(
    sbbf_sc,
    sift_abi::SIFT_SIMD_SCALAR,
    crate::sys::simd::agg_kern_scalar::ak_mask_and_sc,
    crate::sys::simd::agg_kern_scalar::ak_cmp_i64_sc,
    crate::sys::simd::agg_kern_scalar::ak_hash_i64_sc
);

#[allow(dead_code)]
const AGG_SCALAR_TABLE: SiftAggKernels = SiftAggKernels {
    mask_andn_del: ak_mask_andn_del_sc,
    mask_and: ak_mask_and_sc,
    mask_to_sel16: ak_mask_to_sel16_sc,
    key_present_apply: ak_key_present_apply_sc,
    cmp_i32: ak_cmp_i32_sc,
    cmp_i64: ak_cmp_i64_sc,
    cmp_f64: ak_cmp_f64_sc,
    cmp_i128: ak_cmp_i128_sc,
    cmp2_i32: ak_cmp2_i32_sc,
    cmp2_i64: ak_cmp2_i64_sc,
    cmp2_f64: ak_cmp2_f64_sc,
    lut_u32: ak_lut_u32_sc,
    in_set_i64: ak_in_set_i64_sc,
    cmp_strview_eq: ak_cmp_strview_eq_sc,
    stream_run_ne_i64: ak_stream_run_ne_i64_sc,
    hash_i32: ak_hash_i32_sc,
    hash_i64: ak_hash_i64_sc,
    hash_i128: ak_hash_i128_sc,
    hash_strview: ak_hash_strview_sc,
    sum_i32: ak_sum_i32_sc,
    sum_i64_checked: ak_sum_i64_checked_sc,
    sum_i64_to_i128: ak_sum_i64_to_i128_sc,
    sum_i128: ak_sum_i128_sc,
    sum_f64_fast: ak_sum_f64_fast_sc,
    minmax_i32: ak_minmax_i32_sc,
    minmax_i64: ak_minmax_i64_sc,
    minmax_i128: ak_minmax_i128_sc,
    minmax_f64: ak_minmax_f64_sc,
    count_gid: ak_count_gid_sc,
    sum_gid_i32: ak_sum_gid_i32_sc,
    sum_gid_i64: ak_sum_gid_i64_sc,
    sum_gid_i64_to_i128: ak_sum_gid_i64_to_i128_sc,
    sum_gid_i128: ak_sum_gid_i128_sc,
    sum_gid_f64_fast: ak_sum_gid_f64_fast_sc,
    minmax_gid_i64: ak_minmax_gid_i64_sc,
    minmax_gid_f64: ak_minmax_gid_f64_sc,
    lin_i64: ak_lin_i64_sc,
    mulw_i64: ak_mulw_i64_sc,
    mask_and_gran: sbbf_sc::mask_and_gran,
    dict_pair_gid: ak_dict_pair_gid_sc,
    sbbf_probe_any: sbbf_sc::sbbf_probe_any,
    sbbf_probe_all: sbbf_sc::sbbf_probe_all,
    sbbf_probe_vec_hash: sbbf_sc::sbbf_probe_vec_hash,
    sbbf_probe_vec_i64: sbbf_sc::sbbf_probe_vec_i64,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx2: SiftAggKernels = super::agg_kern_avx2::AGG_TABLE_AVX2;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx512: SiftAggKernels = super::agg_kern_avx512::AGG_TABLE_AVX512;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx512_conflict: SiftAggKernels =
    super::agg_kern_avx512::AGG_TABLE_AVX512_CONFLICT;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx2: SiftAggKernels = AGG_SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx512: SiftAggKernels = AGG_SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_aggkern_avx512_conflict: SiftAggKernels = AGG_SCALAR_TABLE;

#[unsafe(no_mangle)]
pub static sift_aggkern_neon: SiftAggKernels = AGG_SCALAR_TABLE;

#[unsafe(no_mangle)]
pub static sift_aggkern_neon_vector: SiftAggKernels = AGG_SCALAR_TABLE;
