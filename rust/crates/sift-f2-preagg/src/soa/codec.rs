//! PAG2 v8/v9 SoA integer vector codecs (`FOR_BP`, `DELTA_FOR`, `RLE`, `WIDTH_EXC`,
//! presence bitmaps, and measure heads) accelerated via `sift-simd`.

use sift_simd::bits::{bits_count, bits_to_flags, bytes_to_bits};

use crate::wire::{
    PreaggMeasure, SIFT_PM_COUNT_MASK, SIFT_PM_COUNT_SHIFT_MAX, SIFT_PM_COUNT_SHIFT_MIN,
    SIFT_PM_EXTREMA_MASK, Span, put_varint, unzigzag, varint_len, zigzag,
};

pub(crate) const SIFT_SOA_CODEC_OMIT: u8 = 0;
pub(crate) const SIFT_SOA_CODEC_CONST: u8 = 1;
pub(crate) const SIFT_SOA_CODEC_ALIAS: u8 = 2;
pub(crate) const SIFT_SOA_CODEC_RLE: u8 = 3;
pub const SIFT_SOA_CODEC_FOR_BP: u8 = 4;
pub const SIFT_SOA_CODEC_DELTA_FOR: u8 = 5;
pub(crate) const SIFT_SOA_CODEC_WIDTH_EXC: u8 = 6;
pub(crate) const SIFT_SOA_CODEC_RAW: u8 = 7;
pub(crate) const SIFT_SOA_CODEC_FACT_SOA: u8 = 8;
pub(crate) const SIFT_SOA_CODEC_BINS_ELIDE: u8 = 9;

pub(crate) const SIFT_SOA_MEAS_CNT_ALIAS_ROWS: u8 = 1 << 0;
pub(crate) const SIFT_SOA_MEAS_SINGLETON: u8 = 1 << 1;
pub(crate) const SIFT_SOA_MEAS_HAS_SUM_HI: u8 = 1 << 2;
pub(crate) const SIFT_SOA_MEAS_IS_FLOAT: u8 = 1 << 3;
pub(crate) const SIFT_SOA_MEAS_HAS_SCALE: u8 = 1 << 4;
pub(crate) const SIFT_SOA_MEAS_HAS_SPECIAL: u8 = 1 << 5;
pub(crate) const SIFT_SOA_MEAS_FLOAT_SOA: u8 = 1 << 6;
pub(crate) const SIFT_SOA_MEAS_SPLIT_EXTREMA: u8 = 1 << 7;

pub(crate) const SIFT_SOA_FMEAS_ALL_PRESENT: u8 = 1 << 0;
pub(crate) const SIFT_SOA_FMEAS_HAS_SUM_LO: u8 = 1 << 1;
pub(crate) const SIFT_SOA_FMEAS_HAS_EXTREMA: u8 = 1 << 2;
pub(crate) const SIFT_SOA_FMEAS_ALL_NON_SING: u8 = 1 << 3;
pub(crate) const SIFT_SOA_FMEAS_MIN_IS_MAX: u8 = 1 << 4;
pub(crate) const SIFT_SOA_FMEAS_VALID_MASK: u8 = 0x1F;

pub(crate) const SIFT_SOA_F8_OMIT: u8 = 0;
pub(crate) const SIFT_SOA_F8_CONST: u8 = 1;
pub(crate) const SIFT_SOA_F8_INT64: u8 = 2;
pub(crate) const SIFT_SOA_F8_RAW: u8 = 3;
pub(crate) const SIFT_SOA_F8_SCALED_I64: u8 = 4;
pub(crate) const SIFT_SOA_F8_SCALE_SHIFTS: u8 = 10;

const fn bits_needed_u64(v: u64) -> u8 {
    if v == 0 {
        0
    } else {
        (64 - v.leading_zeros()) as u8
    }
}

fn bp_encode(vals: &[u64], bw: u8, out: &mut Vec<u8>) {
    let n = vals.len();
    if bw == 0 || n == 0 {
        return;
    }
    if bw == 64 {
        for &v in vals {
            out.extend_from_slice(&v.to_le_bytes());
        }
        return;
    }
    let base = out.len();
    out.resize(base + (n * usize::from(bw)).div_ceil(8), 0);
    let dst = &mut out[base..];
    match bw {
        8 => dst.iter_mut().zip(vals).for_each(|(d, &v)| *d = v as u8),
        16 => vals
            .iter()
            .enumerate()
            .for_each(|(i, &v)| dst[i * 2..i * 2 + 2].copy_from_slice(&(v as u16).to_le_bytes())),
        32 => vals
            .iter()
            .enumerate()
            .for_each(|(i, &v)| dst[i * 4..i * 4 + 4].copy_from_slice(&(v as u32).to_le_bytes())),
        _ => {
            let (mask, mut acc, mut bits, mut pos) = ((1u64 << bw) - 1, 0u64, 0u32, 0usize);
            for &raw in vals {
                let v = raw & mask;
                acc |= v << bits;
                bits += u32::from(bw);
                if bits >= 64 {
                    dst[pos..pos + 8].copy_from_slice(&acc.to_le_bytes());
                    pos += 8;
                    bits -= 64;
                    acc = if bits > 0 { v >> (u32::from(bw) - bits) } else { 0 };
                }
            }
            if bits > 0 {
                let rem = (bits as usize).div_ceil(8);
                dst[pos..pos + rem].copy_from_slice(&acc.to_le_bytes()[..rem]);
            }
        }
    }
}

