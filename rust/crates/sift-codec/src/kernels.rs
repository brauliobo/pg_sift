//! Safe columnar bitpacking, prefix-sum, range-filter, ALP, ALP-RD, and BSS
//! kernels mirroring `src/col/codec/kern.c` and `src/col/codec/codec.h`.
//!
//! All 32-lane loops operate on fixed-size `[u32; 32]` / `chunks_exact(32)`
//! slices for bounds-check elimination and LLVM auto-vectorization with zero
//! `unsafe` code. All float arithmetic uses strict IEEE-754 operations (no
//! `mul_add`).

use crate::{P10_F4, P10_F8, f8_key};

/// Number of 32-value rows needed for `n` values (`SIFT_CC_ROWS`).
#[inline]
pub const fn rows_for(n: u32) -> u32 {
    n.div_ceil(32)
}

/// Number of 64-bit words needed for `n` bits (`SIFT_CC_BIT_WORDS`).
#[inline]
pub const fn bit_words(n: u32) -> usize {
    (n as usize).div_ceil(64)
}

/// Minimum bit-width needed to represent `x` (`sift_cc_bits_of`).
#[inline]
pub const fn bits_of(x: u64) -> u32 {
    if x == 0 { 0 } else { 64 - x.leading_zeros() }
}

/// Minimum byte-width (1..=8) needed to represent `range`.
#[inline]
pub const fn bytes_for(range: u64) -> u32 {
    let b = bits_of(range).div_ceil(8);
    if b == 0 { 1 } else { b }
}

/// Number of `u32` words for `n` values bit-packed at width `w` in the vertical
/// 32x32 layout (`sift_cc_words`).
#[inline]
pub const fn cc_words(n: u32, w: u32) -> usize {
    let rows = (n as u64).div_ceil(32);
    let full = (rows / 32) * 32 * (w as u64);
    let rem = rows % 32;
    let tail = if rem != 0 {
        32 * (rem * (w as u64)).div_ceil(32)
    } else {
        0
    };
    (full + tail) as usize
}

/// Stride in `u32` words for a block of `r` rows (`1..=32`) at bit-width `w`.
#[inline]
pub const fn pack_stride(r: u32, w: u32) -> usize {
    if r == 32 {
        32 * (w as usize)
    } else {
        32 * (((r as usize) * (w as usize)).div_ceil(32))
    }
}

/// Clears padding bits past bit `n` in `bits`.
#[inline]
pub fn clear_tail(bits: &mut [u64], n: u32) {
    let rem = n % 64;
    if rem != 0 {
        let idx = (n / 64) as usize;
        if idx < bits.len() {
            bits[idx] &= (1u64 << rem) - 1;
        }
    }
}

/// Sets bits `[0, n)` to 1 and clears any tail bits in the last word.
#[inline]
pub fn set_ones(bits: &mut [u64], n: u32) {
    let nw = bit_words(n);
    for w in bits.iter_mut().take(nw) {
        *w = u64::MAX;
    }
    clear_tail(bits, n);
}

/// Zeroes all `bit_words(n)` words in `bits`.
#[inline]
pub fn set_zeros(bits: &mut [u64], n: u32) {
    let nw = bit_words(n);
    for w in bits.iter_mut().take(nw) {
        *w = 0;
    }
}

/// Sets bits `[from, to)` in `bits`.
pub fn set_range(bits: &mut [u64], mut from: u32, to: u32) {
    while from < to {
        let w = (from / 64) as usize;
        let lo = from % 64;
        let cnt = (to - from).min(64 - lo);
        let m = if cnt == 64 {
            u64::MAX
        } else {
            ((1u64 << cnt) - 1) << lo
        };
        bits[w] |= m;
        from += cnt;
    }
}

/// Counts set bits in `[from, to)`.
pub fn count_range(bits: &[u64], mut from: u32, to: u32) -> u64 {
    let mut c = 0u64;
    while from < to {
        let w = (from / 64) as usize;
        let lo = from % 64;
        let cnt = (to - from).min(64 - lo);
        let m = if cnt == 64 {
            u64::MAX
        } else {
            ((1u64 << cnt) - 1) << lo
        };
        c += u64::from((bits[w] & m).count_ones());
        from += cnt;
    }
    c
}

