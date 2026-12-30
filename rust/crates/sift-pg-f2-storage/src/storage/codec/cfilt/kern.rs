use crate::f2::storage::codec::cfilt::types::{
    BLOCK, active_cf_simd, bitmap_has, bounds_verdict, collect_set_offsets, finish_live,
    invert_bits, is_range, match_summary, offset_window, preflight_bits_n, prepare_out_and_live,
    set_bitmap, test_to_rust, width_mask, words_of,
};
pub use crate::f2::storage::codec::cfilt::types::{
    SiftCfBounds, SiftCfDict, SiftCfFor, SiftCfKind, SiftCfResult, SiftCfSimdOps, SiftCfTest,
};
use sift_granule::cfilt::{CfKind, CfTest, cf_bool};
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
fn range_width_bytes<const W: usize>(
    packed: &[u8],
    n: u32,
    out: &mut [u64],
    mut pred: impl FnMut([u8; W]) -> bool,
) {
    range_width_scan(n, out, |idx| {
        let o = idx * W;
        let Ok(arr) = <[u8; W]>::try_from(&packed[o..o + W]) else {
            return false;
        };
        pred(arr)
    });
}
#[inline]
pub(crate) fn range_width_u16(packed: &[u8], n: u32, a: u16, span: u16, out: &mut [u64]) {
    range_width_bytes::<2>(packed, n, out, |b| {
        u16::from_le_bytes(b).wrapping_sub(a) <= span
    });
}
#[inline]
pub(crate) fn range_width_u32(packed: &[u8], n: u32, a: u32, span: u32, out: &mut [u64]) {
    range_width_bytes::<4>(packed, n, out, |b| {
        u32::from_le_bytes(b).wrapping_sub(a) <= span
    });
}
#[inline]
pub(crate) fn range_width_u64(packed: &[u8], n: u32, a: u64, span: u64, out: &mut [u64]) {
    range_width_bytes::<8>(packed, n, out, |b| {
        u64::from_le_bytes(b).wrapping_sub(a) <= span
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
            let Ok(arr) = <[u8; 8]>::try_from(&p[byte..byte + 8]) else {
                continue;
            };
            *slot = (u64::from_le_bytes(arr) >> (bitpos & 7)) & mask;
        }
    } else {
        for (i, slot) in out.iter_mut().take(cnt as usize).enumerate() {
            let bitpos = i * (bits as usize);
            let byte = bitpos >> 3;
            let Ok(arr) = <[u8; 16]>::try_from(&p[byte..byte + 16]) else {
                continue;
            };
            *slot = ((u128::from_le_bytes(arr) >> (bitpos & 7)) as u64) & mask;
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
    unsafe {
        let total = ((n as usize) * (bits as usize)).div_ceil(8);
        let bytes = if total == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(packed, total)
        };
        match bits {
            8 => {
                (active_cf_simd().range_w8)(packed, n, a as u8, span as u8, out.as_mut_ptr());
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
            (active_cf_simd().range_hpack)(packed, bits, n, a as u32, span as u32, out.as_mut_ptr())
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
pub(super) fn preflight_cf_header<'a, T>(
    c: Option<&'a T>,
    t: Option<&'a SiftCfTest>,
    max_bits: u32,
    meta: impl FnOnce(&T) -> (u8, u32),
) -> Result<(&'a T, &'a SiftCfTest, u32), SiftCfResult> {
    let (Some(cf), Some(test)) = (c, t) else {
        return Err(SiftCfResult::Unsupported);
    };
    let (raw_bits, n) = meta(cf);
    let bits = u32::from(raw_bits);
    if let Some(early) = preflight_bits_n(bits, max_bits, n) {
        return Err(early);
    }
    Ok((cf, test, bits))
}
pub unsafe extern "C" fn sift_cf_for(
    c: *const SiftCfFor,
    t: *const SiftCfTest,
    out: *mut u64,
) -> SiftCfResult {
    unsafe {
        let (cf, test, bits) =
            match preflight_cf_header(c.as_ref(), t.as_ref(), 64, |v| (v.bits, v.n)) {
                Ok(v) => v,
                Err(r) => return r,
            };
        let test = &test_to_rust(test);
        let bv = bounds_verdict(test, &cf.range);
        if bv != SiftCfResult::Bits {
            return bv;
        }
        if bits == 0 {
            return if test.test_value(cf.base) {
                SiftCfResult::True
            } else {
                SiftCfResult::False
            };
        }
        if out.is_null() {
            return SiftCfResult::Unsupported;
        }
        let nw = words_of(cf.n);
        let (out_slice, live) = prepare_out_and_live(out, cf.live, cf.n);
        if is_range(test) {
            let (a, span) = match offset_window(test, cf.base, width_mask(bits)) {
                Ok(w) => w,
                Err(res) => return res,
            };
            offsets_in_range(cf.packed, bits, cf.n, a, span, out_slice);
            if test.kind == CfKind::NotRange {
                invert_bits(out_slice, cf.n);
            }
            return finish_live(out_slice, live, cf.n);
        }
        let total = ((cf.n as usize) * (bits as usize)).div_ceil(8);
        let bytes = if total == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(cf.packed, total)
        };
        let bm = set_bitmap(test, cf.base, width_mask(bits), &cf.range);
        let done = if let Some((ref b, lim)) = bm {
            if (1..=32).contains(&bits) {
                (active_cf_simd().bitmap_hpack)(
                    cf.packed,
                    bits,
                    cf.n,
                    b.as_ptr(),
                    lim,
                    out_slice.as_mut_ptr(),
                )
            } else {
                0
            }
        } else if (test.kind == CfKind::Set || test.kind == CfKind::NotSet)
            && bits <= 32
            && test.set.len() <= 16
        {
            let mut vals = [0u32; 16];
            let nvals = collect_set_offsets(test, cf.base, bits, &mut vals);
            if nvals == 0 {
                return if test.kind == CfKind::Set {
                    SiftCfResult::False
                } else {
                    SiftCfResult::True
                };
            }
            let done = (active_cf_simd().set_hpack)(
                cf.packed,
                bits,
                cf.n,
                vals.as_ptr(),
                nvals,
                out_slice.as_mut_ptr(),
            );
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
            if test.kind == CfKind::NotSet {
                invert_bits(out_slice, cf.n);
            }
            return finish_live(out_slice, live, cf.n);
        } else {
            0
        };
        let bm_ref = bm.as_ref().map(|(b, lim)| (b.as_slice(), *lim));
        hpack_tail_test(
            bytes,
            bits,
            cf.n,
            done,
            live,
            bm_ref,
            Some(test),
            cf.base,
            out_slice,
        );
        if bm.is_some() && test.kind == CfKind::NotSet {
            invert_bits(out_slice, cf.n);
        }
        finish_live(out_slice, live, cf.n)
    }
}
pub unsafe extern "C" fn sift_cf_dict(c: *const SiftCfDict, out: *mut u64) -> SiftCfResult {
    unsafe {
        if c.is_null() {
            return SiftCfResult::Unsupported;
        }
        let d = &*c;
        let bits = u32::from(d.bits);
        if bits > 32 || (d.dict_n == 0 && d.n > 0) || u64::from(d.dict_n) > (1u64 << bits) {
            return SiftCfResult::Unsupported;
        }
        if d.n == 0 {
            return SiftCfResult::False;
        }
        if d.match_bits.is_null() {
            return SiftCfResult::Unsupported;
        }
        let match_slice = crate::guard::opt_slice(d.match_bits, words_of(d.dict_n));
        let (k, first, last) = match_summary(match_slice, d.dict_n);
        if k == 0 {
            return SiftCfResult::False;
        }
        if k == d.dict_n && u64::from(d.dict_n) == (1u64 << bits) {
            return SiftCfResult::True;
        }
        if out.is_null() {
            return SiftCfResult::Unsupported;
        }
        let (out_slice, live) = prepare_out_and_live(out, d.live, d.n);
        if bits == 0 {
            return if (match_slice[0] & 1) != 0 {
                SiftCfResult::True
            } else {
                SiftCfResult::False
            };
        }
        if last - first + 1 == k {
            offsets_in_range(
                d.packed,
                bits,
                d.n,
                u64::from(first),
                u64::from(last - first),
                out_slice,
            );
            return finish_live(out_slice, live, d.n);
        }
        let lim = u64::from(d.dict_n - 1);
        let done = if (1..=32).contains(&bits) {
            (active_cf_simd().bitmap_hpack)(
                d.packed,
                bits,
                d.n,
                d.match_bits,
                lim,
                out_slice.as_mut_ptr(),
            )
        } else {
            0
        };
        let total = ((d.n as usize) * (bits as usize)).div_ceil(8);
        let bytes = if total == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(d.packed, total)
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
}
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
    let (b, o) = unsafe {
        (
            sift_pg_base::guard::opt_slice(bits, nbytes),
            sift_pg_base::guard::opt_slice_mut(out, nw),
        )
    };
    SiftCfResult::from(cf_bool(b, n as usize, pass0, pass1, o))
}
