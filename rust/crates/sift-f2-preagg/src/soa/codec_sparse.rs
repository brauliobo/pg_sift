//! Sparse index-selective `u64` decoding for PAG2 v8/v9 SoA streams (`FOR_BP`,
//! `DELTA_FOR`, `RLE`, `WIDTH_EXC`, `CONST`, `OMIT`).

use crate::soa::codec::{
    SIFT_SOA_CODEC_CONST, SIFT_SOA_CODEC_DELTA_FOR, SIFT_SOA_CODEC_FOR_BP, SIFT_SOA_CODEC_OMIT,
    SIFT_SOA_CODEC_RLE, SIFT_SOA_CODEC_WIDTH_EXC, decode_omit_or_const, load_le_u64,
    load_le_u64_partial,
};
use crate::wire::{Span, unzigzag};

fn bp_read_sparse(src: &[u8], bw: u8, base: u64, sel: &[u32], out: &mut [u64]) {
    macro_rules! read_chunks {
        ($n:literal, $conv:expr) => {{
            let (chunks, _) = src.as_chunks::<$n>();
            for (o, &i) in out.iter_mut().zip(sel) {
                *o = $conv(chunks[i as usize]).wrapping_add(base);
            }
        }};
    }
    match bw {
        8 => out
            .iter_mut()
            .zip(sel)
            .for_each(|(o, &i)| *o = u64::from(src[i as usize]).wrapping_add(base)),
        16 => read_chunks!(2, |c| u64::from(u16::from_le_bytes(c))),
        32 => read_chunks!(4, |c| u64::from(u32::from_le_bytes(c))),
        64 => read_chunks!(8, u64::from_le_bytes),
        _ => {
            let (width, mask) = (usize::from(bw), (1u64 << bw) - 1);
            let mut safe = sel.len();
            if bw <= 56 {
                while safe > 0 && ((sel[safe - 1] as usize * width) >> 3) + 8 > src.len() {
                    safe -= 1;
                }
                for (o, &i) in out[..safe].iter_mut().zip(&sel[..safe]) {
                    let bit = i as usize * width;
                    *o = base.wrapping_add((load_le_u64(src, bit >> 3) >> (bit & 7)) & mask);
                }
                for (o, &i) in out[safe..].iter_mut().zip(&sel[safe..]) {
                    let bit = i as usize * width;
                    *o = base
                        .wrapping_add((load_le_u64_partial(&src[bit >> 3..]) >> (bit & 7)) & mask);
                }
            } else {
                while safe > 0 && ((sel[safe - 1] as usize * width) >> 3) + 16 > src.len() {
                    safe -= 1;
                }
                for (o, &i) in out[..safe].iter_mut().zip(&sel[..safe]) {
                    let bit = i as usize * width;
                    let b = bit >> 3;
                    let raw = (u128::from_le_bytes(src[b..b + 16].try_into().unwrap()) >> (bit & 7))
                        as u64;
                    *o = base.wrapping_add(raw & mask);
                }
                for (o, &i) in out[safe..].iter_mut().zip(&sel[safe..]) {
                    let bit = i as usize * width;
                    let b = bit >> 3;
                    let mut tail = [0u8; 16];
                    tail[..src.len() - b].copy_from_slice(&src[b..]);
                    *o = base.wrapping_add(((u128::from_le_bytes(tail) >> (bit & 7)) as u64) & mask);
                }
            }
        }
    }
}

/// Decodes only the sorted `sel` indices (`< n`) from an [`super::codec::encode_u64`] payload,
/// validating framing identically to [`super::codec::decode_u64`].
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
    if sel.last().is_some_and(|&l| (l as usize) >= n) {
        return false;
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
        SIFT_SOA_CODEC_OMIT | SIFT_SOA_CODEC_CONST => {
            decode_omit_or_const(codec, &mut sp, is_signed, out)
        }
        SIFT_SOA_CODEC_RLE => {
            let nruns = sp.read_varint32()? as usize;
            if nruns == 0 || nruns > n {
                return None;
            }
            let (data, mut p, mut pos, mut si) = (sp.rest(), 0usize, 0usize, 0usize);
            for _ in 0..nruns {
                let (raw_v, run) =
                    if p + 2 <= data.len() && data[p] < 0x80 && data[p + 1] < 0x80 {
                        let pair = (u64::from(data[p]), usize::from(data[p + 1]));
                        p += 2;
                        pair
                    } else {
                        let mut sub = Span::new(&data[p..]);
                        let pair = (sub.read_varint()?, sub.read_varint32()? as usize);
                        p += sub.pos();
                        pair
                    };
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
            (pos == n && p == data.len()).then_some(())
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
            bp_read_sparse(src, bw, base, sel, out);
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
            let (mut si, mut val, last) = (0usize, first, last_u as usize);
            if sel[0] == 0 {
                out[0] = first;
                si = 1;
            }
            if si >= sel.len() {
                return Some(());
            }
            let mut next_sel = sel[si] as usize;
            macro_rules! delta_emit {
                ($i:expr, $raw:expr) => {
                    val = val.wrapping_add(($raw).wrapping_add(dmin_u));
                    if next_sel == $i {
                        out[si] = val;
                        si += 1;
                        if si < sel.len() {
                            next_sel = sel[si] as usize;
                        }
                    }
                };
            }
            macro_rules! delta_chunks {
                ($n:literal, $conv:expr) => {{
                    let (chunks, _) = src.as_chunks::<$n>();
                    for (k, &c) in chunks[..last].iter().enumerate() {
                        delta_emit!(k + 1, $conv(c));
                    }
                }};
            }
            match bw {
                8 => {
                    for (k, &b) in src[..last].iter().enumerate() {
                        delta_emit!(k + 1, u64::from(b));
                    }
                }
                16 => delta_chunks!(2, |c| u64::from(u16::from_le_bytes(c))),
                32 => delta_chunks!(4, |c| u64::from(u32::from_le_bytes(c))),
                64 => delta_chunks!(8, u64::from_le_bytes),
                _ => {
                    let (width, mask) = (usize::from(bw), (1u64 << bw) - 1);
                    let mut bit = 0usize;
                    let win = if bw <= 56 { 8 } else { 16 };
                    let safe = if src.len() >= win {
                        (((src.len() - win) * 8 + 7) / width + 1).min(last)
                    } else {
                        0
                    };
                    if bw <= 56 {
                        for k in 0..safe {
                            delta_emit!(k + 1, (load_le_u64(src, bit >> 3) >> (bit & 7)) & mask);
                            bit += width;
                        }
                        for k in safe..last {
                            delta_emit!(
                                k + 1,
                                (load_le_u64_partial(&src[bit >> 3..]) >> (bit & 7)) & mask
                            );
                            bit += width;
                        }
                    } else {
                        for k in 0..safe {
                            let b = bit >> 3;
                            let raw = (u128::from_le_bytes(src[b..b + 16].try_into().unwrap())
                                >> (bit & 7)) as u64;
                            delta_emit!(k + 1, raw & mask);
                            bit += width;
                        }
                        for k in safe..last {
                            let b = bit >> 3;
                            let mut tail = [0u8; 16];
                            tail[..src.len() - b].copy_from_slice(&src[b..]);
                            delta_emit!(
                                k + 1,
                                ((u128::from_le_bytes(tail) >> (bit & 7)) as u64) & mask
                            );
                            bit += width;
                        }
                    }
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
                bp_read_sparse(src, bw, base, sel, out);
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
