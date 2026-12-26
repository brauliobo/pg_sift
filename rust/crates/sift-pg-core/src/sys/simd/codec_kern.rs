//! Shared types, marshaling helpers, scalar fallbacks, and exported C-ABI
//! dispatch tables for the column chunk codec (`src/col/codec/{avx2,avx512,neon}.c`).

use core::ffi::c_void;
use core::slice;

use sift_simd::bits::{bytes_to_bits_scalar, count_nonzero_u8_scalar};
use sift_simd::codec::{
    I64StatsDelta, alp_f8_from_keys_scalar, alprd_decode_f8_scalar, bss_decode_f8_scalar,
    bss_encode_f8_scalar, delta_u32_scalar, f8_to_key, for_i64_u8_scalar, for_i64_u16_scalar,
    for_i64_u32_scalar, for_i64_u64_scalar, i64_stats_delta_scalar, max32_scalar, pack_stride,
    pack32_scalar, packed_u32_len, prefix32_scalar, prefix64_scalar, range_u8_scalar,
    range_u16_scalar, range_u32_scalar, range_u64_scalar, sub_base_u32_scalar, unpack32_scalar,
};

/// C-ABI mirror of `SiftCcKernels` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCcKernels {
    pub unpack32:
        unsafe extern "C" fn(src: *const u32, w: u32, rows: u32, base: u32, dst: *mut u32),
    pub pack32: unsafe extern "C" fn(src: *const u32, w: u32, rows: u32, dst: *mut u32),
    pub i64_stats_delta: unsafe extern "C" fn(
        v: *const i64,
        n: u32,
        mn: *mut i64,
        mx: *mut i64,
        dmin: *mut i64,
        dmax: *mut i64,
        nruns: *mut u32,
    ),
    pub sub_base_u32: unsafe extern "C" fn(v: *const i64, n: u32, base: i64, dst: *mut u32),
    pub delta_u32: unsafe extern "C" fn(v: *const i64, n: u32, dmin: i64, dst: *mut u32),
    pub unpack_range32: unsafe extern "C" fn(
        src: *const u32,
        w: u32,
        rows: u32,
        lo: u32,
        span: u32,
        bits: *mut u64,
    ),
    pub prefix32: unsafe extern "C" fn(a: *const u32, n: u32, dst: *mut u32, first: u32, add: u32),
    pub prefix64: unsafe extern "C" fn(a: *const u32, n: u32, dst: *mut i64, first: i64, add: i64),
    pub max32: unsafe extern "C" fn(a: *const u32, n: u32) -> u32,
    pub alp_keys_f8:
        unsafe extern "C" fn(dst: *mut i64, u: *const u32, n: u32, dbase: i64, div: f64),
    pub alp_keys_f4:
        unsafe extern "C" fn(dst: *mut i64, u: *const u32, n: u32, dbase: i64, div: f32),
    pub rle_expand32:
        unsafe extern "C" fn(vals: *const u32, lens: *const u32, nruns: u32, dst: *mut u32),
    pub scale32: unsafe extern "C" fn(a: *mut u32, n: u32, base: u32, mul: u32),
    pub scale64: unsafe extern "C" fn(a: *mut i64, n: u32, base: i64, mul: i64),
    pub alp_f8: unsafe extern "C" fn(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f64),
    pub alp_f4: unsafe extern "C" fn(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f32),
    pub range:
        [unsafe extern "C" fn(a: *const c_void, n: u32, lo: u64, span: u64, bits: *mut u64); 4],
    pub for_i64: [unsafe extern "C" fn(a: *const c_void, n: u32, base: i64, dst: *mut i64); 4],
    pub for_i64_sel:
        [unsafe extern "C" fn(a: *const c_void, idx: *const u32, n: u32, base: i64, dst: *mut i64);
            4],
    pub gather_u32: unsafe extern "C" fn(a: *const u32, idx: *const u32, n: u32, dst: *mut u32),
    pub f8_from_keys: unsafe extern "C" fn(a: *mut i64, n: u32),
    pub bss_decode_f8:
        unsafe extern "C" fn(planes: *const u8, nvals: u32, k0: u32, n: u32, out: *mut f64),
    pub bss_encode_f8: unsafe extern "C" fn(vals: *const f64, n: u32, planes: *mut u8),
    pub bytes_to_bits: unsafe extern "C" fn(flags: *const u8, n: u32, invert: bool, out: *mut u8),
    pub count_nonzero_u8: unsafe extern "C" fn(a: *const u8, n: u32) -> u32,
    pub alprd_decode_f8: unsafe extern "C" fn(
        codes: *const u8,
        clen: u64,
        rights: *const u8,
        rlen: u64,
        dict: *const u16,
        nd: u8,
        rb: u8,
        tz: u8,
        k0: u32,
        n: u32,
        out: *mut f64,
    ) -> bool,
}