/// Vertical 32-lane bit-packer (`pack32_scalar`).
///
/// Packs `rows * 32` values from `src` (each `< 2^w`) into zeroed `dst` at
/// bit-width `w` (`0..=32`).
pub fn pack32(src: &[u32], w: u32, rows: u32, dst: &mut [u32]) {
    if w == 0 || rows == 0 {
        return;
    }
    debug_assert!(w <= 32);
    let mut rem_rows = rows;
    let mut src_off = 0usize;
    let mut dst_off = 0usize;

    while rem_rows > 0 {
        let r_cnt = rem_rows.min(32);
        let stride = pack_stride(r_cnt, w);
        let dst_blk = &mut dst[dst_off..dst_off + stride];
        let src_blk = &src[src_off..src_off + (r_cnt as usize) * 32];

        for (r, v_row) in src_blk.as_chunks::<32>().0.iter().enumerate() {
            let bp = (r as u32) * w;
            let word_idx = (bp >> 5) as usize;
            let s = bp & 31;
            let o0_off = word_idx * 32;
            let spill = s + w > 32;

            if spill {
                let hi_shift = 32 - s;
                let (o0, o1) = dst_blk[o0_off..o0_off + 64].split_at_mut(32);
                let o0 = &mut o0.as_chunks_mut::<32>().0[0];
                let o1 = &mut o1.as_chunks_mut::<32>().0[0];
                for l in 0..32 {
                    let x = v_row[l];
                    o0[l] |= x << s;
                    o1[l] |= x >> hi_shift;
                }
            } else {
                let o0 = &mut dst_blk[o0_off..o0_off + 32].as_chunks_mut::<32>().0[0];
                for l in 0..32 {
                    o0[l] |= v_row[l] << s;
                }
            }
        }

        src_off += (r_cnt as usize) * 32;
        dst_off += stride;
        rem_rows -= r_cnt;
    }
}

