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

#[inline]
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
    let nbytes = (n * usize::from(bw)).div_ceil(8);
    let base = out.len();
    out.resize(base + nbytes, 0);
    let dst = &mut out[base..];
    match bw {
        8 => {
            for (d, &v) in dst.iter_mut().zip(vals.iter()) {
                *d = v as u8;
            }
        }
        16 => {
            for (i, &v) in vals.iter().enumerate() {
                dst[i * 2..i * 2 + 2].copy_from_slice(&(v as u16).to_le_bytes());
            }
        }
        32 => {
            for (i, &v) in vals.iter().enumerate() {
                dst[i * 4..i * 4 + 4].copy_from_slice(&(v as u32).to_le_bytes());
            }
        }
        _ => {
            let mask = (1u64 << bw) - 1;
            let mut acc = 0u64;
            let mut bits = 0u32;
            let mut pos = 0usize;
            for &raw in vals {
                let v = raw & mask;
                acc |= v << bits;
                bits += u32::from(bw);
                if bits >= 64 {
                    dst[pos..pos + 8].copy_from_slice(&acc.to_le_bytes());
                    pos += 8;
                    bits -= 64;
                    acc = if bits > 0 {
                        v >> (u32::from(bw) - bits)
                    } else {
                        0
                    };
                }
            }
            if bits > 0 {
                let rem = (bits as usize).div_ceil(8);
                let bytes = acc.to_le_bytes();
                dst[pos..pos + rem].copy_from_slice(&bytes[..rem]);
            }
        }
    }
}

#[inline(always)]
fn unpack_blocks<const WIDTH: usize>(src: &[u8], base: u64, out: &mut [u64]) {
    let (bytes, _) = src.as_chunks::<WIDTH>();
    let (blocks, rem) = out.as_chunks_mut::<8>();
    let mask = (1 << WIDTH) - 1;
    for (chunk, block) in bytes.iter().zip(blocks.iter_mut()) {
        if WIDTH < 8 {
            let packed = match WIDTH {
                1 => u64::from(chunk[0]),
                2 => u64::from(u16::from_le_bytes([chunk[0], chunk[1]])),
                3 => u64::from(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0])),
                4 => u64::from(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])),
                5 => {
                    u64::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], 0, 0, 0])
                }
                6 => u64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], 0, 0,
                ]),
                _ => u64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], 0,
                ]),
            };
            for (i, v) in block.iter_mut().enumerate() {
                *v = base.wrapping_add((packed >> (i * WIDTH)) & mask);
            }
        } else if WIDTH <= 16 {
            let lo = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            let hi = match WIDTH {
                9 => u64::from(chunk[8]),
                10 => u64::from(u16::from_le_bytes([chunk[8], chunk[9]])),
                11 => u64::from(u32::from_le_bytes([chunk[8], chunk[9], chunk[10], 0])),
                12 => u64::from(u32::from_le_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11],
                ])),
                13 => u64::from_le_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], 0, 0, 0,
                ]),
                14 => u64::from_le_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], 0, 0,
                ]),
                15 => u64::from_le_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], 0,
                ]),
                _ => u64::from_le_bytes([
                    chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14],
                    chunk[15],
                ]),
            };
            for (i, v) in block.iter_mut().enumerate() {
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
        } else {
            for (i, v) in block.iter_mut().enumerate() {
                let bit = i * WIDTH;
                let start = (bit / 8).min(WIDTH - 16);
                let word = u128::from_le_bytes(*chunk[start..].first_chunk().unwrap());
                *v = base.wrapping_add((word >> (bit - start * 8)) as u64 & mask);
            }
        }
    }
    if !rem.is_empty() {
        let rest = &src[blocks.len() * WIDTH..];
        let mut tail = [0; 64];
        tail[..rest.len()].copy_from_slice(rest);
        for (i, v) in rem.iter_mut().enumerate() {
            let bit = i * WIDTH;
            let word = u128::from_le_bytes(*tail[bit / 8..].first_chunk().unwrap());
            *v = base.wrapping_add((word >> (bit % 8)) as u64 & mask);
        }
    }
}