#[inline(always)]
pub(crate) const fn sift_col_nwords(n: u32) -> usize {
    ((n as usize).div_ceil(512)) * 8
}

#[inline(always)]
pub(crate) unsafe fn zero_pad_bits(bits: *mut u64, n: u32) {
    let used = (n as usize).div_ceil(64);
    let total = sift_col_nwords(n);
    if used < total {
        // SAFETY: caller guarantees `bits` has `SIFT_COL_NWORDS(n)` writable u64s.
        unsafe { slice::from_raw_parts_mut(bits.add(used), total - used).fill(0) };
    }
}

#[inline(always)]
pub(crate) unsafe fn call_unpack32(
    src: *const u32,
    w: u32,
    rows: u32,
    base: u32,
    dst: *mut u32,
    f: impl FnOnce(&[u32], u32, u32, u32, &mut [u32]),
) {
    if rows == 0 {
        return;
    }
    let slen = packed_u32_len(rows, w);
    let src_s = if slen == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `src` holds `packed_u32_len(rows, w)` u32s.
        unsafe { slice::from_raw_parts(src, slen) }
    };
    // SAFETY: caller guarantees `dst` holds `rows * 32` u32s.
    f(src_s, w, rows, base, unsafe {
        slice::from_raw_parts_mut(dst, (rows as usize) * 32)
    });
}

