//! C-ABI FFI exports for horizontal compressed filter kernels (`src/col/granule/cfilt/kern.h`),
//! replacing `src/col/granule/cfilt/kern.c` together with `cfilt_types.rs` and `cfilt_vert.rs`.

use core::slice;

use sift_granule::cfilt::{CfTest, cf_bool};

use crate::f2::storage::codec::cfilt_types::{
    BLOCK, DictPreflight, active_cf_simd, bitmap_has, bounds_verdict, collect_set_offsets,
    dict_preflight, finish_live, invert_bits, is_range, offset_window, preflight_bits_n,
    prepare_out_and_live, set_bitmap, test_to_rust, width_mask, words_of,
};
pub use crate::f2::storage::codec::cfilt_types::{
    SiftCfBounds, SiftCfDict, SiftCfFor, SiftCfKind, SiftCfResult, SiftCfRle, SiftCfSimdOps,
    SiftCfTest,
};

#[inline]
fn range_width_scan(n: u32, out: &mut [u64], mut in_range: impl FnMut(usize) -> bool) {
    for (w, slot) in out.iter_mut().take(words_of(n)).enumerate() {
        let base = w * 64;
        let cnt = 64.min(n as usize - base);
        let mut m = 0u64;
        for j in 0..cnt {
            m |= u64::from(in_range(base + j)) << j;
        }
        *slot = m;
    }
}

#[inline]
pub(crate) fn range_width_u16(packed: &[u8], n: u32, a: u16, span: u16, out: &mut [u64]) {
    range_width_scan(n, out, |idx| {
        let o = idx * 2;
        u16::from_le_bytes([packed[o], packed[o + 1]]).wrapping_sub(a) <= span
    });
}

#[inline]
pub(crate) fn range_width_u32(packed: &[u8], n: u32, a: u32, span: u32, out: &mut [u64]) {
    range_width_scan(n, out, |idx| {
        let o = idx * 4;
        u32::from_le_bytes([packed[o], packed[o + 1], packed[o + 2], packed[o + 3]]).wrapping_sub(a)
            <= span
    });
}

#[inline]
pub(crate) fn range_width_u64(packed: &[u8], n: u32, a: u64, span: u64, out: &mut [u64]) {
    range_width_scan(n, out, |idx| {
        let o = idx * 8;
        u64::from_le_bytes([
            packed[o],
            packed[o + 1],
            packed[o + 2],
            packed[o + 3],
            packed[o + 4],
            packed[o + 5],
            packed[o + 6],
            packed[o + 7],
        ])
        .wrapping_sub(a)
            <= span
    });
}

fn unpack_block(src: &[u8], bits: u32, cnt: u32, out: &mut [u64; BLOCK as usize]) {
    let need = ((cnt as usize) * (bits as usize)).div_ceil(8);
    let mask = width_mask(bits);
    let mut tmp = [0u8; (BLOCK as usize) * 8 + 32];
    let p: &[u8] = if src.len() < need + 16 {
        tmp[..need].copy_from_slice(&src[..need]);
        &tmp
    } else {
        src
    };
    if bits <= 57 {
        for (i, slot) in out.iter_mut().take(cnt as usize).enumerate() {
            let bitpos = i * (bits as usize);
            let byte = bitpos >> 3;
            let w = u64::from_le_bytes([
                p[byte],
                p[byte + 1],
                p[byte + 2],
                p[byte + 3],
                p[byte + 4],
                p[byte + 5],
                p[byte + 6],
                p[byte + 7],
            ]);
            *slot = (w >> (bitpos & 7)) & mask;
        }
    } else {
        for (i, slot) in out.iter_mut().take(cnt as usize).enumerate() {
            let bitpos = i * (bits as usize);
            let byte = bitpos >> 3;
            let mut arr = [0u8; 16];
            arr.copy_from_slice(&p[byte..byte + 16]);
            let w = u128::from_le_bytes(arr);
            *slot = ((w >> (bitpos & 7)) as u64) & mask;
        }
    }
}

unsafe fn offsets_in_range(
    packed: *const u8,
    bits: u32,
    n: u32,
    a: u64,
    span: u64,
    out: &mut [u64],
) {
    let total = ((n as usize) * (bits as usize)).div_ceil(8);
    let bytes = if total == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `packed` holds `total` readable bytes.
        unsafe { slice::from_raw_parts(packed, total) }
    };
    match bits {
        8 => {
            // SAFETY: delegates to `sift_cf_simd->range_w8` with valid `packed` and `out`.
            unsafe {
                (active_cf_simd().range_w8)(packed, n, a as u8, span as u8, out.as_mut_ptr())
            };
            return;
        }
        16 => {
            range_width_u16(bytes, n, a as u16, span as u16, out);
            return;
        }
        32 => {
            range_width_u32(bytes, n, a as u32, span as u32, out);
            return;
        }
        64 => {
            range_width_u64(bytes, n, a, span, out);
            return;
        }
        _ => {}
    }
    let done = if (1..=32).contains(&bits) {
        // SAFETY: delegates to `sift_cf_simd->range_hpack` with valid `packed` and `out`.
        unsafe {
            (active_cf_simd().range_hpack)(packed, bits, n, a as u32, span as u32, out.as_mut_ptr())
        }
    } else {
        0
    };
    let mut u = [0u64; BLOCK as usize];
    for (w, slot) in out
        .iter_mut()
        .enumerate()
        .take(words_of(n))
        .skip((done / 64) as usize)
    {
        let cnt = BLOCK.min(n - (w as u32) * BLOCK);
        let off = w * (bits as usize) * 8;
        unpack_block(&bytes[off..], bits, cnt, &mut u);
        let mut m = 0u64;
        for (j, &val) in u.iter().take(cnt as usize).enumerate() {
            m |= u64::from(val.wrapping_sub(a) <= span) << j;
        }
        *slot = m;
    }
}