#[inline]
fn load_u32_32(src: &[u8]) -> [u32; 32] {
    let mut out = [0u32; 32];
    for (slot, chunk) in out.iter_mut().zip(src[..128].chunks_exact(4)) {
        *slot = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    out
}

#[inline]
fn extract_32_row(w0: &[u32; 32], w1: Option<&[u32; 32]>, s: u32, mask: u32, out: &mut [u32; 32]) {
    if let Some(hi) = w1 {
        let hi_shift = 32 - s;
        for l in 0..32 {
            out[l] = ((w0[l] >> s) | (hi[l] << hi_shift)) & mask;
        }
    } else {
        for l in 0..32 {
            out[l] = (w0[l] >> s) & mask;
        }
    }
}

#[inline]
fn for_each_byte_row(
    src_bytes: &[u8],
    w: u32,
    rows: u32,
    mut on_row: impl FnMut(usize, &[u32; 32]),
) {
    debug_assert!((1..=32).contains(&w));
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let mut row = 0u32;
    let mut byte_off = 0usize;
    let mut vals = [0u32; 32];
    while row < rows {
        let r_cnt = (rows - row).min(32);
        let stride = pack_stride(r_cnt, w);
        let blk_bytes = &src_bytes[byte_off..byte_off + stride * 4];
        let mut cached_idx = 0usize;
        let mut w0 = load_u32_32(&blk_bytes[..128]);
        for r in 0..r_cnt {
            let bp = r * w;
            let word_idx = (bp >> 5) as usize;
            let s = bp & 31;
            if word_idx != cached_idx {
                w0 = load_u32_32(&blk_bytes[word_idx * 128..]);
                cached_idx = word_idx;
            }
            if s + w > 32 {
                let w1 = load_u32_32(&blk_bytes[(word_idx + 1) * 128..]);
                extract_32_row(&w0, Some(&w1), s, mask, &mut vals);
                w0 = w1;
                cached_idx = word_idx + 1;
            } else {
                extract_32_row(&w0, None, s, mask, &mut vals);
            }
            on_row((row + r) as usize, &vals);
        }
        byte_off += stride * 4;
        row += r_cnt;
    }
}

/// Vertical 32-lane bit-unpacker from little-endian byte stream (`unpack32_scalar`).
///
/// Writes `rows * 32` values into `dst`: `dst[i] = base.wrapping_add(val[i])`.
pub fn unpack32_bytes(src_bytes: &[u8], w: u32, rows: u32, base: u32, dst: &mut [u32]) {
    unpack32_bytes_u32(src_bytes, w, base, &mut dst[..(rows as usize) * 32]);
}

/// Zero-allocation vertical 32-lane bit-unpacker directly into `dst[..n]` (`u32`).
pub fn unpack32_bytes_u32(src_bytes: &[u8], w: u32, base: u32, dst: &mut [u32]) {
    let n = dst.len();
    if n == 0 {
        return;
    }
    if w == 0 {
        dst.fill(base);
        return;
    }
    for_each_byte_row(src_bytes, w, rows_for(n as u32), |r, vals| {
        let off = r * 32;
        let end = (off + 32).min(n);
        for (d, &v) in dst[off..end].iter_mut().zip(vals.iter()) {
            *d = base.wrapping_add(v);
        }
    });
}

/// Zero-allocation vertical 32-lane bit-unpacker directly into `dst[..n]` (`i64`).
pub fn unpack32_bytes_i64(src_bytes: &[u8], w: u32, base: i64, dst: &mut [i64]) {
    let n = dst.len();
    if n == 0 {
        return;
    }
    if w == 0 {
        dst.fill(base);
        return;
    }
    let base_u = base as u64;
    for_each_byte_row(src_bytes, w, rows_for(n as u32), |r, vals| {
        let off = r * 32;
        let end = (off + 32).min(n);
        for (d, &v) in dst[off..end].iter_mut().zip(vals.iter()) {
            *d = base_u.wrapping_add(u64::from(v)) as i64;
        }
    });
}

/// Zero-allocation fused vertical bit-unpack + 32-bit prefix sum directly into `dst[..n]`.
pub fn unpack32_bytes_delta_u32(src_bytes: &[u8], w: u32, first: u32, add: u32, dst: &mut [u32]) {
    let n = dst.len();
    let Some((head, tail)) = dst.split_first_mut() else {
        return;
    };
    let mut run = first;
    *head = first;
    if w == 0 {
        for d in tail.iter_mut() {
            run = run.wrapping_add(add);
            *d = run;
        }
        return;
    }
    for_each_byte_row(src_bytes, w, rows_for(n as u32), |r, vals| {
        let off = r * 32;
        let skip = usize::from(r == 0);
        let end = (off + 32).min(n);
        for (d, &v) in dst[off + skip..end].iter_mut().zip(vals[skip..].iter()) {
            run = run.wrapping_add(v).wrapping_add(add);
            *d = run;
        }
    });
}

/// Zero-allocation fused vertical bit-unpack + 64-bit prefix sum directly into `dst[..n]`.
pub fn unpack32_bytes_delta_i64(src_bytes: &[u8], w: u32, first: i64, add: i64, dst: &mut [i64]) {
    let n = dst.len();
    let Some((head, tail)) = dst.split_first_mut() else {
        return;
    };
    let mut run = first as u64;
    let add_u = add as u64;
    *head = first;
    if w == 0 {
        for d in tail.iter_mut() {
            run = run.wrapping_add(add_u);
            *d = run as i64;
        }
        return;
    }
    for_each_byte_row(src_bytes, w, rows_for(n as u32), |r, vals| {
        let off = r * 32;
        let skip = usize::from(r == 0);
        let end = (off + 32).min(n);
        for (d, &v) in dst[off + skip..end].iter_mut().zip(vals[skip..].iter()) {
            run = run.wrapping_add(u64::from(v)).wrapping_add(add_u);
            *d = run as i64;
        }
    });
}

/// Zero-allocation fused vertical bit-unpack + 64-bit prefix sum + signed range filter.
#[allow(clippy::too_many_arguments)]
pub fn unpack_delta_range_i64(
    src_bytes: &[u8],
    w: u32,
    cnt: u32,
    first: i64,
    add: i64,
    lo: i64,
    hi: i64,
    bits: &mut [u64],
) {
    let nw = bit_words(cnt);
    bits[..nw].fill(0);
    if cnt == 0 {
        return;
    }
    let mut run = first as u64;
    let add_u = add as u64;
    let lo_u = lo as u64;
    let span = (hi as u64).wrapping_sub(lo_u);
    let n = cnt as usize;
    if w == 0 {
        for (w_idx, out) in bits[..nw].iter_mut().enumerate() {
            let start = w_idx * 64;
            let take = (n - start).min(64);
            let mut m = 0u64;
            for bit in 0..take {
                if start + bit != 0 {
                    run = run.wrapping_add(add_u);
                }
                if run.wrapping_sub(lo_u) <= span {
                    m |= 1u64 << bit;
                }
            }
            *out = m;
        }
        return;
    }
    for_each_byte_row(src_bytes, w, rows_for(cnt), |r, vals| {
        let take = (n - r * 32).min(32);
        let skip = usize::from(r == 0);
        let mut m = u32::from(r == 0 && run.wrapping_sub(lo_u) <= span);
        for (l, &v) in vals[skip..take].iter().enumerate() {
            run = run.wrapping_add(u64::from(v)).wrapping_add(add_u);
            if run.wrapping_sub(lo_u) <= span {
                m |= 1u32 << (l + skip);
            }
        }
        bits[r >> 1] |= u64::from(m) << ((r & 1) * 32);
    });
}

/// Vertical 32-lane bit-unpacker from `&[u32]` (for direct kernel testing).
pub fn unpack32(src: &[u32], w: u32, rows: u32, base: u32, dst: &mut [u32]) {
    if rows == 0 {
        return;
    }
    let total_vals = (rows as usize) * 32;
    if w == 0 {
        dst[..total_vals].fill(base);
        return;
    }
    debug_assert!(w <= 32);
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let mut rem_rows = rows;
    let mut src_off = 0usize;
    let mut dst_off = 0usize;
    let mut vals = [0u32; 32];

    while rem_rows > 0 {
        let r_cnt = rem_rows.min(32);
        let stride = pack_stride(r_cnt, w);
        let src_blk = &src[src_off..src_off + stride];
        let dst_blk = &mut dst[dst_off..dst_off + (r_cnt as usize) * 32];

        for (r, d_row) in dst_blk.chunks_exact_mut(32).enumerate() {
            let bp = (r as u32) * w;
            let a0_off = ((bp >> 5) as usize) * 32;
            let s = bp & 31;
            let a0: &[u32; 32] = src_blk[a0_off..a0_off + 32]
                .try_into()
                .unwrap_or(&[0u32; 32]);
            let a1: Option<&[u32; 32]> = (s + w > 32)
                .then(|| src_blk[a0_off + 32..a0_off + 64].try_into().ok())
                .flatten();
            extract_32_row(a0, a1, s, mask, &mut vals);
            for (d, &v) in d_row.iter_mut().zip(vals.iter()) {
                *d = base.wrapping_add(v);
            }
        }

        src_off += stride;
        dst_off += (r_cnt as usize) * 32;
        rem_rows -= r_cnt;
    }
}

/// Fused vertical bit-unpack + range filter (`unpack_range32_scalar`).
///
/// Sets bit `i` in `bits` iff `val[i].wrapping_sub(lo) <= span` for `i < rows * 32`.
/// Writes `ceil(rows / 2)` words to `bits`.
pub fn unpack_range32_bytes(
    src_bytes: &[u8],
    w: u32,
    rows: u32,
    lo: u32,
    span: u32,
    bits: &mut [u64],
) {
    let nwords = (rows as usize).div_ceil(2);
    for slot in bits.iter_mut().take(nwords) {
        *slot = 0;
    }
    if rows == 0 {
        return;
    }
    if w == 0 {
        if 0u32.wrapping_sub(lo) <= span {
            for r in 0..rows as usize {
                bits[r >> 1] |= u64::from(u32::MAX) << ((r & 1) * 32);
            }
        }
        return;
    }
    for_each_byte_row(src_bytes, w, rows, |r, vals| {
        let mut m = 0u32;
        for (l, &x) in vals.iter().enumerate() {
            if x.wrapping_sub(lo) <= span {
                m |= 1u32 << l;
            }
        }
        bits[r >> 1] |= u64::from(m) << ((r & 1) * 32);
    });
}

/// Reads a single element at index `i` from a vertical bit-packed byte stream.
#[inline]
pub fn forbit_at(words: &[u8], w: u32, i: u32) -> u32 {
    if w == 0 {
        return 0;
    }
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let blk = (i / 1024) as usize;
    let j = i % 1024;
    let bp = (j / 32) * w;
    let sh = bp & 31;
    let word_off = blk * 32 * (w as usize) + ((bp >> 5) as usize) * 32 + (j % 32) as usize;
    let b0 = word_off * 4;
    let mut x = u32::from_le_bytes([words[b0], words[b0 + 1], words[b0 + 2], words[b0 + 3]]) >> sh;
    if sh + w > 32 {
        let b1 = (word_off + 32) * 4;
        let hi = u32::from_le_bytes([words[b1], words[b1 + 1], words[b1 + 2], words[b1 + 3]]);
        x |= hi << (32 - sh);
    }
    x & mask
}

/// Decodes contiguous range `[start, start + dst.len())` from a vertical bit-packed
/// stream with base offset (`forbit_fill` in `get.c`).
pub fn forbit_range_i64(words: &[u8], w: u32, base: i64, start: u32, dst: &mut [i64]) {
    if w == 0 {
        dst.fill(base);
        return;
    }
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    let len = dst.len() as u32;
    let mut i = 0u32;
    let base_u = base as u64;
    while i < len {
        let idx = start + i;
        let blk = (idx / 1024) as usize;
        let j = idx % 1024;
        let lane = (j % 32) as usize;
        let bp = (j / 32) * w;
        let sh = bp & 31;
        let spill = sh + w > 32;
        let take = (32 - lane).min((len - i) as usize);
        let group_word = blk * 32 * (w as usize) + ((bp >> 5) as usize) * 32;
        let dst_slice = &mut dst[i as usize..i as usize + take];
        let lo_off = (group_word + lane) * 4;
        let lo_bytes = &words[lo_off..lo_off + take * 4];

        if spill {
            let hi_shift = 32 - sh;
            let hi_off = (group_word + 32 + lane) * 4;
            let hi_bytes = &words[hi_off..hi_off + take * 4];
            for ((d, lc), hc) in dst_slice
                .iter_mut()
                .zip(lo_bytes.chunks_exact(4))
                .zip(hi_bytes.chunks_exact(4))
            {
                let lo = u32::from_le_bytes([lc[0], lc[1], lc[2], lc[3]]);
                let hi = u32::from_le_bytes([hc[0], hc[1], hc[2], hc[3]]);
                let val = ((lo >> sh) | (hi << hi_shift)) & mask;
                *d = base_u.wrapping_add(u64::from(val)) as i64;
            }
        } else {
            for (d, lc) in dst_slice.iter_mut().zip(lo_bytes.chunks_exact(4)) {
                let lo = u32::from_le_bytes([lc[0], lc[1], lc[2], lc[3]]);
                let val = (lo >> sh) & mask;
                *d = base_u.wrapping_add(u64::from(val)) as i64;
            }
        }
        i += take as u32;
    }
}

/// Statistics for node selection (`CcStats`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CcStats {
    pub min: i64,
    pub max: i64,
    pub range: u64,
    pub dmin: i64,
    pub dmax: i64,
    pub drange: u64,
    pub nruns: u32,
    pub same: bool,
}