#[inline(always)]
pub(crate) unsafe fn call_pack32(
    src: *const u32,
    w: u32,
    rows: u32,
    dst: *mut u32,
    f: impl FnOnce(&[u32], u32, u32, &mut [u32]),
) {
    if rows == 0 || w == 0 {
        return;
    }
    // SAFETY: caller guarantees `src` and `dst` lengths.
    unsafe {
        f(
            slice::from_raw_parts(src, (rows as usize) * 32),
            w,
            rows,
            slice::from_raw_parts_mut(dst, packed_u32_len(rows, w)),
        );
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn call_stats_delta(
    v: *const i64,
    n: u32,
    mn: *mut i64,
    mx: *mut i64,
    dmin: *mut i64,
    dmax: *mut i64,
    nruns: *mut u32,
    f: impl FnOnce(&[i64]) -> I64StatsDelta,
) {
    let s = if n == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees `v` holds `n` i64s.
        unsafe { slice::from_raw_parts(v, n as usize) }
    };
    let st = f(s);
    // SAFETY: caller guarantees output pointers are writable.
    unsafe {
        *mn = st.min;
        *mx = st.max;
        *dmin = st.dmin;
        *dmax = st.dmax;
        *nruns = st.nruns;
    }
}

#[inline(always)]
pub(crate) unsafe fn call_range_u<T>(
    a: *const c_void,
    n: u32,
    bits: *mut u64,
    f: impl FnOnce(&[T], &mut [u64]),
) {
    if n > 0 {
        // SAFETY: caller guarantees `a` holds `n` elements of `T` and `bits` holds `SIFT_COL_NWORDS(n)` words.
        unsafe {
            f(
                slice::from_raw_parts(a.cast::<T>(), n as usize),
                slice::from_raw_parts_mut(bits, (n as usize).div_ceil(64)),
            );
        }
    }
    // SAFETY: `bits` has `SIFT_COL_NWORDS(n)` words.
    unsafe { zero_pad_bits(bits, n) };
}

#[inline(always)]
pub(crate) unsafe fn unpack_range32_rows(
    mut src: *const u32,
    w: u32,
    rows: u32,
    lo: u32,
    span: u32,
    bits: *mut u64,
    mut eval_row: impl FnMut(*const u32, u32, bool) -> u32,
) {
    let out = bits.cast::<u32>();
    // SAFETY: caller guarantees `bits` holds `(rows + 1) / 2` u64s.
    unsafe {
        if (rows & 1) != 0 {
            *out.add(rows as usize) = 0;
        }
        if w == 0 {
            let fill = if 0u32.wrapping_sub(lo) <= span {
                u32::MAX
            } else {
                0
            };
            slice::from_raw_parts_mut(out, rows as usize).fill(fill);
            return;
        }
        let mut row = 0u32;
        while row < rows {
            let r_blk = (rows - row).min(32);
            for r in 0..r_blk {
                let bp = r * w;
                let s = bp & 31;
                let a = src.add(((bp >> 5) as usize) * 32);
                *out.add(row as usize) = eval_row(a, s, s + w > 32);
                row += 1;
            }
            src = src.add(pack_stride(r_blk, w));
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn scale_vec<T, const STEP: usize>(
    a: *mut T,
    n: u32,
    mut step: impl FnMut(*mut T),
    tail: impl FnOnce(*mut T, u32),
) {
    let mut i = 0u32;
    while i + (STEP as u32) <= n {
        // SAFETY: `i + STEP <= n` stays within `a`.
        unsafe { step(a.add(i as usize)) };
        i += STEP as u32;
    }
    // SAFETY: finishes remaining tail entries.
    unsafe { tail(a.add(i as usize), n - i) };
}

#[inline(always)]
pub(crate) unsafe fn call_for_i64_u<T>(
    a: *const c_void,
    n: u32,
    base: i64,
    dst: *mut i64,
    f: impl FnOnce(&[T], i64, &mut [i64]),
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `a` holds `n` elements of `T` and `dst` holds `n` i64s.
    unsafe {
        f(
            slice::from_raw_parts(a.cast::<T>(), n as usize),
            base,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) unsafe fn call_alprd_f8(
    codes: *const u8,
    clen: u64,
    rights: *const u8,
    rlen: u64,
    dict: *const u16,
    nd: u8,
    rb: u8,
    tz: u8,
    k0: u32,
    n: u32,
    out: *mut f64,
    f: impl FnOnce(&[u8], &[u8], &[u16; 8], u8, u8, u8, usize, &mut [f64]) -> bool,
) -> bool {
    if n == 0 {
        return true;
    }
    let mut d = [0u16; 8];
    let nd_clamped = usize::from(nd).min(8);
    if !dict.is_null() {
        // SAFETY: caller guarantees `dict` holds at least `nd` entries (up to 8).
        d[..nd_clamped].copy_from_slice(unsafe { slice::from_raw_parts(dict, nd_clamped) });
    }
    // SAFETY: caller guarantees `codes` holds `clen as usize` readable elements when non-null.
    let cs = unsafe { crate::guard::opt_slice(codes, clen as usize) };
    // SAFETY: caller guarantees `rights` holds `rlen as usize` readable elements when non-null.
    let rs = unsafe { crate::guard::opt_slice(rights, rlen as usize) };
    // SAFETY: caller guarantees `out` holds `n` f64s.
    f(cs, rs, &d, nd, rb, tz, k0 as usize, unsafe {
        slice::from_raw_parts_mut(out, n as usize)
    })
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_unpack32_sc(
    src: *const u32,
    w: u32,
    rows: u32,
    base: u32,
    dst: *mut u32,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_unpack32(src, w, rows, base, dst, unpack32_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_pack32_sc(src: *const u32, w: u32, rows: u32, dst: *mut u32) {
    // SAFETY: forwards validated arguments.
    unsafe { call_pack32(src, w, rows, dst, pack32_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_i64_stats_delta_sc(
    v: *const i64,
    n: u32,
    mn: *mut i64,
    mx: *mut i64,
    dmin: *mut i64,
    dmax: *mut i64,
    nruns: *mut u32,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_stats_delta(v, n, mn, mx, dmin, dmax, nruns, i64_stats_delta_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_sub_base_u32_sc(v: *const i64, n: u32, base: i64, dst: *mut u32) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v` and `dst` have `n` elements.
    unsafe {
        sub_base_u32_scalar(
            slice::from_raw_parts(v, n as usize),
            base,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_delta_u32_sc(v: *const i64, n: u32, dmin: i64, dst: *mut u32) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `v` and `dst` have `n` elements.
    unsafe {
        delta_u32_scalar(
            slice::from_raw_parts(v, n as usize),
            dmin,
            slice::from_raw_parts_mut(dst, n as usize),
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_unpack_range32_sc(
    mut src: *const u32,
    w: u32,
    rows: u32,
    lo: u32,
    span: u32,
    bits: *mut u64,
) {
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let nw = (rows as usize).div_ceil(2);
    if nw > 0 {
        // SAFETY: caller guarantees `bits` has `(rows + 1) / 2` u64s.
        unsafe { slice::from_raw_parts_mut(bits, nw).fill(0) };
    }
    let mut row = 0u32;
    while row < rows {
        let r_blk = (rows - row).min(32);
        for r in 0..r_blk {
            let bp = r * w;
            let s = bp & 31;
            let mut m = 0u32;
            // SAFETY: `a` points within the packed block.
            let a = unsafe { src.add(((bp >> 5) as usize) * 32) };
            for l in 0..32usize {
                let mut x = if w != 0 {
                    // SAFETY: packed layout has 32 lanes per word row.
                    unsafe { core::ptr::read_unaligned(a.add(l)) >> s }
                } else {
                    0
                };
                if w != 0 && s + w > 32 {
                    // SAFETY: cross-word read stays inside block stride.
                    x |= unsafe { core::ptr::read_unaligned(a.add(32 + l)) << (32 - s) };
                }
                if (x & mask).wrapping_sub(lo) <= span {
                    m |= 1u32 << l;
                }
            }
            // SAFETY: `(row / 2) < nw`.
            unsafe { *bits.add((row / 2) as usize) |= u64::from(m) << ((row & 1) * 32) };
            row += 1;
        }
        // SAFETY: advance by block stride.
        src = unsafe { src.add(pack_stride(r_blk, w)) };
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_prefix32_sc(
    a: *const u32,
    n: u32,
    dst: *mut u32,
    first: u32,
    add: u32,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `a` and `dst` hold `n` elements.
    unsafe {
        prefix32_scalar(
            slice::from_raw_parts(a, n as usize),
            slice::from_raw_parts_mut(dst, n as usize),
            first,
            add,
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_prefix64_sc(
    a: *const u32,
    n: u32,
    dst: *mut i64,
    first: i64,
    add: i64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `a` and `dst` hold `n` elements.
    unsafe {
        prefix64_scalar(
            slice::from_raw_parts(a, n as usize),
            slice::from_raw_parts_mut(dst, n as usize),
            first,
            add,
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_max32_sc(a: *const u32, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `a` holds `n` u32s.
    max32_scalar(unsafe { slice::from_raw_parts(a, n as usize) })
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_alp_keys_f8_sc(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f64,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `u` and `dst` hold `n` elements.
        unsafe {
            let v = ((dbase as u64).wrapping_add(u64::from(*u.add(i))) as i64) as f64 / div;
            *dst.add(i) = f8_to_key(v);
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_alp_keys_f4_sc(
    dst: *mut i64,
    u: *const u32,
    n: u32,
    dbase: i64,
    div: f32,
) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `u` and `dst` hold `n` elements.
        unsafe {
            let iv = (dbase as u64).wrapping_add(u64::from(*u.add(i))) as u32 as i32;
            *dst.add(i) = f8_to_key(f64::from((iv as f32) / div));
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_alp_f8_sc(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f64) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `u` and `dst` hold `n` elements.
        unsafe {
            *dst.add(i) = ((dbase as u64).wrapping_add(u64::from(*u.add(i))) as i64) as f64 / div;
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_alp_f4_sc(dst: *mut f64, u: *const u32, n: u32, dbase: i64, div: f32) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `u` and `dst` hold `n` elements.
        unsafe {
            let iv = (dbase as u64).wrapping_add(u64::from(*u.add(i))) as u32 as i32;
            *dst.add(i) = f64::from((iv as f32) / div);
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_rle_expand32_sc(
    vals: *const u32,
    lens: *const u32,
    nruns: u32,
    mut dst: *mut u32,
) {
    for r in 0..(nruns as usize) {
        // SAFETY: caller guarantees `vals`/`lens` have `nruns` elements and `dst` holds the sum of `lens`.
        unsafe {
            let v = *vals.add(r);
            let len = *lens.add(r) as usize;
            slice::from_raw_parts_mut(dst, len).fill(v);
            dst = dst.add(len);
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_scale32_sc(a: *mut u32, n: u32, base: u32, mul: u32) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `a` holds `n` u32s.
        unsafe {
            let p = a.add(i);
            *p = base.wrapping_add(mul.wrapping_mul(*p));
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_scale64_sc(a: *mut i64, n: u32, base: i64, mul: i64) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `a` holds `n` i64s.
        unsafe {
            let p = a.add(i);
            *p = (base as u64).wrapping_add((mul as u64).wrapping_mul(*p as u64)) as i64;
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_range_u8_sc(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe {
        call_range_u::<u8>(a, n, bits, |s, b| {
            range_u8_scalar(s, lo as u8, span as u8, b)
        })
    };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_range_u16_sc(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe {
        call_range_u::<u16>(a, n, bits, |s, b| {
            range_u16_scalar(s, lo as u16, span as u16, b);
        });
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_range_u32_sc(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe {
        call_range_u::<u32>(a, n, bits, |s, b| {
            range_u32_scalar(s, lo as u32, span as u32, b);
        });
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_range_u64_sc(
    a: *const c_void,
    n: u32,
    lo: u64,
    span: u64,
    bits: *mut u64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { call_range_u::<u64>(a, n, bits, |s, b| range_u64_scalar(s, lo, span, b)) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_i64_u8_sc(a: *const c_void, n: u32, base: i64, dst: *mut i64) {
    // SAFETY: forwards validated arguments.
    unsafe { call_for_i64_u::<u8>(a, n, base, dst, for_i64_u8_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_i64_u16_sc(a: *const c_void, n: u32, base: i64, dst: *mut i64) {
    // SAFETY: forwards validated arguments.
    unsafe { call_for_i64_u::<u16>(a, n, base, dst, for_i64_u16_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_i64_u32_sc(a: *const c_void, n: u32, base: i64, dst: *mut i64) {
    // SAFETY: forwards validated arguments.
    unsafe { call_for_i64_u::<u32>(a, n, base, dst, for_i64_u32_scalar) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_i64_u64_sc(a: *const c_void, n: u32, base: i64, dst: *mut i64) {
    // SAFETY: forwards validated arguments.
    unsafe { call_for_i64_u::<u64>(a, n, base, dst, for_i64_u64_scalar) };
}

#[inline(always)]
unsafe fn for_sel_sc<T: Copy + Into<u64>>(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    let p = a.cast::<T>();
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `idx[i]` is in bounds of `a` and `dst` holds `n` i64s.
        unsafe {
            *dst.add(i) = (base as u64).wrapping_add((*p.add(*idx.add(i) as usize)).into()) as i64;
        }
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_sel_u8_sc(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { for_sel_sc::<u8>(a, idx, n, base, dst) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_sel_u16_sc(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { for_sel_sc::<u16>(a, idx, n, base, dst) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_sel_u32_sc(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { for_sel_sc::<u32>(a, idx, n, base, dst) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_for_sel_u64_sc(
    a: *const c_void,
    idx: *const u32,
    n: u32,
    base: i64,
    dst: *mut i64,
) {
    // SAFETY: forwards validated arguments.
    unsafe { for_sel_sc::<u64>(a, idx, n, base, dst) };
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_gather_u32_sc(a: *const u32, idx: *const u32, n: u32, dst: *mut u32) {
    for i in 0..(n as usize) {
        // SAFETY: caller guarantees `idx[i]` is in bounds of `a` and `dst` holds `n` u32s.
        unsafe { *dst.add(i) = *a.add(*idx.add(i) as usize) };
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_f8_from_keys_sc(a: *mut i64, n: u32) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `a` holds `n` i64s.
    alp_f8_from_keys_scalar(unsafe { slice::from_raw_parts_mut(a, n as usize) });
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_bss_decode_f8_sc(
    planes: *const u8,
    nvals: u32,
    k0: u32,
    n: u32,
    out: *mut f64,
) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `planes` holds `8 * nvals` bytes and `out` holds `n` f64s.
    unsafe {
        bss_decode_f8_scalar(
            slice::from_raw_parts(planes, 8 * (nvals as usize)),
            nvals as usize,
            k0 as usize,
            slice::from_raw_parts_mut(out, n as usize),
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_bss_encode_f8_sc(vals: *const f64, n: u32, planes: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `vals` holds `n` f64s and `planes` holds `8 * n` bytes.
    unsafe {
        bss_encode_f8_scalar(
            slice::from_raw_parts(vals, n as usize),
            slice::from_raw_parts_mut(planes, 8 * (n as usize)),
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_bytes_to_bits_sc(flags: *const u8, n: u32, invert: bool, out: *mut u8) {
    if n == 0 {
        return;
    }
    // SAFETY: caller guarantees `flags` holds `n` bytes and `out` holds `ceil(n / 8)` bytes.
    unsafe {
        bytes_to_bits_scalar(
            slice::from_raw_parts(flags, n as usize),
            invert,
            slice::from_raw_parts_mut(out, (n as usize).div_ceil(8)),
        );
    }
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_count_nonzero_u8_sc(a: *const u8, n: u32) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `a` holds `n` bytes.
    count_nonzero_u8_scalar(unsafe { slice::from_raw_parts(a, n as usize) })
}

/// # Safety
/// Every pointer must be valid for the element counts that the length and width arguments imply.
pub unsafe extern "C" fn cc_alprd_decode_f8_sc(
    codes: *const u8,
    clen: u64,
    rights: *const u8,
    rlen: u64,
    dict: *const u16,
    nd: u8,
    rb: u8,
    tz: u8,
    k0: u32,
    n: u32,
    out: *mut f64,
) -> bool {
    // SAFETY: forwards validated arguments.
    unsafe {
        call_alprd_f8(
            codes,
            clen,
            rights,
            rlen,
            dict,
            nd,
            rb,
            tz,
            k0,
            n,
            out,
            alprd_decode_f8_scalar,
        )
    }
}

const CC_SCALAR_TABLE: SiftCcKernels = SiftCcKernels {
    unpack32: cc_unpack32_sc,
    pack32: cc_pack32_sc,
    i64_stats_delta: cc_i64_stats_delta_sc,
    sub_base_u32: cc_sub_base_u32_sc,
    delta_u32: cc_delta_u32_sc,
    unpack_range32: cc_unpack_range32_sc,
    prefix32: cc_prefix32_sc,
    prefix64: cc_prefix64_sc,
    max32: cc_max32_sc,
    alp_keys_f8: cc_alp_keys_f8_sc,
    alp_keys_f4: cc_alp_keys_f4_sc,
    rle_expand32: cc_rle_expand32_sc,
    scale32: cc_scale32_sc,
    scale64: cc_scale64_sc,
    alp_f8: cc_alp_f8_sc,
    alp_f4: cc_alp_f4_sc,
    range: [
        cc_range_u8_sc,
        cc_range_u16_sc,
        cc_range_u32_sc,
        cc_range_u64_sc,
    ],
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
    f8_from_keys: cc_f8_from_keys_sc,
    bss_decode_f8: cc_bss_decode_f8_sc,
    bss_encode_f8: cc_bss_encode_f8_sc,
    bytes_to_bits: cc_bytes_to_bits_sc,
    count_nonzero_u8: cc_count_nonzero_u8_sc,
    alprd_decode_f8: cc_alprd_decode_f8_sc,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_avx2: SiftCcKernels = super::codec_kern_avx2::CODEC_TABLE_AVX2;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_avx512: SiftCcKernels = super::codec_kern_avx512::CODEC_TABLE_AVX512;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_avx2: SiftCcKernels = CC_SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_avx512: SiftCcKernels = CC_SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_neon: SiftCcKernels = super::codec_kern_neon::CODEC_TABLE_NEON;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_cc_kernels_neon: SiftCcKernels = CC_SCALAR_TABLE;
