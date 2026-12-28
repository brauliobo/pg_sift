//! Compressed range and membership filter pushdown over `0xC5` chunk node
//! trees (`src/col/codec/filter.c`).

use sift_host::SiftError;

use crate::kernels::{
    UnpackDeltaRangeI64Args, bit_words, clear_tail, range_i64, range_u8, range_u16_bytes,
    range_u32, range_u32_bytes, range_u64_bytes, rows_for, set_ones, set_range, set_zeros,
    unpack_delta_range_i64, unpack_range32_bytes,
};
use crate::{corrupt, read_i64_le};

use super::decode::{cc_alp_key, cc_node_range, nd_i64, nd_u32, read_dbyte_one, read_dbyte_quad};
use super::{CcNode, CcTag, le_i64};

#[inline]
fn cc_blk_live(live: Option<&[u64]>, blk: u32, n: u32) -> bool {
    let Some(l) = live else {
        return true;
    };
    let w0 = (blk as usize) * 16;
    let w1 = (w0 + 16).min(bit_words(n));
    let mut acc = 0u64;
    for &word in &l[w0..w1] {
        acc |= word;
    }
    acc != 0
}

#[inline]
fn off_range(base: i64, maxoff: u64, lo: i64, hi: i64) -> Option<(u64, u64)> {
    if hi < base {
        return None;
    }
    let l = if lo <= base {
        0
    } else {
        (lo as u64).wrapping_sub(base as u64)
    };
    let mut h = (hi as u64).wrapping_sub(base as u64);
    if l > maxoff {
        return None;
    }
    if h > maxoff {
        h = maxoff;
    }
    Some((l, h - l))
}

fn alp_digit_range(nd: &CcNode<'_>, lo: i64, hi: i64) -> (i64, i64) {
    let mut a = nd.dmin;
    let mut b = nd.dmax + 1;
    while a < b {
        let m = a + (b - a) / 2;
        if cc_alp_key(nd, m) < lo {
            a = m + 1;
        } else {
            b = m;
        }
    }
    let dlo = a;
    let mut a = nd.dmin;
    let mut b = nd.dmax + 1;
    while a < b {
        let m = a + (b - a) / 2;
        if cc_alp_key(nd, m) <= hi {
            a = m + 1;
        } else {
            b = m;
        }
    }
    let dhi = a - 1;
    (dlo, dhi)
}

fn emit_runs(nd: &CcNode<'_>, rb: &[u64], bits: &mut [u64]) {
    set_zeros(bits, nd.n);
    let nruns = nd.nruns as usize;
    let rstart = &nd.rstart[..nruns];
    let mut start = 0u32;
    let mut open = false;
    for (w_idx, &raw) in rb[..bit_words(nd.nruns)].iter().enumerate() {
        let base = w_idx * 64;
        let cnt = (nruns - base).min(64);
        let word = if cnt == 64 {
            raw
        } else {
            raw & ((1u64 << cnt) - 1)
        };
        if word == 0 {
            if open {
                set_range(bits, start, rstart[base]);
                open = false;
            }
            continue;
        }
        if word == u64::MAX {
            if !open {
                start = rstart[base];
                open = true;
            }
            continue;
        }
        let mut pos = 0usize;
        while pos < cnt {
            let shifted = word >> pos;
            if open {
                let ones = shifted.trailing_ones() as usize;
                if pos + ones >= cnt {
                    break;
                }
                pos += ones;
                set_range(bits, start, rstart[base + pos]);
                open = false;
            } else {
                if shifted == 0 {
                    break;
                }
                pos += shifted.trailing_zeros() as usize;
                start = rstart[base + pos];
                let ones = (word >> pos).trailing_ones() as usize;
                if pos + ones >= cnt {
                    open = true;
                    break;
                }
                pos += ones;
                set_range(bits, start, rstart[base + pos]);
            }
        }
    }
    if open {
        set_range(bits, start, nd.n);
    }
}