/// Computes signed min/max, wrapping delta min/max, and run count (`i64_stats_delta_scalar`).
pub fn i64_stats_delta(v: &[i64]) -> CcStats {
    let n = v.len();
    if n <= 1 {
        let val = v.first().copied().unwrap_or(0);
        return CcStats {
            min: val,
            max: val,
            range: 0,
            dmin: 0,
            dmax: 0,
            drange: 0,
            nruns: n as u32,
            same: n == 1,
        };
    }
    let (mut lo0, mut hi0, mut lo1, mut hi1) = (v[0], v[0], v[0], v[0]);
    let (mut dlo0, mut dhi0, mut dlo1, mut dhi1) = (i64::MAX, i64::MIN, i64::MAX, i64::MIN);
    let (mut runs, mut prev) = (1u32, v[0]);
    let (chunks, rem) = v[1..].as_chunks::<4>();
    for &[c0, c1, c2, c3] in chunks {
        let d0 = (c0 as u64).wrapping_sub(prev as u64) as i64;
        let d1 = (c1 as u64).wrapping_sub(c0 as u64) as i64;
        let d2 = (c2 as u64).wrapping_sub(c1 as u64) as i64;
        let d3 = (c3 as u64).wrapping_sub(c2 as u64) as i64;
        lo0 = lo0.min(c0).min(c2);
        lo1 = lo1.min(c1).min(c3);
        hi0 = hi0.max(c0).max(c2);
        hi1 = hi1.max(c1).max(c3);
        dlo0 = dlo0.min(d0).min(d2);
        dlo1 = dlo1.min(d1).min(d3);
        dhi0 = dhi0.max(d0).max(d2);
        dhi1 = dhi1.max(d1).max(d3);
        runs += u32::from(d0 != 0) + u32::from(d1 != 0) + u32::from(d2 != 0) + u32::from(d3 != 0);
        prev = c3;
    }
    let (mut lo, mut hi, mut dlo, mut dhi) =
        (lo0.min(lo1), hi0.max(hi1), dlo0.min(dlo1), dhi0.max(dhi1));
    for &cur in rem {
        let d = (cur as u64).wrapping_sub(prev as u64) as i64;
        lo = lo.min(cur);
        hi = hi.max(cur);
        dlo = dlo.min(d);
        dhi = dhi.max(d);
        runs += u32::from(d != 0);
        prev = cur;
    }

    CcStats {
        min: lo,
        max: hi,
        range: (hi as u64).wrapping_sub(lo as u64),
        dmin: dlo,
        dmax: dhi,
        drange: (dhi as u64).wrapping_sub(dlo as u64),
        nruns: runs,
        same: runs == 1,
    }
}

