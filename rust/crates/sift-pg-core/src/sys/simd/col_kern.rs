//! Shared types, scalar reference fallbacks, and exported C-ABI dispatch tables
//! for `SiftColKernels` (`src/col/f1/kern/{avx2,avx512,neon}.c`).

use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::slice;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

use sift_simd::bits::{
    bits_and_count_scalar, bits_count_scalar, bits_to_flags_scalar, bits_to_idx_scalar,
};
use sift_simd::codec::{zone_notnull_scalar, zone_range_scalar};

use super::codec_kern::{
    cc_f8_from_keys_sc, cc_for_i64_u8_sc, cc_for_i64_u16_sc, cc_for_i64_u32_sc, cc_for_i64_u64_sc,
    cc_for_sel_u8_sc, cc_for_sel_u16_sc, cc_for_sel_u32_sc, cc_for_sel_u64_sc, cc_gather_u32_sc,
    cc_range_u8_sc, cc_range_u16_sc, cc_range_u32_sc, cc_range_u64_sc, zero_pad_bits,
};

/// C-ABI mirror of `SiftColKernels` in `src/core/simd_kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColKernels {
    pub range:
        [unsafe extern "C" fn(a: *const c_void, n: u32, lo: u64, span: u64, bits: *mut u64); 4],
    pub lut:
        [unsafe extern "C" fn(a: *const c_void, n: u32, lutbits: *const u64, bits: *mut u64); 3],
    pub bits_and: unsafe extern "C" fn(dst: *mut u64, src: *const u64, nwords: u32),
    pub bits_or: unsafe extern "C" fn(dst: *mut u64, src: *const u64, nwords: u32),
    pub bits_andnot: unsafe extern "C" fn(dst: *mut u64, src: *const u64, nwords: u32),
    pub bits_count: unsafe extern "C" fn(a: *const u64, nwords: u32) -> u64,
    pub bits_and_count: unsafe extern "C" fn(a: *const u64, b: *const u64, nwords: u32) -> u64,
    pub bits_to_idx:
        unsafe extern "C" fn(bits: *const u64, nwords: u32, base: u32, idx: *mut u32) -> u32,
    pub zone_range: unsafe extern "C" fn(
        mn: *const i64,
        mx: *const i64,
        n: u32,
        lo: i64,
        hi: i64,
        keep: *mut u64,
    ),
    pub zone_set:
        unsafe extern "C" fn(set: *const [u64; 4], n: u32, probe: *const u64, keep: *mut u64),
    pub zone_notnull:
        unsafe extern "C" fn(nnull: *const u32, nvals: *const u32, n: u32, keep: *mut u64),
    pub unpack: unsafe extern "C" fn(src: *const u8, bits: u32, n: u32, dst: *mut u32),
    pub for_i64: [unsafe extern "C" fn(a: *const c_void, n: u32, base: i64, dst: *mut i64); 4],
    pub for_i64_sel:
        [unsafe extern "C" fn(a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64);
            4],
    pub gather_u32: unsafe extern "C" fn(a: *const u32, idx: *const u32, n: u32, dst: *mut u32),
    pub int_stats: unsafe extern "C" fn(
        a: *const i64,
        n: u32,
        mn: *mut i64,
        mx: *mut i64,
        sum: *mut i64,
        sq: *mut u64,
    ),
    pub gather_stats: unsafe extern "C" fn(
        a: *const i64,
        idx: *const u32,
        n: u32,
        sum: *mut i64,
        mn: *mut i64,
        mx: *mut i64,
    ),
    pub f8_from_keys: unsafe extern "C" fn(a: *mut i64, n: u32),
    pub bits_to_flags: unsafe extern "C" fn(bits: *const u64, n: u32, flags: *mut u8),
    pub expand_parents: unsafe extern "C" fn(end: *const u32, np: u32, parent: *mut u32),
    pub str_contains: unsafe extern "C" fn(
        out: *mut u64,
        bytes: *const c_char,
        off: *const u32,
        n: u32,
        needle: *const c_char,
        m: u32,
        fold: bool,
    ),
    pub anc_match: unsafe extern "C" fn(
        a: *const i64,
        n: u32,
        c: u64,
        xor_mask: u64,
        bmin: u64,
        bmax: u64,
        bits: *mut u64,
    ),
    pub anc_match32: unsafe extern "C" fn(
        a: *const u32,
        n: u32,
        base: u32,
        c: u32,
        bmin: u32,
        bmax: u32,
        bits: *mut u64,
    ),
}