#[inline(always)]
pub(crate) fn load_le_u64_partial(src: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let len = src.len().min(8);
    buf[..len].copy_from_slice(&src[..len]);
    u64::from_le_bytes(buf)
}

#[inline(always)]
pub(crate) fn load_le_u64(src: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(src[off..off + 8].try_into().unwrap())
}

#[inline(always)]
fn unpack_blocks<const WIDTH: usize>(src: &[u8], base: u64, out: &mut [u64]) {
    let (blocks, rem) = out.as_chunks_mut::<8>();
    let mask = (1u64 << WIDTH) - 1;
    if WIDTH < 8 {
        let fast = if src.len() >= 8 { ((src.len() - 8) / WIDTH + 1).min(blocks.len()) } else { 0 };
        let unpack = |packed: u64, dst: &mut [u64]| {
            for (i, v) in dst.iter_mut().enumerate() {
                *v = base.wrapping_add((packed >> (i * WIDTH)) & mask);
            }
        };
        for (b, block) in blocks[..fast].iter_mut().enumerate() {
            unpack(load_le_u64(src, b * WIDTH), block);
        }
        for (b, block) in blocks[fast..].iter_mut().enumerate() {
            unpack(load_le_u64_partial(&src[(fast + b) * WIDTH..]), block);
        }
        if !rem.is_empty() {
            unpack(load_le_u64_partial(&src[blocks.len() * WIDTH..]), rem);
        }
    } else {
        let fast = if src.len() >= 16 { ((src.len() - 16) / WIDTH + 1).min(blocks.len()) } else { 0 };
        let unpack = |lo: u64, hi: u64, dst: &mut [u64]| {
            for (i, v) in dst.iter_mut().enumerate() {
                let bit = i * WIDTH;
                let raw = if bit + WIDTH <= 64 {
                    (lo >> bit) & mask
                } else if bit >= 64 {
                    (hi >> (bit - 64)) & mask
                } else {
                    ((lo >> bit) | (hi << (64 - bit))) & mask
                };
                *v = base.wrapping_add(raw);
            }
        };
        for (b, block) in blocks[..fast].iter_mut().enumerate() {
            let off = b * WIDTH;
            unpack(load_le_u64(src, off), load_le_u64(src, off + 8), block);
        }
        for (b, block) in blocks[fast..].iter_mut().enumerate() {
            let off = (fast + b) * WIDTH;
            unpack(load_le_u64(src, off), load_le_u64_partial(&src[off + 8..]), block);
        }
        if !rem.is_empty() {
            let rest = &src[blocks.len() * WIDTH..];
            let hi = if rest.len() > 8 { load_le_u64_partial(&rest[8..]) } else { 0 };
            unpack(load_le_u64_partial(rest), hi, rem);
        }
    }
}

#[inline(never)]
fn bp_decode_for_wide(src: &[u8], bw: u8, base: u64, out: &mut [u64]) {
    if bw == 24 {
        let fast = if src.len() >= 4 { ((src.len() - 4) / 3 + 1).min(out.len()) } else { 0 };
        for (i, slot) in out[..fast].iter_mut().enumerate() {
            let off = i * 3;
            let raw = u32::from_le_bytes(src[off..off + 4].try_into().unwrap()) & 0x00FF_FFFF;
            *slot = base.wrapping_add(u64::from(raw));
        }
        for (i, slot) in out[fast..].iter_mut().enumerate() {
            let off = (fast + i) * 3;
            *slot = base.wrapping_add(u64::from(u32::from_le_bytes([
                src[off], src[off + 1], src[off + 2], 0,
            ])));
        }
        return;
    }
    let (width, mask) = (usize::from(bw), (1u64 << bw) - 1);
    macro_rules! wide_loop {
        ($win:literal, $read:expr) => {{
            let safe_n = if src.len() >= $win {
                (((src.len() - $win) * 8 + 7) / width + 1).min(out.len())
            } else {
                0
            };
            let mut bit = 0usize;
            for slot in &mut out[..safe_n] {
                let b = bit >> 3;
                *slot = base.wrapping_add(($read(&src[b..b + $win], bit & 7)) & mask);
                bit += width;
            }
            if safe_n < out.len() {
                let rest = &src[bit >> 3..];
                let mut tail = [0u8; 64];
                tail[..rest.len()].copy_from_slice(rest);
                let mut tbit = bit & 7;
                for slot in &mut out[safe_n..] {
                    let b = tbit >> 3;
                    *slot = base.wrapping_add(($read(&tail[b..b + $win], tbit & 7)) & mask);
                    tbit += width;
                }
            }
        }};
    }
    if bw <= 56 {
        wide_loop!(8, |w: &[u8], sh: usize| load_le_u64(w, 0) >> sh);
    } else {
        wide_loop!(16, |w: &[u8], sh: usize| (u128::from_le_bytes(w[..16].try_into().unwrap())
            >> sh) as u64);
    }
}