fn filter_forbit(
    nd: &CcNode<'_>,
    lo: i64,
    hi: i64,
    live: Option<&[u64]>,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    let maxoff = if nd.w >= 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << nd.w) - 1
    };
    let Some((l, span)) = off_range(nd.base, maxoff, lo, hi) else {
        set_zeros(bits, nd.n);
        return Ok(());
    };
    let words = nd.words_slice()?;
    if live.is_none() {
        unpack_range32_bytes(
            words,
            u32::from(nd.w),
            rows_for(nd.n),
            l as u32,
            span as u32,
            bits,
        );
        clear_tail(bits, nd.n);
        return Ok(());
    }
    let mut blk = 0u32;
    while blk * 1024 < nd.n {
        let cnt = 1024u32.min(nd.n - blk * 1024);
        let w0 = (blk as usize) * 16;
        let nw = bit_words(cnt);
        if !cc_blk_live(live, blk, nd.n) {
            bits[w0..w0 + nw].fill(0);
        } else {
            let blk_off = (blk as usize) * 32 * usize::from(nd.w) * 4;
            unpack_range32_bytes(
                &words[blk_off..],
                u32::from(nd.w),
                rows_for(cnt),
                l as u32,
                span as u32,
                &mut bits[w0..w0 + nw],
            );
        }
        blk += 1;
    }
    clear_tail(bits, nd.n);
    Ok(())
}

fn filter_forbyte(
    nd: &CcNode<'_>,
    lo: i64,
    hi: i64,
    live: Option<&[u64]>,
    bits: &mut [u64],
) -> Result<bool, SiftError> {
    if !matches!(nd.b, 1 | 2 | 4 | 8) {
        return Ok(false);
    }
    let maxoff = if nd.b == 8 {
        u64::MAX
    } else {
        (1u64 << (8 * u32::from(nd.b))) - 1
    };
    let Some((l, span)) = off_range(nd.base, maxoff, lo, hi) else {
        set_zeros(bits, nd.n);
        return Ok(true);
    };
    let words = nd.words_slice()?;
    let run_range = |slice: &[u8], cnt: u32, dst: &mut [u64]| match nd.b {
        1 => range_u8(slice, cnt, l, span, dst),
        2 => range_u16_bytes(slice, cnt, l, span, dst),
        4 => range_u32_bytes(slice, cnt, l, span, dst),
        8 => range_u64_bytes(slice, cnt, l, span, dst),
        _ => {}
    };
    if live.is_none() {
        run_range(words, nd.n, bits);
        return Ok(true);
    }
    let bw = usize::from(nd.b);
    let mut blk = 0u32;
    while blk * 1024 < nd.n {
        let cnt = 1024u32.min(nd.n - blk * 1024);
        let w0 = (blk as usize) * 16;
        let nw = bit_words(cnt);
        if !cc_blk_live(live, blk, nd.n) {
            bits[w0..w0 + nw].fill(0);
        } else {
            let byte_off = (blk as usize) * 1024 * bw;
            run_range(&words[byte_off..], cnt, &mut bits[w0..w0 + nw]);
        }
        blk += 1;
    }
    Ok(true)
}

fn filter_delta(
    nd: &CcNode<'_>,
    lo: i64,
    hi: i64,
    live: Option<&[u64]>,
    bits: &mut [u64],
) -> Result<bool, SiftError> {
    let nblks = nd.n.div_ceil(1024) as usize;
    let min_step = i128::from(nd.mind);
    let max_step = min_step + i128::from((1u64 << nd.w) - 1);
    let asc = min_step >= 0;
    let desc = max_step <= 0;
    if !asc && !desc {
        return Ok(false);
    }
    let chk = nd.chk_slice()?;
    let need_chk = (nblks - 1) * 8;
    if chk.len() < need_chk {
        return Err(corrupt("truncated i64"));
    }
    let chk_slice = &chk[..need_chk];
    let mut prev = nd.base;
    for c in chk_slice.chunks_exact(8) {
        let v = le_i64(c, 0);
        if (asc && v < prev) || (!asc && v > prev) {
            return Ok(false);
        }
        prev = v;
    }
    let words = nd.words_slice()?;
    let w_u32 = u32::from(nd.w);
    let blk_stride = 32 * usize::from(nd.w) * 4;
    let step_bound = if asc { max_step } else { min_step };
    let mut cur_first = nd.base;
    for b in 0..nblks {
        let last = b + 1 == nblks;
        let next_first = if last { 0 } else { le_i64(chk_slice, b * 8) };
        let from = (b as u32) * 1024;
        let cnt = 1024u32.min(nd.n - from);
        let w0 = (from / 64) as usize;
        let nw = bit_words(cnt);
        if !cc_blk_live(live, b as u32, nd.n) {
            bits[w0..w0 + nw].fill(0);
            cur_first = next_first;
            continue;
        }
        let steps = i128::from(if last { cnt - 1 } else { cnt });
        let end = i128::from(cur_first) + steps * step_bound;
        let bounded = end >= i128::from(i64::MIN) && end <= i128::from(i64::MAX);
        let (bmin, bmax) = if bounded {
            let bound_hi = if last { end as i64 } else { next_first };
            if asc {
                (cur_first, bound_hi)
            } else {
                (bound_hi, cur_first)
            }
        } else {
            (0, 0)
        };
        if bounded && (hi < bmin || lo > bmax) {
            bits[w0..w0 + nw].fill(0);
        } else if bounded && lo <= bmin && hi >= bmax {
            set_ones(&mut bits[w0..w0 + nw], cnt);
        } else {
            unpack_delta_range_i64(UnpackDeltaRangeI64Args {
                src_bytes: &words[b * blk_stride..],
                w: w_u32,
                cnt,
                first: cur_first,
                add: nd.mind,
                lo,
                hi,
                bits: &mut bits[w0..w0 + nw],
            });
        }
        cur_first = next_first;
    }
    Ok(true)
}