#[inline(always)]
pub(crate) const fn colk_tail(n: u32, w: u32) -> u64 {
    let r = n - w * 64;
    if r >= 64 { u64::MAX } else { (1u64 << r) - 1 }
}

#[inline(always)]
pub(crate) const fn anc_one(key: i64, c: u64, xor_mask: u64, bmin: u64, bmax: u64) -> bool {
    let x = (key as u64) ^ xor_mask;
    let b = x & x.wrapping_neg();
    b >= bmin && b <= bmax && x == ((c & b.wrapping_neg()) << 1).wrapping_add(b)
}

#[inline(always)]
pub(crate) const fn anc32_one(off: u32, base: u32, c: u32, bmin: u32, bmax: u32) -> bool {
    let x = base.wrapping_add(off);
    let b = x & x.wrapping_neg();
    b >= bmin && b <= bmax && ((x.wrapping_sub(b)) >> 1) == (c & b.wrapping_neg())
}

#[inline(always)]
pub(crate) const fn fold_mask(c: u8) -> u8 {
    if c.wrapping_sub(b'a') < 26 { 0x20 } else { 0 }
}

#[inline(always)]
fn colk_eq(value: &[u8], needle: &[u8], fold: bool) -> bool {
    if fold {
        value
            .iter()
            .zip(needle)
            .all(|(&a, &b)| a | fold_mask(b) == b)
    } else {
        value == needle
    }
}

#[inline]
fn colk_contains1(hay: &[u8], needle: &[u8], fold: bool) -> bool {
    let Some(last) = hay.len().checked_sub(needle.len()) else {
        return false;
    };
    let first = needle[0];
    let mask = if fold { fold_mask(first) } else { 0 };
    hay[..=last]
        .iter()
        .enumerate()
        .any(|(i, &b)| b | mask == first && colk_eq(&hay[i..i + needle.len()], needle, fold))
}

#[inline(always)]
pub(crate) unsafe fn colk_lut_sc<T: Copy>(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
    to_idx: impl Fn(T) -> usize,
) {
    let values = unsafe { opt_slice(a.cast::<T>(), n as usize) };
    let out = unsafe { opt_slice_mut(bits.cast(), values.len().div_ceil(64)) };
    super::agg_kern_scalar::write_mask(out, values, |&value| {
        let v = to_idx(value);
        // SAFETY: caller sized lutbits for all input codes.
        unsafe { (*lutbits.add(v >> 6) >> (v & 63)) & 1 != 0 }
    });
    // SAFETY: `bits` has `SIFT_COL_NWORDS(n)` words.
    unsafe { zero_pad_bits(bits, n) };
}

#[inline]
unsafe fn clear_mask<'a>(bits: *mut u64, n: usize) -> &'a mut [u64] {
    let len = n.div_ceil(64);
    // SAFETY: the caller provides len writable words, which may be uninitialized.
    unsafe { opt_slice_mut(bits.cast::<MaybeUninit<u64>>(), len) }.fill(MaybeUninit::new(0));
    unsafe { opt_slice_mut(bits, len) }
}

struct StringSearch<'a> {
    bytes: &'a [u8],
    offsets: &'a [u32],
    needle: &'a [u8],
    fold: bool,
}

impl<'a> StringSearch<'a> {
    unsafe fn new(
        bytes: *const c_char,
        off: *const u32,
        n: u32,
        needle: *const c_char,
        m: u32,
        fold: bool,
    ) -> Self {
        // SAFETY: offsets include a sentinel bounding the byte buffer.
        let offsets = unsafe { slice::from_raw_parts(off, n as usize + 1) };
        Self {
            bytes: unsafe { opt_slice(bytes.cast(), offsets[n as usize] as usize) },
            offsets,
            needle: unsafe { opt_slice(needle.cast(), m as usize) },
            fold,
        }
    }