fn bp_decode_for(sp: &mut Span<'_>, n: usize, bw: u8, base: u64, out: &mut [u64]) -> bool {
    if bw > 64 || out.len() < n {
        return false;
    }
    let out = &mut out[..n];
    if bw == 0 {
        out.fill(base);
        return true;
    }
    let Some(src) = sp.take((n * usize::from(bw)).div_ceil(8)) else {
        return false;
    };
    match bw {
        8 => {
            let ((sc, sr), (oc, or)) = (src.as_chunks::<8>(), out.as_chunks_mut::<8>());
            for (o, c) in oc.iter_mut().zip(sc) {
                for i in 0..8 {
                    o[i] = u64::from(c[i]).wrapping_add(base);
                }
            }
            or.iter_mut()
                .zip(sr)
                .for_each(|(o, &b)| *o = u64::from(b).wrapping_add(base));
        }
        16 => {
            let ((sc, sr), (oc, or)) = (src.as_chunks::<16>(), out.as_chunks_mut::<8>());
            for (o, c) in oc.iter_mut().zip(sc) {
                for i in 0..8 {
                    o[i] = u64::from(u16::from_le_bytes([c[i * 2], c[i * 2 + 1]])).wrapping_add(base);
                }
            }
            or.iter_mut().zip(sr.chunks_exact(2)).for_each(|(o, c)| {
                *o = u64::from(u16::from_le_bytes([c[0], c[1]])).wrapping_add(base);
            });
        }
        32 => {
            let ((sc, sr), (oc, or)) = (src.as_chunks::<32>(), out.as_chunks_mut::<8>());
            for (o, c) in oc.iter_mut().zip(sc) {
                for i in 0..8 {
                    let p = i * 4;
                    o[i] = u64::from(u32::from_le_bytes(c[p..p + 4].try_into().unwrap()))
                        .wrapping_add(base);
                }
            }
            or.iter_mut().zip(sr.chunks_exact(4)).for_each(|(o, c)| {
                *o = u64::from(u32::from_le_bytes(c[..4].try_into().unwrap())).wrapping_add(base);
            });
        }
        64 => {
            let ((sc, sr), (oc, or)) = (src.as_chunks::<32>(), out.as_chunks_mut::<4>());
            for (o, c) in oc.iter_mut().zip(sc) {
                for i in 0..4 {
                    o[i] = load_le_u64(c, i * 8).wrapping_add(base);
                }
            }
            or.iter_mut()
                .zip(sr.chunks_exact(8))
                .for_each(|(o, c)| *o = load_le_u64(c, 0).wrapping_add(base));
        }
        1..=7 | 9..=15 => {
            macro_rules! unpack_widths {
                ($($w:literal),+) => {
                    match bw {
                        $($w => unpack_blocks::<$w>(src, base, out),)+
                        _ => unreachable!(),
                    }
                };
            }
            unpack_widths!(1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15);
        }
        17..=31 | 33..=63 => bp_decode_for_wide(src, bw, base, out),
        _ => return false,
    }
    true
}

fn bp_decode_delta_for(
    sp: &mut Span<'_>,
    n: usize,
    bw: u8,
    first: u64,
    dmin_u: u64,
    out: &mut [u64],
) -> bool {
    if n == 0 || out.len() < n {
        return false;
    }
    out[0] = first;
    if n == 1 {
        return true;
    }
    let deltas = &mut out[1..n];
    if bw == 0 {
        if dmin_u == 0 {
            deltas.fill(first);
        } else {
            let mut v = first;
            for slot in deltas {
                v = v.wrapping_add(dmin_u);
                *slot = v;
            }
        }
        return true;
    }
    if matches!(bw, 8 | 16 | 32) {
        let Some(src) = sp.take((n - 1) * usize::from(bw) / 8) else {
            return false;
        };
        let mut v = first;
        match bw {
            8 => deltas.iter_mut().zip(src).for_each(|(o, &b)| {
                v = v.wrapping_add(u64::from(b).wrapping_add(dmin_u));
                *o = v;
            }),
            16 => deltas.iter_mut().zip(src.chunks_exact(2)).for_each(|(o, c)| {
                v = v.wrapping_add(u64::from(u16::from_le_bytes([c[0], c[1]])).wrapping_add(dmin_u));
                *o = v;
            }),
            _ => deltas.iter_mut().zip(src.chunks_exact(4)).for_each(|(o, c)| {
                v = v.wrapping_add(
                    u64::from(u32::from_le_bytes(c[..4].try_into().unwrap())).wrapping_add(dmin_u),
                );
                *o = v;
            }),
        }
        return true;
    }
    if !bp_decode_for(sp, n - 1, bw, dmin_u, deltas) {
        return false;
    }
    let mut v = first;
    for d in deltas {
        v = v.wrapping_add(*d);
        *d = v;
    }
    true
}