#[inline]
pub fn sub_base_u32(v: &[i64], base: i64, dst: &mut [u32]) {
    let b = base as u64;
    for (&x, d) in v.iter().zip(dst.iter_mut()) {
        *d = (x as u64).wrapping_sub(b) as u32;
    }
}

#[inline]
pub fn delta_u32(v: &[i64], dmin: i64, dst: &mut [u32]) {
    let Some((&first, v_tail)) = v.split_first() else {
        return;
    };
    let Some((d_head, d_tail)) = dst.split_first_mut() else {
        return;
    };
    *d_head = 0;
    let dm = dmin as u64;
    let mut prev = first as u64;
    for (&cur, d) in v_tail.iter().zip(d_tail.iter_mut()) {
        let cur_u = cur as u64;
        *d = cur_u.wrapping_sub(prev).wrapping_sub(dm) as u32;
        prev = cur_u;
    }
}

#[inline]
pub fn prefix32(a: &[u32], dst: &mut [u32], first: u32, add: u32) {
    let Some((head, tail)) = dst.split_first_mut() else {
        return;
    };
    let mut run = first;
    *head = run;
    for (d, &x) in tail.iter_mut().zip(a[1..].iter()) {
        run = run.wrapping_add(x).wrapping_add(add);
        *d = run;
    }
}