    fn finish(&self, out: &mut [u64], start: usize) {
        for (i, pair) in self.offsets.windows(2).enumerate().skip(start) {
            let bit = 1u64 << (i & 63);
            let word = &mut out[i >> 6];
            if *word & bit == 0
                && colk_contains1(
                    &self.bytes[pair[0] as usize..pair[1] as usize],
                    self.needle,
                    self.fold,
                )
            {
                *word |= bit;
            }
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn call_zone_notnull(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
    f: impl FnOnce(&[u32], &[u32], &mut [u64]),
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `nnull`, `nvals`, `keep` lengths.
    unsafe {
        f(
            slice::from_raw_parts(nnull, n as usize),
            slice::from_raw_parts(nvals, n as usize),
            slice::from_raw_parts_mut(keep, (n as usize).div_ceil(64)),
        );
    }
}

#[inline(always)]
pub(crate) unsafe fn expand_parents_vec<V: Copy, const STEP: usize>(
    end: *const u32,
    np: u32,
    parent: *mut u32,
    splat: impl Fn(u32) -> V,
    store: impl Fn(*mut u32, V),
) {
    let mut i = 0u32;
    for p in 0..np {
        let v = splat(p);
        // SAFETY: `p < np` and caller allocates `SIFT_COL_PAD` trailing bytes on `parent`.
        let e = unsafe { *end.add(p as usize) };
        while i < e {
            // SAFETY: `parent` has trailing pad bytes.
            unsafe { store(parent.add(i as usize), v) };
            i += STEP as u32;
        }
        i = e;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn str_contains_vec<const W: usize>(
    out: *mut u64,
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    needle: *const c_char,
    m: u32,
    fold: bool,
    mut make_scan: impl FnMut(u8, u8, u8, u8, *const u8, usize) -> u64,
) {
    let out = unsafe { clear_mask(out, n as usize) };
    if n == 0 || m == 0 {
        return;
    }
    let search = unsafe { StringSearch::new(bytes, off, n, needle, m, fold) };
    let offsets = search.offsets;
    let ml = search.needle.len();
    let f_byte = search.needle[0];
    let l_byte = search.needle[ml - 1];
    let f_mask = if fold { fold_mask(f_byte) } else { 0 };
    let l_mask = if fold { fold_mask(l_byte) } else { 0 };
    let mut pos = offsets[0] as usize;
    let mut s = 0;
    while pos + ml - 1 + W <= search.bytes.len() {
        let mut cand = make_scan(f_byte, l_byte, f_mask, l_mask, search.bytes.as_ptr(), pos);
        while cand != 0 {
            let p = pos + cand.trailing_zeros() as usize;
            while offsets[s + 1] as usize <= p {
                s += 1;
            }
            if p + ml <= offsets[s + 1] as usize
                && colk_eq(&search.bytes[p..p + ml], search.needle, fold)
            {
                break;
            }
            cand &= cand - 1;
        }
        if cand != 0 {
            out[s >> 6] |= 1u64 << (s & 63);
            pos = offsets[s + 1] as usize;
        } else {
            pos += W;
        }
    }
    while s < n as usize && offsets[s + 1] as usize <= pos {
        s += 1;
    }
    search.finish(out, s);
}

#[inline(always)]
pub(crate) unsafe fn anc_match_vec<T: Copy, const STEP: usize>(
    a: *const T,
    n: u32,
    bits: *mut u64,
    mut step_mask: impl FnMut(*const T) -> u64,
    one: impl Fn(T) -> bool,
) {
    let nw = (n as usize).div_ceil(64);
    if nw > 0 {
        // SAFETY: `bits` holds `ceil(n / 64)` u64s.
        unsafe { slice::from_raw_parts_mut(bits, nw).fill(0) };
    }
    let mut i = 0u32;
    while i + (STEP as u32) <= n {
        // SAFETY: `i + STEP <= n` and `i >> 6 < nw`.
        unsafe {
            *bits.add((i >> 6) as usize) |= step_mask(a.add(i as usize)) << (i & 63);
        }
        i += STEP as u32;
    }
    for idx in i..n {
        // SAFETY: `idx < n` and `idx >> 6 < nw`.
        unsafe {
            if one(*a.add(idx as usize)) {
                *bits.add((idx >> 6) as usize) |= 1u64 << (idx & 63);
            }
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn call_zone_range(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    keep: *mut u64,
    f: impl FnOnce(&[i64], &[i64], i64, i64, &mut [u64]),
) {
    if n > 0 {
        // SAFETY: caller guarantees `mn`, `mx`, `keep` lengths.
        unsafe {
            f(
                slice::from_raw_parts(mn, n as usize),
                slice::from_raw_parts(mx, n as usize),
                lo,
                hi,
                slice::from_raw_parts_mut(keep, (n as usize).div_ceil(64)),
            );
        }
    }
    // SAFETY: `keep` holds `SIFT_COL_NWORDS(n)` words.
    unsafe { zero_pad_bits(keep, n) };
}

pub(crate) unsafe extern "C" fn colk_lut_u8_sc(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { colk_lut_sc::<u8>(a, n, lutbits, bits, usize::from) };
}

pub(crate) unsafe extern "C" fn colk_lut_u16_sc(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { colk_lut_sc::<u16>(a, n, lutbits, bits, usize::from) };
}

pub(crate) unsafe extern "C" fn colk_lut_u32_sc(
    a: *const c_void,
    n: u32,
    lutbits: *const u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { colk_lut_sc::<u32>(a, n, lutbits, bits, |x| x as usize) };
}

#[inline]
unsafe fn combine_words(dst: *mut u64, src: *const u64, n: u32, op: impl Fn(u64, u64) -> u64) {
    // SAFETY: both ranges span n words. Cell permits overlapping inputs.
    let dst = unsafe { opt_slice(dst.cast::<Cell<u64>>(), n as usize) };
    let src = unsafe { opt_slice(src.cast::<Cell<u64>>(), n as usize) };
    for (d, s) in dst.iter().zip(src) {
        d.set(op(d.get(), s.get()));
    }
}

pub(crate) unsafe extern "C" fn colk_bits_and_sc(dst: *mut u64, src: *const u64, nwords: u32) {
    unsafe { combine_words(dst, src, nwords, |a, b| a & b) };
}

pub(crate) unsafe extern "C" fn colk_bits_or_sc(dst: *mut u64, src: *const u64, nwords: u32) {
    unsafe { combine_words(dst, src, nwords, |a, b| a | b) };
}

pub(crate) unsafe extern "C" fn colk_bits_andnot_sc(dst: *mut u64, src: *const u64, nwords: u32) {
    unsafe { combine_words(dst, src, nwords, |a, b| a & !b) };
}

pub(crate) unsafe extern "C" fn colk_bits_count_sc(a: *const u64, nwords: u32) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `a` holds `nwords` u64s.
    bits_count_scalar(unsafe { slice::from_raw_parts(a, nwords as usize) })
}

pub(crate) unsafe extern "C" fn colk_bits_and_count_sc(
    a: *const u64,
    b: *const u64,
    nwords: u32,
) -> u64 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `a` and `b` hold `nwords` u64s.
    unsafe {
        bits_and_count_scalar(
            slice::from_raw_parts(a, nwords as usize),
            slice::from_raw_parts(b, nwords as usize),
        )
    }
}

pub(crate) unsafe extern "C" fn colk_bits_to_idx_sc(
    bits: *const u64,
    nwords: u32,
    base: u32,
    idx: *mut u32,
) -> u32 {
    if nwords == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `bits` holds `nwords` u64s and `idx` has capacity for all set bits + `SIFT_COL_IDXPAD`.
    unsafe {
        bits_to_idx_scalar(
            slice::from_raw_parts(bits, nwords as usize),
            base,
            slice::from_raw_parts_mut(idx, (nwords as usize) * 64),
        ) as u32
    }
}

pub(crate) unsafe extern "C" fn colk_zone_range_sc(
    mn: *const i64,
    mx: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
    keep: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_zone_range(mn, mx, n, lo, hi, keep, zone_range_scalar) };
}

pub(crate) unsafe extern "C" fn colk_zone_set_sc(
    set: *const [u64; 4],
    n: u32,
    probe: *const u64,
    keep: *mut u64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `probe` holds 4 u64s and `set` holds `n` entries.
    unsafe {
        let p = [*probe, *probe.add(1), *probe.add(2), *probe.add(3)];
        let nw = n.div_ceil(64);
        for w in 0..nw {
            let mut m = 0u64;
            let start = (w * 64) as usize;
            let end = (n as usize).min(start + 64);
            for i in start..end {
                let s = *set.add(i);
                let any = (s[0] & p[0]) | (s[1] & p[1]) | (s[2] & p[2]) | (s[3] & p[3]);
                m |= u64::from(any != 0) << (i & 63);
            }
            *keep.add(w as usize) &= m | !colk_tail(n, w);
        }
    }
}

pub(crate) unsafe extern "C" fn colk_zone_notnull_sc(
    nnull: *const u32,
    nvals: *const u32,
    n: u32,
    keep: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_zone_notnull(nnull, nvals, n, keep, zone_notnull_scalar) };
}

pub(crate) unsafe extern "C" fn colk_unpack_sc(src: *const u8, bits: u32, n: u32, dst: *mut u32) {
    let mask = if bits >= 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    for i in 0..(n as usize) {
        let pos = (i as u64) * u64::from(bits);
        // SAFETY: caller guarantees `src` has `SIFT_COL_PAD` trailing bytes.
        let raw = unsafe { ptr::read_unaligned(src.add((pos >> 3) as usize).cast::<u64>()) };
        // SAFETY: `i < n`.
        unsafe { *dst.add(i) = ((raw >> (pos & 7)) as u32) & mask };
    }
}

pub(crate) unsafe extern "C" fn colk_int_stats_sc(
    a: *const i64,
    n: u32,
    mn: *mut i64,
    mx: *mut i64,
    sum: *mut i64,
    sq: *mut u64,
) {
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    let mut s = 0u64;
    let mut q0 = 0u64;
    let mut q1 = 0u64;
    for &v in unsafe { opt_slice(a, n as usize) } {
        let sqr = (v as u64).wrapping_mul(v as u64);
        s = s.wrapping_add(v as u64);
        lo = lo.min(v);
        hi = hi.max(v);
        q0 = q0.wrapping_add(sqr & 0xFFFF_FFFF);
        q1 = q1.wrapping_add(sqr >> 32);
    }
    // SAFETY: caller guarantees output pointers are valid.
    unsafe {
        *mn = lo;
        *mx = hi;
        *sum = s as i64;
        *sq = q0;
        *sq.add(1) = q1;
    }
}

pub(crate) unsafe extern "C" fn colk_gather_stats_sc(
    a: *const i64,
    idx: *const u32,
    n: u32,
    sum: *mut i64,
    mn: *mut i64,
    mx: *mut i64,
) {
    let mut s = 0u64;
    let mut lo = i64::MAX;
    let mut hi = i64::MIN;
    for k in 0..(n as usize) {
        // SAFETY: caller guarantees `idx[k]` is in bounds of `a`.
        let v = unsafe { *a.add(*idx.add(k) as usize) };
        s = s.wrapping_add(v as u64);
        lo = lo.min(v);
        hi = hi.max(v);
    }
    // SAFETY: caller guarantees output pointers are valid.
    unsafe {
        *sum = s as i64;
        *mn = lo;
        *mx = hi;
    }
}

pub(crate) unsafe extern "C" fn colk_bits_to_flags_sc(bits: *const u64, n: u32, flags: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `bits` and `flags` lengths.
    unsafe {
        bits_to_flags_scalar(
            slice::from_raw_parts(bits, (n as usize).div_ceil(64)),
            n as usize,
            slice::from_raw_parts_mut(flags, n as usize),
        );
    }
}

pub(crate) unsafe extern "C" fn colk_expand_parents_sc(end: *const u32, np: u32, parent: *mut u32) {
    let ends = unsafe { opt_slice(end, np as usize) };
    let Some(&len) = ends.last() else { return };
    let rows = unsafe { opt_slice_mut(parent.cast::<MaybeUninit<u32>>(), len as usize) };
    let mut start = 0;
    for (p, &end) in ends.iter().enumerate() {
        rows[start..end as usize].fill(MaybeUninit::new(p as u32));
        start = end as usize;
    }
}

pub(crate) unsafe extern "C" fn colk_str_contains_sc(
    out: *mut u64,
    bytes: *const c_char,
    off: *const u32,
    n: u32,
    needle: *const c_char,
    m: u32,
    fold: bool,
) {
    let out = unsafe { clear_mask(out, n as usize) };
    if n != 0 && m != 0 {
        unsafe { StringSearch::new(bytes, off, n, needle, m, fold) }.finish(out, 0);
    }
}

#[inline]
fn mark_ancestors<T>(out: &mut [u64], values: &[T], matches: impl Fn(&T) -> bool) {
    for (i, value) in values.iter().enumerate() {
        if matches(value) {
            out[i >> 6] |= 1u64 << (i & 63);
        }
    }
}

pub(crate) unsafe extern "C" fn colk_anc_match_sc(
    a: *const i64,
    n: u32,
    c: u64,
    xor_mask: u64,
    bmin: u64,
    bmax: u64,
    bits: *mut u64,
) {
    // SAFETY: a holds n inputs and bits has space for ceil(n/64) words.
    let values = unsafe { opt_slice(a, n as usize) };
    let out = unsafe { clear_mask(bits, values.len()) };
    mark_ancestors(out, values, |&v| anc_one(v, c, xor_mask, bmin, bmax));
}

pub(crate) unsafe extern "C" fn colk_anc_match32_sc(
    a: *const u32,
    n: u32,
    base: u32,
    c: u32,
    bmin: u32,
    bmax: u32,
    bits: *mut u64,
) {
    // SAFETY: a holds n inputs and bits has space for ceil(n/64) words.
    let values = unsafe { opt_slice(a, n as usize) };
    let out = unsafe { clear_mask(bits, values.len()) };
    mark_ancestors(out, values, |&v| anc32_one(v, base, c, bmin, bmax));
}

pub const COLK_SCALAR_TABLE: SiftColKernels = SiftColKernels {
    range: [
        cc_range_u8_sc,
        cc_range_u16_sc,
        cc_range_u32_sc,
        cc_range_u64_sc,
    ],
    lut: [colk_lut_u8_sc, colk_lut_u16_sc, colk_lut_u32_sc],
    bits_and: colk_bits_and_sc,
    bits_or: colk_bits_or_sc,
    bits_andnot: colk_bits_andnot_sc,
    bits_count: colk_bits_count_sc,
    bits_and_count: colk_bits_and_count_sc,
    bits_to_idx: colk_bits_to_idx_sc,
    zone_range: colk_zone_range_sc,
    zone_set: colk_zone_set_sc,
    zone_notnull: colk_zone_notnull_sc,
    unpack: colk_unpack_sc,
    for_i64: [
        cc_for_i64_u8_sc,
        cc_for_i64_u16_sc,
        cc_for_i64_u32_sc,
        cc_for_i64_u64_sc,
    ],
    for_i64_sel: [
        cc_for_sel_u8_sc,
        cc_for_sel_u16_sc,
        cc_for_sel_u32_sc,
        cc_for_sel_u64_sc,
    ],
    gather_u32: cc_gather_u32_sc,
    int_stats: colk_int_stats_sc,
    gather_stats: colk_gather_stats_sc,
    f8_from_keys: cc_f8_from_keys_sc,
    bits_to_flags: colk_bits_to_flags_sc,
    expand_parents: colk_expand_parents_sc,
    str_contains: colk_str_contains_sc,
    anc_match: colk_anc_match_sc,
    anc_match32: colk_anc_match32_sc,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_avx2: SiftColKernels = super::col_kern_avx2::COL_TABLE_AVX2;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_avx512: SiftColKernels = super::col_kern_avx512::COL_TABLE_AVX512;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_avx2: SiftColKernels = COLK_SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_avx512: SiftColKernels = COLK_SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_neon: SiftColKernels = super::col_kern_neon::COL_TABLE_NEON;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_col_kernels_neon: SiftColKernels = COLK_SCALAR_TABLE;