/// Encodes a byte-flag presence vector into a packed bitset via `sift_simd::bits::bytes_to_bits`
/// (`sift_soa_put_bitmap`).
pub fn put_bitmap(flags: &[u8], out: &mut Vec<u8>) {
    if flags.is_empty() {
        return;
    }
    let nbytes = flags.len().div_ceil(8);
    let base = out.len();
    out.resize(base + nbytes, 0);
    bytes_to_bits(flags, false, &mut out[base..base + nbytes]);
}

/// Decodes a packed bitset into a byte-flag vector via `sift_simd::bits::bits_to_flags`
/// (`sift_soa_get_bitmap`), returning the count of set bits.
pub(crate) fn get_bitmap_counted(sp: &mut Span<'_>, n: usize, flags: &mut [u8]) -> Option<usize> {
    if flags.len() < n {
        return None;
    }
    let nbytes = n.div_ceil(8);
    let src = sp.take(nbytes)?;
    if n <= 64 {
        let mut np = 0usize;
        for (i, slot) in flags[..n].iter_mut().enumerate() {
            let f = (src[i >> 3] >> (i & 7)) & 1;
            *slot = f;
            np += usize::from(f);
        }
        return Some(np);
    }
    let n_vec = n & !63usize;
    let mut done = 0usize;
    let mut np = 0usize;
    let mut words = [0u64; 64];
    while done < n_vec {
        let chunk = (n_vec - done).min(4096);
        let nwords = chunk >> 6;
        for (w, slot) in words[..nwords].iter_mut().enumerate() {
            *slot = load_le_u64(src, (done >> 3) + w * 8);
        }
        bits_to_flags(&words[..nwords], chunk, &mut flags[done..done + chunk]);
        np += bits_count(&words[..nwords]) as usize;
        done += chunk;
    }
    for i in done..n {
        let f = (src[i >> 3] >> (i & 7)) & 1;
        flags[i] = f;
        np += usize::from(f);
    }
    Some(np)
}

pub fn get_bitmap(sp: &mut Span<'_>, n: usize, flags: &mut [u8]) -> bool {
    get_bitmap_counted(sp, n, flags).is_some()
}

pub(crate) fn get_present(sp: &mut Span<'_>, n: usize) -> Option<(Vec<u8>, usize)> {
    let mut flags = vec![0u8; n];
    let np = get_bitmap_counted(sp, n, &mut flags)?;
    Some((flags, np))
}

fn scan_minmax_nruns(vals: &[u64], is_signed: bool) -> (u64, u64, usize) {
    let bias = if is_signed { 0u64 } else { 1u64 << 63 };
    let first = (vals[0] ^ bias) as i64;
    let mut mn = first;
    let mut mx = first;
    let mut nruns = 1usize;
    for i in 1..vals.len() {
        let vb = (vals[i] ^ bias) as i64;
        if vb < mn {
            mn = vb;
        }
        if vb > mx {
            mx = vb;
        }
        if vals[i] != vals[i - 1] {
            nruns += 1;
        }
    }
    ((mn as u64) ^ bias, (mx as u64) ^ bias, nruns)
}