#[inline]
pub fn prefix64(a: &[u32], dst: &mut [i64], first: i64, add: i64) {
    let Some((head, tail)) = dst.split_first_mut() else {
        return;
    };
    let mut run = first as u64;
    let add_u = add as u64;
    *head = first;
    for (d, &x) in tail.iter_mut().zip(a[1..].iter()) {
        run = run.wrapping_add(u64::from(x)).wrapping_add(add_u);
        *d = run as i64;
    }
}

#[inline]
pub fn max32(a: &[u32]) -> u32 {
    let mut m = 0u32;
    for &x in a {
        if x > m {
            m = x;
        }
    }
    m
}

#[inline]
pub fn scale32(a: &mut [u32], base: u32, mul: u32) {
    for x in a.iter_mut() {
        *x = base.wrapping_add(mul.wrapping_mul(*x));
    }
}

#[inline]
pub fn scale64(a: &mut [i64], base: i64, mul: i64) {
    let b = base as u64;
    let m = mul as u64;
    for x in a.iter_mut() {
        *x = b.wrapping_add(m.wrapping_mul(*x as u64)) as i64;
    }
}

#[inline]
pub fn rle_expand32(vals: &[u32], lens: &[u32], dst: &mut [u32]) {
    let mut pos = 0usize;
    for (&v, &l) in vals.iter().zip(lens.iter()) {
        let len = l as usize;
        dst[pos..pos + len].fill(v);
        pos += len;
    }
}

/// Converts ALP F8 unsigned digit offsets to order-preserving float keys.
pub fn alp_keys_f8(dst: &mut [i64], u: &[u32], dbase: i64, e: usize) {
    let div = P10_F8[e];
    let db = dbase as u64;
    for (d, &off) in dst.iter_mut().zip(u.iter()) {
        let digit = db.wrapping_add(u64::from(off)) as i64;
        *d = f8_key((digit as f64) / div);
    }
}

/// Converts ALP F4 unsigned digit offsets to order-preserving float keys.
pub fn alp_keys_f4(dst: &mut [i64], u: &[u32], dbase: i64, e: usize) {
    let div = P10_F4[e];
    let db = dbase as u64;
    for (d, &off) in dst.iter_mut().zip(u.iter()) {
        let digit = (db.wrapping_add(u64::from(off)) as u32) as i32;
        *d = f8_key(f64::from((digit as f32) / div));
    }
}

/// Converts ALP F8 unsigned digit offsets directly to `f64` values when all
/// decoded digits (`dbase + off`) fit in `i32` (enables SSE2 `cvtdq2pd`).
pub fn alp_f8_i32(dst: &mut [f64], u: &[u32], dbase: i64, e: usize) {
    let db = dbase as i32;
    if e == 0 {
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = f64::from(db.wrapping_add(off as i32));
        }
    } else {
        let div = P10_F8[e];
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = f64::from(db.wrapping_add(off as i32)) / div;
        }
    }
}

/// Converts ALP F8 unsigned digit offsets directly to `f64` values.
pub fn alp_f8(dst: &mut [f64], u: &[u32], dbase: i64, e: usize) {
    let db = dbase as u64;
    if e == 0 {
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = (db.wrapping_add(u64::from(off)) as i64) as f64;
        }
    } else {
        let div = P10_F8[e];
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = ((db.wrapping_add(u64::from(off)) as i64) as f64) / div;
        }
    }
}