fn hpack_tail_test(
    bytes: &[u8],
    bits: u32,
    n: u32,
    done: u32,
    live: Option<&[u64]>,
    bm: Option<(&[u64], u64)>,
    t: Option<&CfTest<'_>>,
    base: i64,
    out: &mut [u64],
) {
    let mut u = [0u64; BLOCK as usize];
    for w in (done / 64) as usize..words_of(n) {
        if let Some(lv) = live
            && lv[w] == 0
        {
            continue;
        }
        let cnt = BLOCK.min(n - (w as u32) * BLOCK);
        let off = w * (bits as usize) * 8;
        unpack_block(&bytes[off..], bits, cnt, &mut u);
        let mut m = 0u64;
        if let Some((b, lim)) = bm {
            for (j, &val) in u.iter().take(cnt as usize).enumerate() {
                m |= u64::from(bitmap_has(b, lim, val)) << j;
            }
        } else if let Some(test) = t {
            for (j, &val) in u.iter().take(cnt as usize).enumerate() {
                let v = (base as u64).wrapping_add(val) as i64;
                m |= u64::from(test.test_value(v)) << j;
            }
        }
        out[w] = m;
    }
}

/// # Safety
/// `c`, `t`, and `out` (with `ceil(c.n / 64)` writable `u64`s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_for(
    c: *const SiftCfFor,
    t: *const SiftCfTest,
    out: *mut u64,
) -> SiftCfResult {
    if c.is_null() || t.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees valid `c` and `t`.
    let (cf, test) = unsafe { (&*c, &*t) };
    let bits = u32::from(cf.bits);
    if let Some(early) = preflight_bits_n(bits, 64, cf.n) {
        return early;
    }
    let bv = bounds_verdict(test, &cf.range);
    if bv != SiftCfResult::Bits {
        return bv;
    }
    if bits == 0 {
        return if test_to_rust(test).test_value(cf.base) {
            SiftCfResult::True
        } else {
            SiftCfResult::False
        };
    }
    if out.is_null() {
        return SiftCfResult::Unsupported;
    }
    let nw = words_of(cf.n);
    // SAFETY: caller guarantees `out` and optional `cf.live` hold `nw` words.
    let (out_slice, live) = unsafe { prepare_out_and_live(out, cf.live, cf.n) };

    if is_range(test) {
        let (a, span) = match offset_window(test, cf.base, width_mask(bits)) {
            Ok(w) => w,
            Err(res) => return res,
        };
        // SAFETY: `cf.packed` holds `ceil(n * bits / 8)` readable bytes.
        unsafe { offsets_in_range(cf.packed, bits, cf.n, a, span, out_slice) };
        if test.kind == SiftCfKind::NRange {
            invert_bits(out_slice, cf.n);
        }
        return finish_live(out_slice, live, cf.n);
    }

    let total = ((cf.n as usize) * (bits as usize)).div_ceil(8);
    let bytes = if total == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `cf.packed` holds `total` readable bytes.
        unsafe { slice::from_raw_parts(cf.packed, total) }
    };
    let bm = set_bitmap(test, cf.base, width_mask(bits), &cf.range);
    let done = if let Some((ref b, lim)) = bm {
        if (1..=32).contains(&bits) {
            // SAFETY: delegates to `sift_cf_simd->bitmap_hpack` with valid slices.
            unsafe {
                (active_cf_simd().bitmap_hpack)(
                    cf.packed,
                    bits,
                    cf.n,
                    b.as_ptr(),
                    lim,
                    out_slice.as_mut_ptr(),
                )
            }
        } else {
            0
        }
    } else if (test.kind == SiftCfKind::Set || test.kind == SiftCfKind::NSet)
        && bits <= 32
        && test.nset <= 16
    {
        let mut vals = [0u32; 16];
        let nvals = collect_set_offsets(test, cf.base, bits, &mut vals);
        if nvals == 0 {
            return if test.kind == SiftCfKind::Set {
                SiftCfResult::False
            } else {
                SiftCfResult::True
            };
        }
        // SAFETY: delegates to `sift_cf_simd->set_hpack` with valid slices.
        let done = unsafe {
            (active_cf_simd().set_hpack)(
                cf.packed,
                bits,
                cf.n,
                vals.as_ptr(),
                nvals,
                out_slice.as_mut_ptr(),
            )
        };
        let mut u = [0u64; BLOCK as usize];
        for (w, slot) in out_slice
            .iter_mut()
            .enumerate()
            .take(nw)
            .skip((done / 64) as usize)
        {
            let cnt = BLOCK.min(cf.n - (w as u32) * BLOCK);
            let off = w * (bits as usize) * 8;
            unpack_block(&bytes[off..], bits, cnt, &mut u);
            let mut m = 0u64;
            for (j, &val) in u.iter().take(cnt as usize).enumerate() {
                if vals[..nvals as usize].iter().any(|&v| u64::from(v) == val) {
                    m |= 1u64 << j;
                }
            }
            *slot = m;
        }
        if test.kind == SiftCfKind::NSet {
            invert_bits(out_slice, cf.n);
        }
        return finish_live(out_slice, live, cf.n);
    } else {
        0
    };

    let rt = test_to_rust(test);
    let bm_ref = bm.as_ref().map(|(b, lim)| (b.as_slice(), *lim));
    hpack_tail_test(
        bytes,
        bits,
        cf.n,
        done,
        live,
        bm_ref,
        Some(&rt),
        cf.base,
        out_slice,
    );
    if bm.is_some() && test.kind == SiftCfKind::NSet {
        invert_bits(out_slice, cf.n);
    }
    finish_live(out_slice, live, cf.n)
}