/// Encodes a `u64` vector selecting the most compact of `OMIT`, `CONST`, `FOR_BP`,
/// `RLE`, `DELTA_FOR`, and `WIDTH_EXC` (`sift_soa_encode_u64`).
pub fn encode_u64(vals: &[u64], is_signed: bool, allow_exc: bool, out: &mut Vec<u8>) -> u8 {
    let n = vals.len();
    if n == 0 {
        return SIFT_SOA_CODEC_OMIT;
    }
    let (min_v, max_v, nruns) = scan_minmax_nruns(vals, is_signed);
    if min_v == 0 && max_v == 0 {
        return SIFT_SOA_CODEC_OMIT;
    }
    let enc = |v: u64| if is_signed { zigzag(v as i64) } else { v };
    if min_v == max_v {
        put_varint(out, enc(vals[0]));
        return SIFT_SOA_CODEC_CONST;
    }

    let for_base = min_v;
    let for_bw = bits_needed_u64(max_v.wrapping_sub(min_v));
    let for_bytes = varint_len(enc(for_base)) + 1 + (n * usize::from(for_bw)).div_ceil(8);
    let mut best_codec = SIFT_SOA_CODEC_FOR_BP;
    let mut best_bytes = for_bytes;

    if nruns < n {
        let mut rle_bytes = varint_len(nruns as u64);
        let mut run = 1u64;
        for i in 1..=n {
            if i == n || vals[i] != vals[i - 1] {
                rle_bytes += varint_len(enc(vals[i - 1])) + varint_len(run);
                run = 1;
            } else {
                run += 1;
            }
        }
        if rle_bytes < best_bytes {
            best_bytes = rle_bytes;
            best_codec = SIFT_SOA_CODEC_RLE;
        }
    }

    let mut delta_min = 0i64;
    let mut delta_bw = 64u8;
    if n > 1 {
        let mut dmin = vals[1].wrapping_sub(vals[0]) as i64;
        let mut dmax = dmin;
        for i in 2..n {
            let d = vals[i].wrapping_sub(vals[i - 1]) as i64;
            dmin = dmin.min(d);
            dmax = dmax.max(d);
        }
        delta_min = dmin;
        delta_bw = bits_needed_u64((dmax as u64).wrapping_sub(dmin as u64));
        let delta_bytes = varint_len(enc(vals[0]))
            + varint_len(zigzag(dmin))
            + 1
            + ((n - 1) * usize::from(delta_bw)).div_ceil(8);
        if delta_bytes < best_bytes {
            best_bytes = delta_bytes;
            best_codec = SIFT_SOA_CODEC_DELTA_FOR;
        }
    }

    let mut exc_bw = 0u8;
    let mut exc_cnt = 0usize;
    if allow_exc && n >= 16 && for_bw > 8 {
        let mut exc_bytes = usize::MAX;
        for &bw in &[4u8, 8, 12, 16, 24, 32] {
            if bw >= for_bw {
                break;
            }
            let lim = (1u64 << bw) - 1;
            let max_exc = n / 4;
            let mut nexc = 0usize;
            let mut prev_idx = 0usize;
            let mut extra = 0usize;
            let mut ok = true;
            for (i, &v) in vals.iter().enumerate() {
                if v.wrapping_sub(for_base) > lim {
                    nexc += 1;
                    if nexc > max_exc {
                        ok = false;
                        break;
                    }
                    extra += varint_len((i - prev_idx) as u64) + varint_len(enc(v));
                    prev_idx = i;
                }
            }
            if !ok || nexc == 0 {
                continue;
            }
            let eb = varint_len(enc(for_base))
                + 1
                + (n * usize::from(bw)).div_ceil(8)
                + extra
                + varint_len(nexc as u64);
            if eb < exc_bytes {
                exc_bytes = eb;
                exc_bw = bw;
                exc_cnt = nexc;
            }
        }
        if exc_bytes < best_bytes {
            best_codec = SIFT_SOA_CODEC_WIDTH_EXC;
        }
    }

    match best_codec {
        SIFT_SOA_CODEC_RLE => {
            put_varint(out, nruns as u64);
            let mut run = 1u64;
            for i in 1..=n {
                if i == n || vals[i] != vals[i - 1] {
                    put_varint(out, enc(vals[i - 1]));
                    put_varint(out, run);
                    run = 1;
                } else {
                    run += 1;
                }
            }
            SIFT_SOA_CODEC_RLE
        }
        SIFT_SOA_CODEC_DELTA_FOR => {
            let mut tmp = Vec::with_capacity(n - 1);
            for i in 1..n {
                tmp.push(
                    vals[i]
                        .wrapping_sub(vals[i - 1])
                        .wrapping_sub(delta_min as u64),
                );
            }
            put_varint(out, enc(vals[0]));
            put_varint(out, zigzag(delta_min));
            out.push(delta_bw);
            bp_encode(&tmp, delta_bw, out);
            SIFT_SOA_CODEC_DELTA_FOR
        }
        SIFT_SOA_CODEC_WIDTH_EXC => {
            let lim = (1u64 << exc_bw) - 1;
            let tmp: Vec<u64> = vals
                .iter()
                .map(|&v| {
                    let d = v.wrapping_sub(for_base);
                    if d <= lim { d } else { 0 }
                })
                .collect();
            put_varint(out, enc(for_base));
            out.push(exc_bw);
            bp_encode(&tmp, exc_bw, out);
            put_varint(out, exc_cnt as u64);
            let mut prev_idx = 0usize;
            for (i, &v) in vals.iter().enumerate() {
                if v.wrapping_sub(for_base) > lim {
                    put_varint(out, (i - prev_idx) as u64);
                    put_varint(out, enc(v));
                    prev_idx = i;
                }
            }
            SIFT_SOA_CODEC_WIDTH_EXC
        }
        _ => {
            let tmp: Vec<u64> = vals.iter().map(|&v| v.wrapping_sub(for_base)).collect();
            put_varint(out, enc(for_base));
            out.push(for_bw);
            bp_encode(&tmp, for_bw, out);
            SIFT_SOA_CODEC_FOR_BP
        }
    }
}