/// Converts ALP F4 unsigned digit offsets directly to promoted `f64` values.
pub fn alp_f4(dst: &mut [f64], u: &[u32], dbase: i64, e: usize) {
    let db = dbase as u64;
    if e == 0 {
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = f64::from((db.wrapping_add(u64::from(off)) as u32) as i32 as f32);
        }
    } else {
        let div = P10_F4[e];
        for (d, &off) in dst.iter_mut().zip(u.iter()) {
            *d = f64::from(((db.wrapping_add(u64::from(off)) as u32) as i32 as f32) / div);
        }
    }
}

/// Converts order-preserving float keys back to `f64` values (`sift_cc_f8_from_keys_scalar`).
pub fn f8_from_keys(keys: &[i64], dst: &mut [f64]) {
    for (&k, d) in keys.iter().zip(dst.iter_mut()) {
        let mask = (k >> 63) as u64 >> 1;
        *d = f64::from_bits((k as u64) ^ mask);
    }
}

/// Unsigned range check on byte-aligned `u8` stream (`sift_cc_range_u8_scalar`).
pub fn range_u8(src: &[u8], n: u32, lo: u64, span: u64, bits: &mut [u64]) {
    let l = lo as u8;
    let s = span as u8;
    let nw = bit_words(n);
    for (w, out) in bits.iter_mut().take(nw).enumerate() {
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        let mut m = 0u64;
        for (bit, &v) in src[start..end].iter().enumerate() {
            if v.wrapping_sub(l) <= s {
                m |= 1u64 << bit;
            }
        }
        *out = m;
    }
}

/// Unsigned range check on LE `u16` byte stream (`sift_cc_range_u16_scalar`).
pub fn range_u16_bytes(src: &[u8], n: u32, lo: u64, span: u64, bits: &mut [u64]) {
    let l = lo as u16;
    let s = span as u16;
    let nw = bit_words(n);
    for (w, out) in bits.iter_mut().take(nw).enumerate() {
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        let mut m = 0u64;
        for (bit, chunk) in src[start * 2..end * 2].chunks_exact(2).enumerate() {
            let v = u16::from_le_bytes([chunk[0], chunk[1]]);
            if v.wrapping_sub(l) <= s {
                m |= 1u64 << bit;
            }
        }
        *out = m;
    }
}

/// Unsigned range check on LE `u32` byte stream (`sift_cc_range_u32_scalar`).
pub fn range_u32_bytes(src: &[u8], n: u32, lo: u64, span: u64, bits: &mut [u64]) {
    let l = lo as u32;
    let s = span as u32;
    let nw = bit_words(n);
    for (w, out) in bits.iter_mut().take(nw).enumerate() {
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        let mut m = 0u64;
        for (bit, chunk) in src[start * 4..end * 4].chunks_exact(4).enumerate() {
            let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if v.wrapping_sub(l) <= s {
                m |= 1u64 << bit;
            }
        }
        *out = m;
    }
}

/// Unsigned range check on `&[u32]` slice.
pub fn range_u32(src: &[u32], lo: u32, span: u32, bits: &mut [u64]) {
    for (values, out) in src.chunks(64).zip(bits) {
        let (groups, tail) = values.as_chunks::<8>();
        let mut mask = 0u64;
        for (i, group) in groups.iter().enumerate() {
            let mut byte = 0u8;
            for (bit, &v) in group.iter().enumerate() {
                byte |= u8::from(v.wrapping_sub(lo) <= span) << bit;
            }
            mask |= u64::from(byte) << (i * 8);
        }
        for (bit, &v) in tail.iter().enumerate() {
            mask |= u64::from(v.wrapping_sub(lo) <= span) << (groups.len() * 8 + bit);
        }
        *out = mask;
    }
}

/// Unsigned range check on LE `u64` byte stream (`sift_cc_range_u64_scalar`).
pub fn range_u64_bytes(src: &[u8], n: u32, lo: u64, span: u64, bits: &mut [u64]) {
    let nw = bit_words(n);
    for (w, out) in bits.iter_mut().take(nw).enumerate() {
        let start = w * 64;
        let end = (n as usize).min(start + 64);
        let mut m = 0u64;
        for (bit, chunk) in src[start * 8..end * 8].chunks_exact(8).enumerate() {
            let v = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            if v.wrapping_sub(lo) <= span {
                m |= 1u64 << bit;
            }
        }
        *out = m;
    }
}