/// # Safety
/// `c` and `out` (with `ceil(c.n / 64)` writable `u64`s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_dict(c: *const SiftCfDict, out: *mut u64) -> SiftCfResult {
    if c.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees valid `c`.
    let d = unsafe { &*c };
    let bits = u32::from(d.bits);
    // SAFETY: caller guarantees `d.match_bits` holds `ceil(d.dict_n / 64)` readable `u64`s.
    let (match_slice, k, first, last) =
        match unsafe { dict_preflight(d.dict_n, bits, d.n, d.match_bits, true) } {
            DictPreflight::Done(res) => return res,
            DictPreflight::Scan {
                match_slice,
                k,
                first,
                last,
            } => (match_slice, k, first, last),
        };
    if out.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees `out` and optional `d.live` hold `words_of(d.n)` words.
    let (out_slice, live) = unsafe { prepare_out_and_live(out, d.live, d.n) };
    if bits == 0 {
        return if (match_slice[0] & 1) != 0 {
            SiftCfResult::True
        } else {
            SiftCfResult::False
        };
    }
    if last - first + 1 == k {
        // SAFETY: `d.packed` holds `ceil(n * bits / 8)` readable bytes.
        unsafe {
            offsets_in_range(
                d.packed,
                bits,
                d.n,
                u64::from(first),
                u64::from(last - first),
                out_slice,
            )
        };
        return finish_live(out_slice, live, d.n);
    }
    let lim = u64::from(d.dict_n - 1);
    let done = if (1..=32).contains(&bits) {
        // SAFETY: delegates to `sift_cf_simd->bitmap_hpack` with valid slices.
        unsafe {
            (active_cf_simd().bitmap_hpack)(
                d.packed,
                bits,
                d.n,
                d.match_bits,
                lim,
                out_slice.as_mut_ptr(),
            )
        }
    } else {
        0
    };
    let total = ((d.n as usize) * (bits as usize)).div_ceil(8);
    let bytes = if total == 0 {
        &[][..]
    } else {
        // SAFETY: caller guarantees `d.packed` holds `total` readable bytes.
        unsafe { slice::from_raw_parts(d.packed, total) }
    };
    hpack_tail_test(
        bytes,
        bits,
        d.n,
        done,
        live,
        Some((match_slice, lim)),
        None,
        0,
        out_slice,
    );
    finish_live(out_slice, live, d.n)
}

/// # Safety
/// `bits` holds `ceil(n / 8)` readable bytes; `out` holds `ceil(n / 64)` writable `u64`s.
pub unsafe fn sift_cf_bool(
    bits: *const u8,
    n: u32,
    pass0: bool,
    pass1: bool,
    out: *mut u64,
) -> SiftCfResult {
    if n == 0 || (!pass0 && !pass1) {
        return SiftCfResult::False;
    }
    if pass0 && pass1 {
        return SiftCfResult::True;
    }
    if bits.is_null() || out.is_null() {
        return SiftCfResult::Unsupported;
    }
    let nbytes = (n as usize).div_ceil(8);
    let nw = words_of(n);
    // SAFETY: caller guarantees `bits` has `nbytes` bytes and `out` has `nw` u64s.
    let (b, o) = unsafe {
        (
            slice::from_raw_parts(bits, nbytes),
            slice::from_raw_parts_mut(out, nw),
        )
    };
    SiftCfResult::from(cf_bool(b, n as usize, pass0, pass1, o))
}