#[inline(always)]
fn decode_rle<const SIGNED: bool>(sp: &mut Span<'_>, n: usize, out: &mut [u64]) -> bool {
    let Some(nruns) = sp.read_varint32().map(|v| v as usize) else { return false };
    if nruns == 0 || nruns > n {
        return false;
    }
    let (mut pos, data, mut p) = (0usize, sp.rest(), 0usize);
    for _ in 0..nruns {
        let (mut v, run) = if p + 2 <= data.len() && data[p] < 0x80 && data[p + 1] < 0x80 {
            let pair = (u64::from(data[p]), usize::from(data[p + 1]));
            p += 2;
            pair
        } else {
            let mut sub = Span::new(&data[p..]);
            let (Some(rv), Some(rr)) = (sub.read_varint(), sub.read_varint32()) else { return false };
            p += sub.pos();
            (rv, rr as usize)
        };
        if run == 0 || run > n - pos {
            return false;
        }
        if SIGNED {
            v = unzigzag(v) as u64;
        }
        match run {
            1 => out[pos] = v,
            2 => {
                out[pos] = v;
                out[pos + 1] = v;
            }
            _ => out[pos..pos + run].fill(v),
        }
        pos += run;
    }
    pos == n && p == data.len()
}

#[inline(always)]
fn decode_omit_or_const(codec: u8, sp: &mut Span<'_>, is_signed: bool, out: &mut [u64]) -> Option<()> {
    if codec == SIFT_SOA_CODEC_OMIT {
        out.fill(0);
        sp.is_empty().then_some(())
    } else {
        let mut v = sp.read_varint()?;
        if is_signed {
            v = unzigzag(v) as u64;
        }
        sp.is_empty().then(|| out.fill(v))
    }
}

/// Decodes a `u64` vector encoded by [`encode_u64`] (`sift_soa_decode_u64`).
pub fn decode_u64(codec: u8, data: &[u8], n: usize, is_signed: bool, out: &mut [u64]) -> bool {
    out.len() >= n && (if n == 0 { data.is_empty() } else { decode_u64_inner(codec, data, is_signed, &mut out[..n]).is_some() })
}

fn decode_u64_inner(codec: u8, data: &[u8], is_signed: bool, out: &mut [u64]) -> Option<()> {
    let (n, mut sp) = (out.len(), Span::new(data));
    let dec = |v: u64| if is_signed { unzigzag(v) as u64 } else { v };
    match codec {
        SIFT_SOA_CODEC_OMIT | SIFT_SOA_CODEC_CONST => decode_omit_or_const(codec, &mut sp, is_signed, out),
        SIFT_SOA_CODEC_RLE => {
            (if is_signed { decode_rle::<true>(&mut sp, n, out) } else { decode_rle::<false>(&mut sp, n, out) }).then_some(())
        }
        SIFT_SOA_CODEC_FOR_BP => {
            let (base, bw) = (dec(sp.read_varint()?), sp.read_u8()?);
            (bp_decode_for(&mut sp, n, bw, base, out) && sp.is_empty()).then_some(())
        }
        SIFT_SOA_CODEC_DELTA_FOR => {
            let (first, dmin_u, bw) = (dec(sp.read_varint()?), unzigzag(sp.read_varint()?) as u64, sp.read_u8()?);
            (bp_decode_delta_for(&mut sp, n, bw, first, dmin_u, out) && sp.is_empty()).then_some(())
        }
        SIFT_SOA_CODEC_WIDTH_EXC => {
            let (base, bw) = (dec(sp.read_varint()?), sp.read_u8()?);
            if !bp_decode_for(&mut sp, n, bw, base, out) {
                return None;
            }
            let nexc = sp.read_varint32()? as usize;
            if nexc > n {
                return None;
            }
            let mut idx = 0usize;
            for _ in 0..nexc {
                let delta = sp.read_varint32()? as usize;
                if delta > n - 1 - idx {
                    return None;
                }
                idx += delta;
                out[idx] = dec(sp.read_varint()?);
            }
            sp.is_empty().then_some(())
        }
        _ => None,
    }
}

#[inline(always)]
fn bp_read_one(src: &[u8], bw: u8, idx: usize, base: u64) -> u64 {
    if bw == 64 {
        return load_le_u64(src, idx * 8).wrapping_add(base);
    }
    let (mask, bit) = ((1u64 << bw) - 1, idx * usize::from(bw));
    let (byte, sh) = (bit >> 3, bit & 7);
    let raw = if bw <= 56 && byte + 8 <= src.len() {
        (load_le_u64(src, byte) >> sh) & mask
    } else if byte + 16 <= src.len() {
        ((u128::from_le_bytes(src[byte..byte + 16].try_into().unwrap()) >> sh) as u64) & mask
    } else {
        let mut tail = [0u8; 16];
        tail[..src.len() - byte].copy_from_slice(&src[byte..]);
        ((u128::from_le_bytes(tail) >> sh) as u64) & mask
    };
    base.wrapping_add(raw)
}

/// Decodes only the sorted `sel` indices (`< n`) from an [`encode_u64`] payload,
/// validating framing identically to [`decode_u64`].
pub fn decode_u64_sparse(
    codec: u8,
    data: &[u8],
    n: usize,
    is_signed: bool,
    sel: &[u32],
    out: &mut [u64],
) -> bool {
    if out.len() < sel.len() {
        return false;
    }
    if n == 0 {
        return sel.is_empty() && data.is_empty();
    }
    decode_u64_sparse_inner(codec, data, n, is_signed, sel, &mut out[..sel.len()]).is_some()
}