trait DbyteInt: Copy + PartialOrd {
    fn from_u32(v: u32) -> Self;
    fn wadd(self, rhs: Self) -> Self;
    fn wsub(self, rhs: Self) -> Self;
}

impl DbyteInt for u32 {
    #[inline(always)]
    fn from_u32(v: u32) -> Self {
        v
    }
    #[inline(always)]
    fn wadd(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    #[inline(always)]
    fn wsub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl DbyteInt for u64 {
    #[inline(always)]
    fn from_u32(v: u32) -> Self {
        u64::from(v)
    }
    #[inline(always)]
    fn wadd(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    #[inline(always)]
    fn wsub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

fn filter_dbyte_w<const B: usize, T: DbyteInt>(
    words: &[u8],
    bits: &mut [u64],
    mut run: T,
    add: T,
    lo: T,
    span: T,
) {
    let (chunks, _) = words.as_chunks::<B>();
    let total = chunks.len();
    if total == 0 || bits.is_empty() {
        return;
    }
    let end0 = total.min(64);
    let mut w0 = u64::from(run.wsub(lo) <= span);
    for (j, chunk) in chunks[1..end0].iter().enumerate() {
        run = run.wadd(T::from_u32(read_dbyte_one(chunk)).wadd(add));
        w0 |= u64::from(run.wsub(lo) <= span) << (j + 1);
    }
    bits[0] = w0;
    if end0 == total {
        return;
    }
    let (blocks, tail) = chunks[64..].as_chunks::<64>();
    let nblk = blocks.len().min(bits.len() - 1);
    for (dst, blk) in bits[1..1 + nblk].iter_mut().zip(&blocks[..nblk]) {
        let (quads, _) = blk.as_chunks::<4>();
        let mut w = 0u64;
        for (g, quad) in quads.iter().enumerate() {
            let d = read_dbyte_quad(quad);
            let s0 = T::from_u32(d[0]).wadd(add);
            let s1 = T::from_u32(d[1]).wadd(add);
            let s2 = T::from_u32(d[2]).wadd(add);
            let s3 = T::from_u32(d[3]).wadd(add);
            let p01 = s0.wadd(s1);
            let p23 = s2.wadd(s3);
            let r0 = run.wadd(s0);
            let r1 = run.wadd(p01);
            let r2 = r1.wadd(s2);
            let r3 = run.wadd(p01.wadd(p23));
            run = r3;
            let m = u64::from(r0.wsub(lo) <= span)
                | (u64::from(r1.wsub(lo) <= span) << 1)
                | (u64::from(r2.wsub(lo) <= span) << 2)
                | (u64::from(r3.wsub(lo) <= span) << 3);
            w |= m << (g * 4);
        }
        *dst = w;
    }
    let bit_idx = 1 + nblk;
    if !tail.is_empty() && bit_idx < bits.len() {
        let mut w = 0u64;
        for (j, chunk) in tail.iter().enumerate() {
            run = run.wadd(T::from_u32(read_dbyte_one(chunk)).wadd(add));
            w |= u64::from(run.wsub(lo) <= span) << j;
        }
        bits[bit_idx] = w;
    }
}

fn filter_dbyte<T: DbyteInt>(
    words: &[u8],
    b: u8,
    bits: &mut [u64],
    run: T,
    add: T,
    lo: T,
    span: T,
) {
    match b {
        1 => filter_dbyte_w::<1, T>(words, bits, run, add, lo, span),
        2 => filter_dbyte_w::<2, T>(words, bits, run, add, lo, span),
        3 => filter_dbyte_w::<3, T>(words, bits, run, add, lo, span),
        _ => filter_dbyte_w::<4, T>(words, bits, run, add, lo, span),
    }
}

#[inline]
fn filter_scratch<'a, T: Copy>(
    stack: &'a mut [T; 1024],
    heap: &'a mut Vec<T>,
    n: usize,
    zero: T,
) -> &'a mut [T] {
    if n <= stack.len() {
        &mut stack[..n]
    } else {
        heap.resize(n, zero);
        &mut heap[..n]
    }
}

fn filter_decoded(
    nd: &CcNode<'_>,
    lo: i64,
    hi: i64,
    sub: i64,
    off32: bool,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    let n = nd.n as usize;
    if off32 {
        let Some((l, span)) = off_range(sub, u64::from(u32::MAX), lo, hi) else {
            set_zeros(bits, nd.n);
            return Ok(());
        };
        if nd.tag == CcTag::DeltaByte {
            let width = usize::from(nd.b);
            let words = &nd.words_slice()?[..n * width];
            let run = nd.base.wrapping_sub(sub) as u32;
            filter_dbyte(
                words,
                nd.b,
                bits,
                run,
                nd.mind as u32,
                l as u32,
                span as u32,
            );
            return Ok(());
        }
        let (mut st, mut hv) = ([0u32; 1024], Vec::new());
        let tmp = filter_scratch(&mut st, &mut hv, n, 0u32);
        nd_u32(nd, sub, tmp)?;
        range_u32(tmp, l as u32, span as u32, bits);
    } else {
        if nd.tag == CcTag::DeltaByte {
            let width = usize::from(nd.b);
            let words = &nd.words_slice()?[..n * width];
            if lo > hi {
                set_zeros(bits, nd.n);
                return Ok(());
            }
            let lo_u = lo as u64;
            let span_u = (hi as u64).wrapping_sub(lo_u);
            filter_dbyte(
                words,
                nd.b,
                bits,
                nd.base as u64,
                nd.mind as u64,
                lo_u,
                span_u,
            );
            return Ok(());
        }
        let (mut st, mut hv) = ([0i64; 1024], Vec::new());
        let tmp = filter_scratch(&mut st, &mut hv, n, 0i64);
        nd_i64(nd, tmp)?;
        range_i64(tmp, lo, hi, bits);
    }
    Ok(())
}

pub(super) fn nd_filter(
    nd: &CcNode<'_>,
    lo: i64,
    hi: i64,
    sub: i64,
    off32: bool,
    live: Option<&[u64]>,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    if lo > hi {
        set_zeros(bits, nd.n);
        return Ok(());
    }
    match nd.tag {
        CcTag::Const => {
            if nd.base >= lo && nd.base <= hi {
                set_ones(bits, nd.n);
            } else {
                set_zeros(bits, nd.n);
            }
            Ok(())
        }
        CcTag::ForBit => filter_forbit(nd, lo, hi, live, bits),
        CcTag::ForByte => {
            if !filter_forbyte(nd, lo, hi, live, bits)? {
                filter_decoded(nd, lo, hi, sub, off32, bits)?;
            }
            Ok(())
        }
        CcTag::Rle => {
            let mut rb = vec![0u64; bit_words(nd.nruns)];
            nd_filter(nd.child_a()?, lo, hi, sub, off32, None, &mut rb)?;
            emit_runs(nd, &rb, bits);
            Ok(())
        }
        CcTag::Dict => {
            let cl = nd.dict.partition_point(|&v| v < lo);
            let ch = nd.dict.partition_point(|&v| v <= hi);
            if cl >= ch {
                set_zeros(bits, nd.n);
                Ok(())
            } else {
                nd_filter(
                    nd.child_b()?,
                    cl as i64,
                    (ch - 1) as i64,
                    0,
                    true,
                    live,
                    bits,
                )
            }
        }
        CcTag::Alp => {
            let (dlo, dhi) = alp_digit_range(nd, lo, hi);
            if dlo > dhi {
                set_zeros(bits, nd.n);
            } else {
                nd_filter(nd.child_a()?, dlo, dhi, nd.dmin, true, live, bits)?;
            }
            let ekeys = nd.ekeys_slice()?;
            for (k, &p) in nd.pos.iter().enumerate() {
                let key = read_i64_le(ekeys, k * 8)?;
                let w = (p / 64) as usize;
                let mask = 1u64 << (p % 64);
                bits[w] &= !mask;
                if key >= lo && key <= hi {
                    bits[w] |= mask;
                }
            }
            Ok(())
        }
        CcTag::Delta => {
            if !filter_delta(nd, lo, hi, live, bits)? {
                filter_decoded(nd, lo, hi, sub, off32, bits)?;
            }
            Ok(())
        }
        CcTag::Scale => {
            let g = nd.mind as u64;
            let (wlo, whi) = if hi < nd.base {
                (1u64, 0u64)
            } else {
                let d = if lo <= nd.base {
                    0
                } else {
                    (lo as u64).wrapping_sub(nd.base as u64)
                };
                let wlo = d / g + u64::from(d % g != 0);
                let whi = (hi as u64).wrapping_sub(nd.base as u64) / g;
                (wlo, whi)
            };
            if wlo > whi || wlo > (i64::MAX as u64) {
                set_zeros(bits, nd.n);
                Ok(())
            } else {
                let whi_clamped = whi.min(i64::MAX as u64);
                nd_filter(
                    nd.child_a()?,
                    wlo as i64,
                    whi_clamped as i64,
                    0,
                    off32,
                    live,
                    bits,
                )
            }
        }
        CcTag::Wrap => nd_filter(nd.child_a()?, lo, hi, sub, off32, live, bits),
        CcTag::DeltaByte | CcTag::Bss => filter_decoded(nd, lo, hi, sub, off32, bits),
    }
}

#[inline]
fn is_member(m: &[u64], nm: u32, key: i64) -> bool {
    if key < 0 {
        return false;
    }
    let k = key as u64;
    if k >= u64::from(nm) {
        return false;
    }
    let idx = k as usize;
    ((m[idx / 64] >> (idx % 64)) & 1) != 0
}

pub(super) fn nd_member(
    nd: &CcNode<'_>,
    m: &[u64],
    nm: u32,
    live: Option<&[u64]>,
    bits: &mut [u64],
) -> Result<(), SiftError> {
    match nd.tag {
        CcTag::Const => {
            if is_member(m, nm, nd.base) {
                set_ones(bits, nd.n);
            } else {
                set_zeros(bits, nd.n);
            }
            Ok(())
        }
        CcTag::ForBit | CcTag::ForByte => {
            let mut keys = [0i64; 64];
            let mut base = 0u32;
            while base < nd.n {
                let w = (base / 64) as usize;
                let cnt = 64u32.min(nd.n - base) as usize;
                if let Some(l) = live
                    && l[w] == 0
                {
                    bits[w] = 0;
                    base += 64;
                    continue;
                }
                cc_node_range(nd, base, &mut keys[..cnt])?;
                let mut out = 0u64;
                for (j, &key) in keys[..cnt].iter().enumerate() {
                    if is_member(m, nm, key) {
                        out |= 1u64 << j;
                    }
                }
                bits[w] = out;
                base += 64;
            }
            Ok(())
        }
        CcTag::Wrap => nd_member(nd.child_a()?, m, nm, live, bits),
        CcTag::Rle => {
            let mut rb = vec![0u64; bit_words(nd.nruns)];
            nd_member(nd.child_a()?, m, nm, None, &mut rb)?;
            emit_runs(nd, &rb, bits);
            Ok(())
        }
        CcTag::Dict => {
            let mut cb = vec![0u64; bit_words(nd.d)];
            for (i, &dv) in nd.dict.iter().enumerate() {
                if is_member(m, nm, dv) {
                    cb[i / 64] |= 1u64 << (i % 64);
                }
            }
            nd_member(nd.child_b()?, &cb, nd.d, live, bits)
        }
        _ => {
            let mut tmp = vec![0i64; nd.n as usize];
            nd_i64(nd, &mut tmp)?;
            set_zeros(bits, nd.n);
            for (i, &v) in tmp.iter().enumerate() {
                if is_member(m, nm, v) {
                    bits[i / 64] |= 1u64 << (i % 64);
                }
            }
            Ok(())
        }
    }
}