/// Signed/wrapping `i64` range check on `&[i64]` slice (`range[3]` in `filter.c`).
pub fn range_i64(src: &[i64], lo: i64, hi: i64, bits: &mut [u64]) {
    let l = lo as u64;
    let span = (hi as u64).wrapping_sub(l);
    let n = src.len() as u32;
    let nw = bit_words(n);
    for (w, out) in bits.iter_mut().take(nw).enumerate() {
        let start = w * 64;
        let end = src.len().min(start + 64);
        let mut m = 0u64;
        for (bit, &v) in src[start..end].iter().enumerate() {
            if (v as u64).wrapping_sub(l) <= span {
                m |= 1u64 << bit;
            }
        }
        *out = m;
    }
}

/// 8-plane float64 byte-stream-split encoder (`sift_cc_bss_encode_f8_scalar`).
pub fn bss_encode_f8(vals: &[f64], planes: &mut [u8]) {
    let n = vals.len();
    debug_assert!(planes.len() >= n * 8);
    for (i, &v) in vals.iter().enumerate() {
        for (p, b) in v.to_le_bytes().into_iter().enumerate() {
            planes[p * n + i] = b;
        }
    }
}

/// 8-plane float64 byte-stream-split decoder (`sift_cc_bss_decode_f8_scalar`).
pub fn bss_decode_f8(planes: &[u8], nvals: usize, k0: usize, out: &mut [f64]) {
    debug_assert!(k0 + out.len() <= nvals && planes.len() >= nvals * 8);
    let len = out.len();
    let p = |b: usize| &planes[b * nvals + k0..b * nvals + k0 + len];
    let (p0, p1, p2, p3) = (p(0), p(1), p(2), p(3));
    let (p4, p5, p6, p7) = (p(4), p(5), p(6), p(7));
    for i in 0..len {
        out[i] = f64::from_le_bytes([p0[i], p1[i], p2[i], p3[i], p4[i], p5[i], p6[i], p7[i]]);
    }
}

/// Packs byte flags into `ceil(flags.len() / 8)` bytes (`sift_cc_bytes_to_bits_scalar`).
pub fn bytes_to_bits(flags: &[u8], invert: bool, out: &mut [u8]) {
    let nbytes = flags.len().div_ceil(8);
    out[..nbytes].fill(0);
    for (i, &f) in flags.iter().enumerate() {
        if (f != 0) != invert {
            out[i >> 3] |= 1u8 << (i & 7);
        }
    }
}

/// Counts non-zero bytes in `a` (`sift_cc_count_nonzero_u8_scalar`).
pub fn count_nonzero_u8(a: &[u8]) -> u32 {
    let mut c = 0u32;
    for &b in a {
        c += u32::from(b != 0);
    }
    c
}

/// Reads `w` LSB-first bits (`1 <= w <= 56`) starting at bit offset `at` from `p`.
#[inline]
pub fn read_lsb_bits(p: &[u8], at: u64, w: u8) -> u64 {
    let byte = (at >> 3) as usize;
    let acc = if let Some(chunk) = p.get(byte..byte + 8) {
        u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ])
    } else {
        let avail = p.len().saturating_sub(byte).min(8);
        let mut buf = [0u8; 8];
        buf[..avail].copy_from_slice(&p[byte..byte + avail]);
        u64::from_le_bytes(buf)
    };
    let mask = if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
    (acc >> (at & 7)) & mask
}

/// Writes `w` LSB-first bits (`1 <= w <= 56`) of `v` starting at bit offset `at` into zeroed `dst`.
#[inline]
pub fn write_lsb_bits(dst: &mut [u8], at: u64, v: u64, w: u8) {
    let bit_off = (at & 7) as u32;
    let x = v << bit_off;
    let byte = (at >> 3) as usize;
    let nbytes = ((w as u32) + bit_off).div_ceil(8) as usize;
    for j in 0..nbytes {
        dst[byte + j] |= (x >> (8 * j)) as u8;
    }
}

/// Batched ALP-RD decode without exceptions (`sift_cc_alprd_decode_f8_scalar`).
/// Returns `false` if any 3-bit code `>= nd`.
#[allow(clippy::too_many_arguments)]
pub fn alprd_decode_f8(
    codes: &[u8],
    rights: &[u8],
    dict: &[u16; 8],
    nd: u8,
    rb: u8,
    tz: u8,
    k0: u32,
    out: &mut [f64],
) -> bool {
    for (i, slot) in out.iter_mut().enumerate() {
        let row = u64::from(k0) + i as u64;
        let code = read_lsb_bits(codes, row * 3, 3);
        if code >= u64::from(nd) {
            return false;
        }
        let left = u64::from(dict[code as usize]);
        let right = read_lsb_bits(rights, row * u64::from(rb), rb);
        let u = ((left << rb) | right) << tz;
        *slot = f64::from_bits(u);
    }
    true
}