fn decode_u64_sparse_inner(
    codec: u8,
    data: &[u8],
    n: usize,
    is_signed: bool,
    sel: &[u32],
    out: &mut [u64],
) -> Option<()> {
    let mut sp = Span::new(data);
    let dec = |v: u64| if is_signed { unzigzag(v) as u64 } else { v };
    match codec {
        SIFT_SOA_CODEC_OMIT | SIFT_SOA_CODEC_CONST => decode_omit_or_const(codec, &mut sp, is_signed, out),
        SIFT_SOA_CODEC_RLE => {
            let nruns = sp.read_varint32()? as usize;
            if nruns == 0 || nruns > n {
                return None;
            }
            let (mut pos, mut si) = (0usize, 0usize);
            for _ in 0..nruns {
                let (raw_v, run) = (sp.read_varint()?, sp.read_varint32()? as usize);
                if run == 0 || run > n - pos {
                    return None;
                }
                let end = pos + run;
                if si < sel.len() && (sel[si] as usize) < end {
                    let v = dec(raw_v);
                    while si < sel.len() && (sel[si] as usize) < end {
                        out[si] = v;
                        si += 1;
                    }
                }
                pos = end;
            }
            (pos == n && sp.is_empty()).then_some(())
        }
        SIFT_SOA_CODEC_FOR_BP => {
            let (base, bw) = (dec(sp.read_varint()?), sp.read_u8()?);
            if bw > 64 {
                return None;
            }
            if bw == 0 {
                return sp.is_empty().then(|| out.fill(base));
            }
            let src = sp.take((n * usize::from(bw)).div_ceil(8))?;
            if !sp.is_empty() {
                return None;
            }
            match bw {
                8 => out.iter_mut().zip(sel).for_each(|(o, &i)| *o = u64::from(src[i as usize]).wrapping_add(base)),
                16 => out.iter_mut().zip(sel).for_each(|(o, &i)| {
                    let p = i as usize * 2;
                    *o = u64::from(u16::from_le_bytes([src[p], src[p + 1]])).wrapping_add(base);
                }),
                32 => out.iter_mut().zip(sel).for_each(|(o, &i)| {
                    let p = i as usize * 4;
                    *o = u64::from(u32::from_le_bytes(src[p..p + 4].try_into().unwrap())).wrapping_add(base);
                }),
                64 => out.iter_mut().zip(sel).for_each(|(o, &i)| *o = load_le_u64(src, i as usize * 8).wrapping_add(base)),
                _ => out.iter_mut().zip(sel).for_each(|(o, &i)| *o = bp_read_one(src, bw, i as usize, base)),
            }
            Some(())
        }
        SIFT_SOA_CODEC_DELTA_FOR => {
            let (first, dmin_u, bw) = (
                dec(sp.read_varint()?),
                unzigzag(sp.read_varint()?) as u64,
                sp.read_u8()?,
            );
            if bw > 64 {
                return None;
            }
            if n == 1 || bw == 0 {
                if !sp.is_empty() {
                    return None;
                }
                out.iter_mut().zip(sel).for_each(|(o, &idx)| {
                    *o = first.wrapping_add(dmin_u.wrapping_mul(u64::from(idx)));
                });
                return Some(());
            }
            let src = sp.take(((n - 1) * usize::from(bw)).div_ceil(8))?;
            if !sp.is_empty() {
                return None;
            }
            let Some(&last_u) = sel.last() else {
                return Some(());
            };
            let (mut si, mut val) = (0usize, first);
            if sel[0] == 0 {
                out[0] = first;
                si = 1;
            }
            for i in 1..=last_u as usize {
                val = val.wrapping_add(bp_read_one(src, bw, i - 1, dmin_u));
                if si < sel.len() && sel[si] as usize == i {
                    out[si] = val;
                    si += 1;
                }
            }
            Some(())
        }
        SIFT_SOA_CODEC_WIDTH_EXC => {
            let (base, bw) = (dec(sp.read_varint()?), sp.read_u8()?);
            if bw > 64 {
                return None;
            }
            if bw == 0 {
                out.fill(base);
            } else {
                let src = sp.take((n * usize::from(bw)).div_ceil(8))?;
                out.iter_mut()
                    .zip(sel)
                    .for_each(|(o, &idx)| *o = bp_read_one(src, bw, idx as usize, base));
            }
            let nexc = sp.read_varint32()? as usize;
            if nexc > n {
                return None;
            }
            let (mut idx, mut si) = (0usize, 0usize);
            for _ in 0..nexc {
                let (delta, v) = (sp.read_varint32()? as usize, sp.read_varint()?);
                if delta > n - 1 - idx {
                    return None;
                }
                idx += delta;
                while si < sel.len() && (sel[si] as usize) < idx {
                    si += 1;
                }
                if si < sel.len() && sel[si] as usize == idx {
                    out[si] = dec(v);
                    si += 1;
                }
            }
            sp.is_empty().then_some(())
        }
        _ => None,
    }
}