#[inline(always)]
fn bp_decode_wide_loop<const WIN: usize>(
    src: &[u8],
    width: usize,
    mask: u64,
    base: u64,
    out: &mut [u64],
    read_shifted: impl Fn(&[u8], usize) -> u64,
) {
    let safe_n = if src.len() >= WIN {
        let max_byte = src.len() - WIN;
        ((max_byte * 8 + 7) / width + 1).min(out.len())
    } else {
        0
    };
    let mut bit = 0usize;
    let (chunks, rem) = out[..safe_n].as_chunks_mut::<4>();
    for blk in chunks {
        for slot in blk {
            let b = bit >> 3;
            *slot = base.wrapping_add(read_shifted(&src[b..b + WIN], bit & 7) & mask);
            bit += width;
        }
    }
    for slot in rem {
        let byte = bit >> 3;
        *slot = base.wrapping_add(read_shifted(&src[byte..byte + WIN], bit & 7) & mask);
        bit += width;
    }
    if safe_n < out.len() {
        let rest = &src[bit >> 3..];
        let mut tail = [0u8; 64];
        tail[..rest.len()].copy_from_slice(rest);
        let mut tbit = bit & 7;
        for slot in &mut out[safe_n..] {
            let b = tbit >> 3;
            *slot = base.wrapping_add(read_shifted(&tail[b..b + WIN], tbit & 7) & mask);
            tbit += width;
        }
    }
}