pub(crate) fn put_sub_vec(out: &mut Vec<u8>, vals: &[u64], is_signed: bool, allow_exc: bool) {
    let mut tmp = Vec::new();
    let codec = encode_u64(vals, is_signed, allow_exc, &mut tmp);
    out.push(codec);
    if codec != SIFT_SOA_CODEC_OMIT {
        put_varint(out, tmp.len() as u64);
        out.extend_from_slice(&tmp);
    }
}

pub(crate) fn skip_sub_vec(sp: &mut Span<'_>) -> bool {
    let Some(codec) = sp.read_u8() else { return false };
    if codec == SIFT_SOA_CODEC_OMIT {
        return true;
    }
    sp.read_varint32().and_then(|len| sp.take(len as usize)).is_some()
}

pub(crate) fn get_sub_vec(sp: &mut Span<'_>, n: usize, is_signed: bool, out: &mut [u64]) -> bool {
    let Some(codec) = sp.read_u8() else { return false };
    if codec == SIFT_SOA_CODEC_OMIT {
        return if out.len() < n {
            false
        } else {
            out[..n].fill(0);
            true
        };
    }
    let Some(data) = sp.read_varint32().and_then(|len| sp.take(len as usize)) else {
        return false;
    };
    decode_u64(codec, data, n, is_signed, out)
}

pub(crate) fn put_meas_head(
    out: &mut Vec<u8>,
    mflags: u8,
    cnt: &[u64],
    flg: &[u64],
    rows: Option<&[u64]>,
) {
    let alias = rows.is_some_and(|r| r == cnt);
    let has_ext = flg.iter().any(|&f| ((f as u32) & SIFT_PM_EXTREMA_MASK) != 0);
    out.push(
        mflags
            | if alias { SIFT_SOA_MEAS_CNT_ALIAS_ROWS } else { 0 }
            | if has_ext { SIFT_SOA_MEAS_SPLIT_EXTREMA } else { 0 },
    );
    if !alias {
        put_sub_vec(out, cnt, false, false);
    }
    if has_ext {
        let (mut lo, mut nmin, mut nmax) = (
            Vec::with_capacity(cnt.len()),
            Vec::with_capacity(cnt.len()),
            Vec::with_capacity(cnt.len()),
        );
        for &raw in flg {
            let f = raw as u32;
            lo.push(u64::from(f & !SIFT_PM_EXTREMA_MASK));
            nmin.push(u64::from((f >> SIFT_PM_COUNT_SHIFT_MIN) & SIFT_PM_COUNT_MASK));
            nmax.push(u64::from((f >> SIFT_PM_COUNT_SHIFT_MAX) & SIFT_PM_COUNT_MASK));
        }
        put_sub_vec(out, &lo, false, false);
        put_sub_vec(out, &nmin, false, false);
        put_sub_vec(out, &nmax, false, false);
    } else {
        put_sub_vec(out, flg, false, false);
    }
}

pub(crate) fn get_meas_head_scratch<const RESET: bool>(
    sp: &mut Span<'_>,
    n: usize,
    rows: Option<&[u64]>,
    dst: &mut [PreaggMeasure],
    cnt: &mut [u64],
    flg: &mut [u64],
) -> Option<u8> {
    if dst.len() < n || cnt.len() < n || flg.len() < n {
        return None;
    }
    let (dst, cnt, flg) = (&mut dst[..n], &mut cnt[..n], &mut flg[..n]);
    let mflags = sp.read_u8()?;
    let cnt_slice: &[u64] = if (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS) != 0 {
        let r = rows?;
        (r.len() >= n).then_some(&r[..n])?
    } else {
        get_sub_vec(sp, n, false, cnt).then_some(&*cnt)?
    };
    if !get_sub_vec(sp, n, false, flg) {
        return None;
    }
    for ((slot, &c), &f) in dst.iter_mut().zip(cnt_slice).zip(&*flg) {
        if RESET {
            *slot = PreaggMeasure {
                count_nonnull: c,
                flags: f as u32,
                scale_or_special: 0,
                words: [0; 4],
            };
        } else {
            slot.count_nonnull = c;
            slot.flags = f as u32;
        }
    }
    if (mflags & SIFT_SOA_MEAS_SPLIT_EXTREMA) != 0 {
        if !get_sub_vec(sp, n, false, cnt) || !get_sub_vec(sp, n, false, flg) {
            return None;
        }
        let lim = u64::from(SIFT_PM_COUNT_MASK);
        for ((slot, &c), &f) in dst.iter_mut().zip(&*cnt).zip(&*flg) {
            if c > lim || f > lim {
                return None;
            }
            slot.flags = (slot.flags & !SIFT_PM_EXTREMA_MASK)
                | ((c as u32) << SIFT_PM_COUNT_SHIFT_MIN)
                | ((f as u32) << SIFT_PM_COUNT_SHIFT_MAX);
        }
    }
    Some(mflags)
}