#[inline(never)]
fn bp_decode_for_wide(src: &[u8], bw: u8, base: u64, out: &mut [u64]) {
    let width = usize::from(bw);
    let mask = (1u64 << bw) - 1;
    if bw <= 56 {
        bp_decode_wide_loop::<8>(src, width, mask, base, out, |w, sh| {
            u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]) >> sh
        });
    } else {
        bp_decode_wide_loop::<16>(src, width, mask, base, out, |w, sh| {
            (u128::from_le_bytes([
                w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9], w[10], w[11], w[12],
                w[13], w[14], w[15],
            ]) >> sh) as u64
        });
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
    let nbytes = (n * usize::from(bw)).div_ceil(8);
    let Some(src) = sp.take(nbytes) else {
        return false;
    };
    match bw {
        8 => {
            for (o, &b) in out.iter_mut().zip(src.iter()) {
                *o = u64::from(b).wrapping_add(base);
            }
        }
        16 => {
            for (o, c) in out.iter_mut().zip(src.chunks_exact(2)) {
                *o = u64::from(u16::from_le_bytes([c[0], c[1]])).wrapping_add(base);
            }
        }
        32 => {
            for (o, c) in out.iter_mut().zip(src.chunks_exact(4)) {
                *o = u64::from(u32::from_le_bytes([c[0], c[1], c[2], c[3]])).wrapping_add(base);
            }
        }
        64 => {
            for (o, c) in out.iter_mut().zip(src.chunks_exact(8)) {
                *o = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])
                    .wrapping_add(base);
            }
        }
        1..=7 | 9..=15 => {
            macro_rules! unpack_widths {
                ($($width:literal),+) => {
                    match bw {
                        $($width => unpack_blocks::<$width>(src, base, out),)+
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
            let mut value = first;
            for slot in deltas {
                value = value.wrapping_add(dmin_u);
                *slot = value;
            }
        }
        return true;
    }
    if !bp_decode_for(sp, n - 1, bw, dmin_u, deltas) {
        return false;
    }
    let mut value = first;
    for delta in deltas {
        value = value.wrapping_add(*delta);
        *delta = value;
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
            let p = (done >> 3) + w * 8;
            *slot = u64::from_le_bytes([
                src[p],
                src[p + 1],
                src[p + 2],
                src[p + 3],
                src[p + 4],
                src[p + 5],
                src[p + 6],
                src[p + 7],
            ]);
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
    if min_v == max_v {
        put_varint(
            out,
            if is_signed {
                zigzag(vals[0] as i64)
            } else {
                vals[0]
            },
        );
        return SIFT_SOA_CODEC_CONST;
    }

    let for_base = min_v;
    let for_bw = bits_needed_u64(max_v.wrapping_sub(min_v));
    let for_bytes = varint_len(if is_signed {
        zigzag(for_base as i64)
    } else {
        for_base
    }) + 1
        + (n * usize::from(for_bw)).div_ceil(8);
    let mut best_codec = SIFT_SOA_CODEC_FOR_BP;
    let mut best_bytes = for_bytes;

    if nruns < n {
        let mut rle_bytes = varint_len(nruns as u64);
        let mut run = 1u64;
        for i in 1..=n {
            if i == n || vals[i] != vals[i - 1] {
                let v = vals[i - 1];
                rle_bytes +=
                    varint_len(if is_signed { zigzag(v as i64) } else { v }) + varint_len(run);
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
        let delta_bytes = varint_len(if is_signed {
            zigzag(vals[0] as i64)
        } else {
            vals[0]
        }) + varint_len(zigzag(dmin))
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
                    extra += varint_len((i - prev_idx) as u64)
                        + varint_len(if is_signed { zigzag(v as i64) } else { v });
                    prev_idx = i;
                }
            }
            if !ok || nexc == 0 {
                continue;
            }
            let eb = varint_len(if is_signed {
                zigzag(for_base as i64)
            } else {
                for_base
            }) + 1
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
                    let v = vals[i - 1];
                    put_varint(out, if is_signed { zigzag(v as i64) } else { v });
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
            put_varint(
                out,
                if is_signed {
                    zigzag(vals[0] as i64)
                } else {
                    vals[0]
                },
            );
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
            put_varint(
                out,
                if is_signed {
                    zigzag(for_base as i64)
                } else {
                    for_base
                },
            );
            out.push(exc_bw);
            bp_encode(&tmp, exc_bw, out);
            put_varint(out, exc_cnt as u64);
            let mut prev_idx = 0usize;
            for (i, &v) in vals.iter().enumerate() {
                if v.wrapping_sub(for_base) > lim {
                    put_varint(out, (i - prev_idx) as u64);
                    put_varint(out, if is_signed { zigzag(v as i64) } else { v });
                    prev_idx = i;
                }
            }
            SIFT_SOA_CODEC_WIDTH_EXC
        }
        _ => {
            let tmp: Vec<u64> = vals.iter().map(|&v| v.wrapping_sub(for_base)).collect();
            put_varint(
                out,
                if is_signed {
                    zigzag(for_base as i64)
                } else {
                    for_base
                },
            );
            out.push(for_bw);
            bp_encode(&tmp, for_bw, out);
            SIFT_SOA_CODEC_FOR_BP
        }
    }
}

/// Decodes a `u64` vector encoded by [`encode_u64`] (`sift_soa_decode_u64`).
pub fn decode_u64(codec: u8, data: &[u8], n: usize, is_signed: bool, out: &mut [u64]) -> bool {
    if out.len() < n {
        return false;
    }
    if n == 0 {
        return data.is_empty();
    }
    let out = &mut out[..n];
    let mut sp = Span::new(data);
    match codec {
        SIFT_SOA_CODEC_OMIT => {
            out.fill(0);
            data.is_empty()
        }
        SIFT_SOA_CODEC_CONST => {
            let Some(mut v) = sp.read_varint() else {
                return false;
            };
            if !sp.is_empty() {
                return false;
            }
            if is_signed {
                v = unzigzag(v) as u64;
            }
            out.fill(v);
            true
        }
        SIFT_SOA_CODEC_RLE => {
            let Some(nruns) = sp.read_varint32() else {
                return false;
            };
            let nruns = nruns as usize;
            if nruns == 0 || nruns > n {
                return false;
            }
            let mut pos = 0usize;
            for _ in 0..nruns {
                let Some(mut v) = sp.read_varint() else {
                    return false;
                };
                let Some(run) = sp.read_varint32() else {
                    return false;
                };
                let run = run as usize;
                if run == 0 || run > n - pos {
                    return false;
                }
                if is_signed {
                    v = unzigzag(v) as u64;
                }
                if run == 1 {
                    out[pos] = v;
                } else {
                    out[pos..pos + run].fill(v);
                }
                pos += run;
            }
            pos == n && sp.is_empty()
        }
        SIFT_SOA_CODEC_FOR_BP => {
            let Some(mut base) = sp.read_varint() else {
                return false;
            };
            let Some(bw) = sp.read_u8() else {
                return false;
            };
            if is_signed {
                base = unzigzag(base) as u64;
            }
            bp_decode_for(&mut sp, n, bw, base, out) && sp.is_empty()
        }
        SIFT_SOA_CODEC_DELTA_FOR => {
            let Some(mut first) = sp.read_varint() else {
                return false;
            };
            let Some(dmin_u) = sp.read_varint() else {
                return false;
            };
            let Some(bw) = sp.read_u8() else {
                return false;
            };
            if is_signed {
                first = unzigzag(first) as u64;
            }
            let dmin_u = unzigzag(dmin_u) as u64;
            bp_decode_delta_for(&mut sp, n, bw, first, dmin_u, out) && sp.is_empty()
        }
        SIFT_SOA_CODEC_WIDTH_EXC => {
            let Some(mut base) = sp.read_varint() else {
                return false;
            };
            let Some(bw) = sp.read_u8() else {
                return false;
            };
            if is_signed {
                base = unzigzag(base) as u64;
            }
            if !bp_decode_for(&mut sp, n, bw, base, out) {
                return false;
            }
            let Some(nexc) = sp.read_varint32() else {
                return false;
            };
            if (nexc as usize) > n {
                return false;
            }
            let mut idx = 0usize;
            for _ in 0..nexc {
                let Some(delta) = sp.read_varint32() else {
                    return false;
                };
                let delta = delta as usize;
                if delta > n - 1 - idx {
                    return false;
                }
                idx += delta;
                let Some(v) = sp.read_varint() else {
                    return false;
                };
                out[idx] = if is_signed { unzigzag(v) as u64 } else { v };
            }
            sp.is_empty()
        }
        _ => false,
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
    let Some(codec) = sp.read_u8() else {
        return false;
    };
    if codec == SIFT_SOA_CODEC_OMIT {
        return true;
    }
    let Some(len) = sp.read_varint32() else {
        return false;
    };
    sp.take(len as usize).is_some()
}

pub(crate) fn get_sub_vec(sp: &mut Span<'_>, n: usize, is_signed: bool, out: &mut [u64]) -> bool {
    let Some(codec) = sp.read_u8() else {
        return false;
    };
    if codec == SIFT_SOA_CODEC_OMIT {
        if out.len() < n {
            return false;
        }
        out[..n].fill(0);
        return true;
    }
    let Some(len) = sp.read_varint32() else {
        return false;
    };
    let Some(data) = sp.take(len as usize) else {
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
    let n = cnt.len();
    let alias = rows.is_some_and(|r| r == cnt);
    let has_extrema = flg
        .iter()
        .any(|&f| ((f as u32) & SIFT_PM_EXTREMA_MASK) != 0);
    out.push(
        mflags
            | if alias {
                SIFT_SOA_MEAS_CNT_ALIAS_ROWS
            } else {
                0
            }
            | if has_extrema {
                SIFT_SOA_MEAS_SPLIT_EXTREMA
            } else {
                0
            },
    );
    if !alias {
        put_sub_vec(out, cnt, false, false);
    }
    if has_extrema {
        let mut lo = Vec::with_capacity(n);
        let mut nmin = Vec::with_capacity(n);
        let mut nmax = Vec::with_capacity(n);
        for &raw in flg {
            let f = raw as u32;
            lo.push(u64::from(f & !SIFT_PM_EXTREMA_MASK));
            nmin.push(u64::from(
                (f >> SIFT_PM_COUNT_SHIFT_MIN) & SIFT_PM_COUNT_MASK,
            ));
            nmax.push(u64::from(
                (f >> SIFT_PM_COUNT_SHIFT_MAX) & SIFT_PM_COUNT_MASK,
            ));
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
    let dst = &mut dst[..n];
    let cnt = &mut cnt[..n];
    let flg = &mut flg[..n];
    let mflags = sp.read_u8()?;
    let alias_rows = (mflags & SIFT_SOA_MEAS_CNT_ALIAS_ROWS) != 0;
    let cnt_slice: &[u64] = if alias_rows {
        let r = rows?;
        if r.len() < n {
            return None;
        }
        &r[..n]
    } else {
        if !get_sub_vec(sp, n, false, cnt) {
            return None;
        }
        cnt
    };
    if !get_sub_vec(sp, n, false, flg) {
        return None;
    }
    if RESET {
        for ((slot, &c), &f) in dst.iter_mut().zip(cnt_slice).zip(&*flg) {
            *slot = PreaggMeasure {
                count_nonnull: c,
                flags: f as u32,
                scale_or_special: 0,
                words: [0; 4],
            };
        }
    } else {
        for ((slot, &c), &f) in dst.iter_mut().zip(cnt_slice).zip(&*flg) {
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
