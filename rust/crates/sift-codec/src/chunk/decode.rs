//! Decoders, random access, range/selective decode, and order classification
//! for `0xC5` chunk nodes (`src/col/codec/{codec,cold,get}.c`).

use sift_host::SiftError;

use crate::kernels::{
    alp_f4, alp_f8, alp_f8_i32, alp_keys_f4, alp_keys_f8, f8_from_keys, forbit_at,
    forbit_range_i64, rle_expand32, scale32, scale64, unpack32_bytes_delta_i64,
    unpack32_bytes_delta_u32, unpack32_bytes_i64, unpack32_bytes_u32,
};
use crate::{P10_F4, P10_F8, corrupt, f8_from_key, f8_key, read_i64_le};

use super::{CC_DBYTE_BLOCK, CcKind, CcNode, CcOrder, CcTag};

#[inline]
fn read_le_width(s: &[u8], off: usize, b: usize) -> u64 {
    let mut buf = [0u8; 8];
    buf[..b].copy_from_slice(&s[off..off + b]);
    u64::from_le_bytes(buf)
}

fn forbyte_map<T>(s: &[u8], b: u8, n: usize, dst: &mut [T], map: impl Fn(u64) -> T) {
    match b {
        1 => {
            for (d, &x) in dst[..n].iter_mut().zip(s[..n].iter()) {
                *d = map(u64::from(x));
            }
        }
        2 => {
            for (d, chunk) in dst[..n].iter_mut().zip(s[..n * 2].chunks_exact(2)) {
                *d = map(u64::from(u16::from_le_bytes([chunk[0], chunk[1]])));
            }
        }
        4 => {
            for (d, chunk) in dst[..n].iter_mut().zip(s[..n * 4].chunks_exact(4)) {
                *d = map(u64::from(u32::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3],
                ])));
            }
        }
        8 => {
            for (d, chunk) in dst[..n].iter_mut().zip(s[..n * 8].chunks_exact(8)) {
                *d = map(u64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]));
            }
        }
        _ => {
            let bw = usize::from(b);
            for (i, d) in dst[..n].iter_mut().enumerate() {
                *d = map(read_le_width(s, i * bw, bw));
            }
        }
    }
}

fn forbyte_u32(s: &[u8], b: u8, n: usize, off: u32, dst: &mut [u32]) {
    forbyte_map(s, b, n, dst, |x| off.wrapping_add(x as u32));
}

fn forbyte_i64(s: &[u8], b: u8, n: usize, base: i64, dst: &mut [i64]) {
    let base_u = base as u64;
    forbyte_map(s, b, n, dst, |x| base_u.wrapping_add(x) as i64);
}

#[inline(always)]
pub(super) fn read_dbyte_one<const B: usize>(chunk: &[u8; B]) -> u32 {
    match B {
        1 => u32::from(chunk[0]),
        2 => u32::from(u16::from_le_bytes([chunk[0], chunk[1]])),
        3 => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]),
        _ => u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
    }
}

#[inline(always)]
pub(super) fn read_dbyte_quad<const B: usize>(chunks: &[[u8; B]; 4]) -> [u32; 4] {
    match B {
        1 => [
            u32::from(chunks[0][0]),
            u32::from(chunks[1][0]),
            u32::from(chunks[2][0]),
            u32::from(chunks[3][0]),
        ],
        2 => [
            u32::from(u16::from_le_bytes([chunks[0][0], chunks[0][1]])),
            u32::from(u16::from_le_bytes([chunks[1][0], chunks[1][1]])),
            u32::from(u16::from_le_bytes([chunks[2][0], chunks[2][1]])),
            u32::from(u16::from_le_bytes([chunks[3][0], chunks[3][1]])),
        ],
        3 => [
            u32::from_le_bytes([chunks[0][0], chunks[0][1], chunks[0][2], chunks[1][0]])
                & 0x00FF_FFFF,
            u32::from_le_bytes([chunks[1][0], chunks[1][1], chunks[1][2], chunks[2][0]])
                & 0x00FF_FFFF,
            u32::from_le_bytes([chunks[2][0], chunks[2][1], chunks[2][2], chunks[3][0]])
                & 0x00FF_FFFF,
            u32::from_le_bytes([chunks[2][2], chunks[3][0], chunks[3][1], chunks[3][2]]) >> 8,
        ],
        _ => [
            u32::from_le_bytes([chunks[0][0], chunks[0][1], chunks[0][2], chunks[0][3]]),
            u32::from_le_bytes([chunks[1][0], chunks[1][1], chunks[1][2], chunks[1][3]]),
            u32::from_le_bytes([chunks[2][0], chunks[2][1], chunks[2][2], chunks[2][3]]),
            u32::from_le_bytes([chunks[3][0], chunks[3][1], chunks[3][2], chunks[3][3]]),
        ],
    }
}

fn dbyte_prefix_u32_w<const B: usize>(
    words: &[u8],
    mut run: u32,
    add: u32,
    dst: &mut [u32],
) -> u32 {
    let (chunks, _) = words.as_chunks::<B>();
    let n = dst.len().min(chunks.len());
    let (in_q, in_r) = chunks[..n].as_chunks::<4>();
    let (out_q, out_r) = dst[..n].as_chunks_mut::<4>();
    for (out, q) in out_q.iter_mut().zip(in_q) {
        let d = read_dbyte_quad(q);
        let s0 = d[0].wrapping_add(add);
        let s1 = d[1].wrapping_add(add);
        let s2 = d[2].wrapping_add(add);
        let s3 = d[3].wrapping_add(add);
        let p01 = s0.wrapping_add(s1);
        let p23 = s2.wrapping_add(s3);
        let r1 = run.wrapping_add(p01);
        out[0] = run.wrapping_add(s0);
        out[1] = r1;
        out[2] = r1.wrapping_add(s2);
        run = run.wrapping_add(p01.wrapping_add(p23));
        out[3] = run;
    }
    for (out, c) in out_r.iter_mut().zip(in_r) {
        run = run.wrapping_add(read_dbyte_one(c).wrapping_add(add));
        *out = run;
    }
    run
}

fn dbyte_prefix_i64_w<const B: usize>(words: &[u8], mut run: u64, add: u64, tail: &mut [i64]) {
    let (chunks, _) = words.as_chunks::<B>();
    let n = tail.len().min(chunks.len());
    let (in_q, in_r) = chunks[..n].as_chunks::<4>();
    let (out_q, out_r) = tail[..n].as_chunks_mut::<4>();
    for (out, q) in out_q.iter_mut().zip(in_q) {
        let d = read_dbyte_quad(q);
        let s0 = u64::from(d[0]).wrapping_add(add);
        let s1 = u64::from(d[1]).wrapping_add(add);
        let s2 = u64::from(d[2]).wrapping_add(add);
        let s3 = u64::from(d[3]).wrapping_add(add);
        let p01 = s0.wrapping_add(s1);
        let p23 = s2.wrapping_add(s3);
        let r1 = run.wrapping_add(p01);
        out[0] = run.wrapping_add(s0) as i64;
        out[1] = r1 as i64;
        out[2] = r1.wrapping_add(s2) as i64;
        run = run.wrapping_add(p01.wrapping_add(p23));
        out[3] = run as i64;
    }
    for (out, c) in out_r.iter_mut().zip(in_r) {
        run = run.wrapping_add(u64::from(read_dbyte_one(c)).wrapping_add(add));
        *out = run as i64;
    }
}

#[inline]
pub(super) fn dbyte_prefix_u32(words: &[u8], b: u8, run: u32, add: u32, dst: &mut [u32]) -> u32 {
    match b {
        1 => dbyte_prefix_u32_w::<1>(words, run, add, dst),
        2 => dbyte_prefix_u32_w::<2>(words, run, add, dst),
        3 => dbyte_prefix_u32_w::<3>(words, run, add, dst),
        _ => dbyte_prefix_u32_w::<4>(words, run, add, dst),
    }
}

fn dbyte_prefix_i64(words: &[u8], b: u8, first: i64, add: i64, dst: &mut [i64]) {
    let Some((head, tail)) = dst.split_first_mut() else {
        return;
    };
    *head = first;
    let rest = &words[usize::from(b)..];
    let (run, add_u) = (first as u64, add as u64);
    match b {
        1 => dbyte_prefix_i64_w::<1>(rest, run, add_u, tail),
        2 => dbyte_prefix_i64_w::<2>(rest, run, add_u, tail),
        3 => dbyte_prefix_i64_w::<3>(rest, run, add_u, tail),
        _ => dbyte_prefix_i64_w::<4>(rest, run, add_u, tail),
    }
}

#[inline]
fn delta_block(
    nd: &CcNode<'_>,
    words: &[u8],
    chk: &[u8],
    b: u32,
    dst: &mut [i64],
) -> Result<(), SiftError> {
    let first = if b > 0 {
        read_i64_le(chk, ((b - 1) as usize) * 8)?
    } else {
        nd.base
    };
    let blk_off = (b as usize) * 32 * usize::from(nd.w) * 4;
    unpack32_bytes_delta_i64(&words[blk_off..], u32::from(nd.w), first, nd.mind, dst);
    Ok(())
}

fn dbyte_block(nd: &CcNode<'_>, b: u32, run: &mut [i64]) -> Result<(), SiftError> {
    let bw = usize::from(nd.b);
    let words = nd.words_slice()?;
    let start = ((b * CC_DBYTE_BLOCK) as usize) * bw;
    let first = if b > 0 {
        read_i64_le(nd.chk_slice()?, ((b - 1) as usize) * 8)?
    } else {
        nd.base
    };
    dbyte_prefix_i64(&words[start..], nd.b, first, nd.mind, run);
    Ok(())
}

fn bss_range(nd: &CcNode<'_>, s: u32, dst: &mut [i64]) -> Result<(), SiftError> {
    let words = nd.words_slice()?;
    let n = nd.n as usize;
    let start = s as usize;
    let len = dst.len();
    dst.fill(0);
    for plane_idx in 0..usize::from(nd.b) {
        let plane = &words[plane_idx * n + start..plane_idx * n + start + len];
        let shift = 8 * plane_idx;
        for (d, &byte) in dst.iter_mut().zip(plane.iter()) {
            *d = ((*d as u64) | (u64::from(byte) << shift)) as i64;
        }
    }
    let base = nd.base as u64;
    for d in dst.iter_mut() {
        *d = base.wrapping_add(*d as u64) as i64;
    }
    Ok(())
}

fn bss_decode_u32(nd: &CcNode<'_>, off: u32, dst: &mut [u32]) -> Result<(), SiftError> {
    let words = nd.words_slice()?;
    let n = nd.n as usize;
    let nb = usize::from(nd.b.min(4));
    dst[..n].fill(0);
    for plane_idx in 0..nb {
        let plane = &words[plane_idx * n..plane_idx * n + n];
        let shift = 8 * plane_idx;
        for (d, &byte) in dst[..n].iter_mut().zip(plane.iter()) {
            *d |= u32::from(byte) << shift;
        }
    }
    if off != 0 {
        for d in &mut dst[..n] {
            *d = d.wrapping_add(off);
        }
    }
    Ok(())
}

fn bss_get(nd: &CcNode<'_>, i: u32) -> Result<i64, SiftError> {
    let words = nd.words_slice()?;
    let n = nd.n as usize;
    let idx = i as usize;
    let mut x = 0u64;
    for plane_idx in 0..usize::from(nd.b) {
        x |= u64::from(words[plane_idx * n + idx]) << (8 * plane_idx);
    }
    Ok((nd.base as u64).wrapping_add(x) as i64)
}

#[inline]
fn small_buf<'a, T: Copy>(
    stack: &'a mut [T; 64],
    heap: &'a mut Vec<T>,
    len: usize,
    zero: T,
) -> &'a mut [T] {
    if len <= stack.len() {
        &mut stack[..len]
    } else {
        heap.resize(len, zero);
        &mut heap[..len]
    }
}

pub(crate) fn nd_u32(nd: &CcNode<'_>, sub: i64, dst: &mut [u32]) -> Result<(), SiftError> {
    let n = nd.n as usize;
    let off = (nd.base as u64).wrapping_sub(sub as u64) as u32;
    match nd.tag {
        CcTag::Const => {
            dst[..n].fill(off);
        }
        CcTag::ForBit => {
            unpack32_bytes_u32(nd.words_slice()?, u32::from(nd.w), off, &mut dst[..n]);
        }
        CcTag::ForByte => {
            forbyte_u32(nd.words_slice()?, nd.b, n, off, dst);
        }
        CcTag::Delta => {
            unpack32_bytes_delta_u32(
                nd.words_slice()?,
                u32::from(nd.w),
                off,
                nd.mind as u32,
                &mut dst[..n],
            );
        }
        CcTag::Rle => {
            let nruns = nd.nruns as usize;
            let (mut srv, mut srl) = ([0u32; 64], [0u32; 64]);
            let (mut hrv, mut hrl) = (Vec::new(), Vec::new());
            let rv = small_buf(&mut srv, &mut hrv, nruns, 0u32);
            let rl = small_buf(&mut srl, &mut hrl, nruns, 0u32);
            nd_u32(nd.child_a()?, sub, rv)?;
            for (slot, win) in rl.iter_mut().zip(nd.rstart.windows(2)) {
                *slot = win[1] - win[0];
            }
            rle_expand32(rv, rl, &mut dst[..n]);
        }
        CcTag::Dict => {
            let d = nd.d as usize;
            let (mut sdv, mut hdv) = ([0u32; 64], Vec::new());
            let dv = small_buf(&mut sdv, &mut hdv, d, 0u32);
            let s = sub as u64;
            for (slot, &val) in dv.iter_mut().zip(nd.dict.iter()) {
                *slot = (val as u64).wrapping_sub(s) as u32;
            }
            nd_u32(nd.child_b()?, 0, &mut dst[..n])?;
            if n > 0 {
                if d == 0 {
                    return Err(corrupt("dictionary code out of range"));
                }
                let max_code = dst[..n].iter().copied().max().unwrap_or(0);
                if (max_code as usize) >= d {
                    return Err(corrupt("dictionary code out of range"));
                }
                if d <= 64 {
                    for slot in &mut dst[..n] {
                        *slot = sdv[(*slot as usize) & 63];
                    }
                } else {
                    for slot in &mut dst[..n] {
                        *slot = hdv[*slot as usize];
                    }
                }
            }
        }
        CcTag::Scale => {
            nd_u32(nd.child_a()?, 0, dst)?;
            scale32(&mut dst[..n], off, nd.mind as u32);
        }
        CcTag::DeltaByte => {
            let words = nd.words_slice()?;
            dst[0] = off;
            dbyte_prefix_u32(
                &words[usize::from(nd.b)..],
                nd.b,
                off,
                nd.mind as u32,
                &mut dst[1..n],
            );
        }
        CcTag::Bss => {
            bss_decode_u32(nd, off, dst)?;
        }
        CcTag::Wrap => {
            nd_u32(nd.child_a()?, sub, dst)?;
        }
        CcTag::Alp => {
            let mut tmp = vec![0i64; n];
            nd_i64(nd, &mut tmp)?;
            let s = sub as u64;
            for (d, &v) in dst[..n].iter_mut().zip(tmp.iter()) {
                *d = (v as u64).wrapping_sub(s) as u32;
            }
        }
    }
    Ok(())
}

pub(crate) fn nd_i64(nd: &CcNode<'_>, dst: &mut [i64]) -> Result<(), SiftError> {
    let n = nd.n as usize;
    match nd.tag {
        CcTag::Const => {
            dst[..n].fill(nd.base);
        }
        CcTag::ForBit => {
            unpack32_bytes_i64(nd.words_slice()?, u32::from(nd.w), nd.base, &mut dst[..n]);
        }
        CcTag::ForByte => {
            forbyte_i64(nd.words_slice()?, nd.b, n, nd.base, dst);
        }
        CcTag::Delta => {
            unpack32_bytes_delta_i64(
                nd.words_slice()?,
                u32::from(nd.w),
                nd.base,
                nd.mind,
                &mut dst[..n],
            );
        }
        CcTag::Rle => {
            let nruns = nd.nruns as usize;
            let mut stack_rv = [0i64; 64];
            let mut heap_rv = Vec::new();
            let rv: &mut [i64] = if nruns <= stack_rv.len() {
                &mut stack_rv[..nruns]
            } else {
                heap_rv.resize(nruns, 0i64);
                &mut heap_rv[..nruns]
            };
            nd_i64(nd.child_a()?, rv)?;
            for (&val, win) in rv.iter().zip(nd.rstart.windows(2)) {
                dst[win[0] as usize..win[1] as usize].fill(val);
            }
        }
        CcTag::Dict => {
            let dict = &nd.dict;
            let cb = nd.child_b()?.unwrap_node();
            if cb.tag == CcTag::ForByte && cb.base == 0 && (cb.b == 1 || cb.b == 2) {
                let words = cb.words_slice()?;
                if cb.b == 1 {
                    for (d, &c) in dst[..n].iter_mut().zip(words[..n].iter()) {
                        let Some(&val) = dict.get(usize::from(c)) else {
                            return Err(corrupt("dictionary code out of range"));
                        };
                        *d = val;
                    }
                } else {
                    for (d, chunk) in dst[..n].iter_mut().zip(words[..n * 2].chunks_exact(2)) {
                        let c = usize::from(u16::from_le_bytes([chunk[0], chunk[1]]));
                        let Some(&val) = dict.get(c) else {
                            return Err(corrupt("dictionary code out of range"));
                        };
                        *d = val;
                    }
                }
            } else {
                let mut codes = vec![0u32; n];
                nd_u32(cb, 0, &mut codes)?;
                for (d, &c) in dst[..n].iter_mut().zip(codes.iter()) {
                    let Some(&val) = dict.get(c as usize) else {
                        return Err(corrupt("dictionary code out of range"));
                    };
                    *d = val;
                }
            }
        }
        CcTag::Alp => decode_alp_full(nd, &mut dst[..n], alp_keys_f8, alp_keys_f4, |k| k)?,
        CcTag::Scale => {
            nd_i64(nd.child_a()?, dst)?;
            scale64(&mut dst[..n], nd.base, nd.mind);
        }
        CcTag::DeltaByte => {
            dbyte_prefix_i64(nd.words_slice()?, nd.b, nd.base, nd.mind, &mut dst[..n]);
        }
        CcTag::Bss => {
            bss_range(nd, 0, &mut dst[..n])?;
        }
        CcTag::Wrap => {
            nd_i64(nd.child_a()?, dst)?;
        }
    }
    Ok(())
}

pub(super) fn nd_i64_head(nd: &CcNode<'_>, dst: &mut [i64]) -> Result<(), SiftError> {
    match nd.tag {
        CcTag::Const => {
            dst.fill(nd.base);
            Ok(())
        }
        CcTag::ForBit => {
            unpack32_bytes_i64(nd.words_slice()?, u32::from(nd.w), nd.base, dst);
            Ok(())
        }
        CcTag::ForByte => {
            forbyte_i64(nd.words_slice()?, nd.b, dst.len(), nd.base, dst);
            Ok(())
        }
        CcTag::Delta => {
            unpack32_bytes_delta_i64(nd.words_slice()?, u32::from(nd.w), nd.base, nd.mind, dst);
            Ok(())
        }
        CcTag::DeltaByte => {
            dbyte_prefix_i64(nd.words_slice()?, nd.b, nd.base, nd.mind, dst);
            Ok(())
        }
        CcTag::Scale => {
            nd_i64_head(nd.child_a()?, dst)?;
            scale64(dst, nd.base, nd.mind);
            Ok(())
        }
        CcTag::Wrap => nd_i64_head(nd.child_a()?, dst),
        CcTag::Bss => bss_range(nd, 0, dst),
        CcTag::Rle | CcTag::Dict | CcTag::Alp => cc_node_range(nd, 0, dst),
    }
}

pub(super) fn nd_f8(nd: &CcNode<'_>, dst: &mut [f64]) -> Result<(), SiftError> {
    let n = nd.n as usize;
    match nd.tag {
        CcTag::Wrap => nd_f8(nd.child_a()?, dst),
        CcTag::Alp => {
            let f8_fn = if nd.dmin >= i64::from(i32::MIN) && nd.dmax <= i64::from(i32::MAX) {
                alp_f8_i32
            } else {
                alp_f8
            };
            decode_alp_full(nd, &mut dst[..n], f8_fn, alp_f4, f8_from_key)
        }
        _ => {
            let mut keys = vec![0i64; n];
            nd_i64(nd, &mut keys)?;
            f8_from_keys(&keys, &mut dst[..n]);
            Ok(())
        }
    }
}

#[inline]
pub(super) fn cc_alp_key(nd: &CcNode<'_>, d: i64) -> i64 {
    if nd.kind == CcKind::F8 {
        f8_key((d as f64) / P10_F8[usize::from(nd.e)])
    } else {
        f8_key(f64::from(((d as i32) as f32) / P10_F4[usize::from(nd.e)]))
    }
}

pub(super) fn nd_get(nd: &CcNode<'_>, i: u32) -> Result<i64, SiftError> {
    match nd.tag {
        CcTag::Const => Ok(nd.base),
        CcTag::ForBit => {
            let v = forbit_at(nd.words_slice()?, u32::from(nd.w), i);
            Ok((nd.base as u64).wrapping_add(u64::from(v)) as i64)
        }
        CcTag::ForByte => {
            let bw = usize::from(nd.b);
            let x = read_le_width(nd.words_slice()?, (i as usize) * bw, bw);
            Ok((nd.base as u64).wrapping_add(x) as i64)
        }
        CcTag::Delta => {
            let blk = i / 1024;
            let upto = i % 1024;
            let first = if blk > 0 {
                read_i64_le(nd.chk_slice()?, ((blk - 1) as usize) * 8)?
            } else {
                nd.base
            };
            if upto == 0 {
                return Ok(first);
            }
            let len = (upto + 1) as usize;
            let mut run = [0i64; 1024];
            let blk_off = (blk as usize) * 32 * usize::from(nd.w) * 4;
            unpack32_bytes_delta_i64(
                &nd.words_slice()?[blk_off..],
                u32::from(nd.w),
                first,
                nd.mind,
                &mut run[..len],
            );
            Ok(run[upto as usize])
        }
        CcTag::Rle => {
            let r = nd
                .rstart
                .partition_point(|&start| start <= i)
                .saturating_sub(1);
            nd_get(nd.child_a()?, r as u32)
        }
        CcTag::Dict => {
            let code = nd_get(nd.child_b()?, i)?;
            if code < 0 || code >= i64::from(nd.d) {
                return Err(corrupt("dictionary code out of range"));
            }
            Ok(nd.dict[code as usize])
        }
        CcTag::Alp => {
            let lo = nd.pos.partition_point(|&p| p < i);
            if lo < nd.pos.len() && nd.pos[lo] == i {
                return read_i64_le(nd.ekeys_slice()?, lo * 8);
            }
            Ok(cc_alp_key(nd, nd_get(nd.child_a()?, i)?))
        }
        CcTag::Scale => {
            let child = nd_get(nd.child_a()?, i)?;
            Ok((nd.base as u64).wrapping_add((nd.mind as u64).wrapping_mul(child as u64)) as i64)
        }
        CcTag::DeltaByte => {
            let b = i / CC_DBYTE_BLOCK;
            let upto = (i % CC_DBYTE_BLOCK) + 1;
            let mut run = [0i64; 1024];
            dbyte_block(nd, b, &mut run[..upto as usize])?;
            Ok(run[(upto - 1) as usize])
        }
        CcTag::Bss => bss_get(nd, i),
        CcTag::Wrap => nd_get(nd.child_a()?, i),
    }
}

pub(super) fn cc_node_range(nd: &CcNode<'_>, s: u32, dst: &mut [i64]) -> Result<(), SiftError> {
    let len = dst.len() as u32;
    match nd.tag {
        CcTag::Const => {
            dst.fill(nd.base);
            Ok(())
        }
        CcTag::ForBit => {
            forbit_range_i64(nd.words_slice()?, u32::from(nd.w), nd.base, s, dst);
            Ok(())
        }
        CcTag::ForByte => {
            let bw = usize::from(nd.b);
            let words = nd.words_slice()?;
            forbyte_i64(&words[(s as usize) * bw..], nd.b, dst.len(), nd.base, dst);
            Ok(())
        }
        CcTag::Delta => {
            let words = nd.words_slice()?;
            let chk = nd.chk_slice()?;
            let mut i = 0u32;
            let mut run = [0i64; 1024];
            while i < len {
                let b = (s + i) / 1024;
                let lo = (s + i) % 1024;
                let blk_len = 1024u32.min(nd.n - b * 1024);
                let upto = blk_len.min(lo + len - i);
                let take = (upto - lo) as usize;
                if lo == 0 {
                    delta_block(nd, words, chk, b, &mut dst[i as usize..i as usize + take])?;
                } else {
                    delta_block(nd, words, chk, b, &mut run[..upto as usize])?;
                    dst[i as usize..i as usize + take]
                        .copy_from_slice(&run[lo as usize..lo as usize + take]);
                }
                i += upto - lo;
            }
            Ok(())
        }
        CcTag::DeltaByte => {
            let mut i = 0u32;
            let mut run = [0i64; 1024];
            while i < len {
                let b = (s + i) / CC_DBYTE_BLOCK;
                let lo = (s + i) % CC_DBYTE_BLOCK;
                let blk_len = CC_DBYTE_BLOCK.min(nd.n - b * CC_DBYTE_BLOCK);
                let upto = blk_len.min(lo + len - i);
                let take = (upto - lo) as usize;
                if lo == 0 {
                    dbyte_block(nd, b, &mut dst[i as usize..i as usize + take])?;
                } else {
                    dbyte_block(nd, b, &mut run[..upto as usize])?;
                    dst[i as usize..i as usize + take]
                        .copy_from_slice(&run[lo as usize..lo as usize + take]);
                }
                i += upto - lo;
            }
            Ok(())
        }
        CcTag::Rle => {
            let r0 = nd
                .rstart
                .partition_point(|&start| start <= s)
                .saturating_sub(1);
            let mut r1 = r0;
            while r1 + 1 < nd.nruns as usize && nd.rstart[r1 + 1] < s + len {
                r1 += 1;
            }
            let nr = r1 - r0 + 1;
            let mut stack_rv = [0i64; 64];
            let mut heap_rv = Vec::new();
            let rv: &mut [i64] = if nr <= stack_rv.len() {
                &mut stack_rv[..nr]
            } else {
                heap_rv.resize(nr, 0i64);
                &mut heap_rv[..nr]
            };
            cc_node_range(nd.child_a()?, r0 as u32, rv)?;
            let mut pos = 0usize;
            let end_row = s + len;
            for (&val, win) in rv.iter().zip(nd.rstart[r0..=r1 + 1].windows(2)) {
                let run_lo = win[0].max(s);
                let run_hi = win[1].min(end_row);
                let take = (run_hi - run_lo) as usize;
                dst[pos..pos + take].fill(val);
                pos += take;
            }
            Ok(())
        }
        CcTag::Dict => {
            let dict = &nd.dict;
            let mut codes = [0i64; 64];
            let mut off = 0usize;
            let total = dst.len();
            while off < total {
                let w = 64.min(total - off);
                cc_node_range(nd.child_b()?, s + off as u32, &mut codes[..w])?;
                for (d, &c) in dst[off..off + w].iter_mut().zip(codes[..w].iter()) {
                    let Ok(idx) = usize::try_from(c) else {
                        return Err(corrupt("dictionary code out of range"));
                    };
                    let Some(&val) = dict.get(idx) else {
                        return Err(corrupt("dictionary code out of range"));
                    };
                    *d = val;
                }
                off += w;
            }
            Ok(())
        }
        CcTag::Alp => {
            cc_node_range(nd.child_a()?, s, dst)?;
            let mut u = Vec::with_capacity(dst.len());
            let dmin_u = nd.dmin as u64;
            for &d in dst.iter() {
                u.push((d as u64).wrapping_sub(dmin_u) as u32);
            }
            if nd.kind == CcKind::F8 {
                alp_keys_f8(dst, &u, nd.dmin, usize::from(nd.e));
            } else {
                alp_keys_f4(dst, &u, nd.dmin, usize::from(nd.e));
            }
            let ekeys = nd.ekeys_slice()?;
            let mut lo = nd.pos.partition_point(|&p| p < s);
            while lo < nd.pos.len() && nd.pos[lo] < s + len {
                dst[(nd.pos[lo] - s) as usize] = read_i64_le(ekeys, lo * 8)?;
                lo += 1;
            }
            Ok(())
        }
        CcTag::Scale => {
            cc_node_range(nd.child_a()?, s, dst)?;
            scale64(dst, nd.base, nd.mind);
            Ok(())
        }
        CcTag::Bss => bss_range(nd, s, dst),
        CcTag::Wrap => cc_node_range(nd.child_a()?, s, dst),
    }
}

pub(super) fn nd_has_delta(nd: &CcNode<'_>) -> bool {
    if nd.tag == CcTag::Delta || nd.tag == CcTag::DeltaByte {
        return true;
    }
    if let Some(a) = &nd.a
        && nd_has_delta(a)
    {
        return true;
    }
    if let Some(b) = &nd.b_child
        && nd_has_delta(b)
    {
        return true;
    }
    false
}

#[inline(always)]
fn gather_delta_blocks(
    idx: &[u32],
    dst: &mut [i64],
    mut decode_blk: impl FnMut(u32, &mut [i64]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let m = idx.len();
    let mut run = [0i64; 1024];
    let mut k = 0usize;
    while k < m {
        let b = idx[k] >> 10;
        let mut e = k;
        let mut upto = 0u32;
        while e < m && (idx[e] >> 10) == b {
            upto = upto.max((idx[e] & 1023) + 1);
            e += 1;
        }
        decode_blk(b, &mut run[..upto as usize])?;
        for (d, &row) in dst[k..e].iter_mut().zip(idx[k..e].iter()) {
            *d = run[(row & 1023) as usize];
        }
        k = e;
    }
    Ok(())
}

pub(super) fn nd_gather(nd: &CcNode<'_>, idx: &[u32], dst: &mut [i64]) -> Result<(), SiftError> {
    let m = idx.len();
    match nd.tag {
        CcTag::Const => {
            dst[..m].fill(nd.base);
            Ok(())
        }
        CcTag::ForBit => {
            let words = nd.words_slice()?;
            let w = u32::from(nd.w);
            let base = nd.base as u64;
            for (d, &row) in dst[..m].iter_mut().zip(idx.iter()) {
                let v = forbit_at(words, w, row);
                *d = base.wrapping_add(u64::from(v)) as i64;
            }
            Ok(())
        }
        CcTag::Delta => {
            let words = nd.words_slice()?;
            let chk = nd.chk_slice()?;
            gather_delta_blocks(idx, dst, |b, buf| delta_block(nd, words, chk, b, buf))
        }
        CcTag::DeltaByte => gather_delta_blocks(idx, dst, |b, buf| dbyte_block(nd, b, buf)),
        CcTag::Wrap => nd_gather(nd.child_a()?, idx, dst),
        CcTag::Scale => {
            nd_gather(nd.child_a()?, idx, dst)?;
            scale64(&mut dst[..m], nd.base, nd.mind);
            Ok(())
        }
        CcTag::Dict => {
            nd_gather(nd.child_b()?, idx, dst)?;
            for v in &mut dst[..m] {
                if *v < 0 || *v >= i64::from(nd.d) {
                    return Err(corrupt("dictionary code out of range"));
                }
                *v = nd.dict[*v as usize];
            }
            Ok(())
        }
        _ => {
            for (d, &row) in dst[..m].iter_mut().zip(idx.iter()) {
                *d = nd_get(nd, row)?;
            }
            Ok(())
        }
    }
}

pub(super) fn nd_order(nd: &CcNode<'_>) -> CcOrder {
    match nd.tag {
        CcTag::ForBit => CcOrder::FastRange,
        CcTag::Delta => {
            if nd.mind >= 0 {
                CcOrder::Ascending
            } else if nd.w < 32 && i128::from(nd.mind) + i128::from((1u64 << nd.w) - 1) <= 0 {
                CcOrder::Descending
            } else {
                CcOrder::FastRange
            }
        }
        CcTag::DeltaByte => {
            if nd.mind >= 0 {
                CcOrder::Ascending
            } else if i128::from(nd.mind) + i128::from((1u64 << (8 * u32::from(nd.b))) - 1) <= 0 {
                CcOrder::Descending
            } else {
                CcOrder::FastRange
            }
        }
        CcTag::Wrap | CcTag::Rle => nd.a.as_deref().map_or(CcOrder::Unordered, nd_order),
        CcTag::Dict => nd.b_child.as_deref().map_or(CcOrder::Unordered, nd_order),
        CcTag::Scale => {
            let o = nd.a.as_deref().map_or(CcOrder::Unordered, nd_order);
            if nd.mind > 0 {
                o
            } else {
                match o {
                    CcOrder::Ascending => CcOrder::Descending,
                    CcOrder::Descending => CcOrder::Ascending,
                    other => other,
                }
            }
        }
        _ => CcOrder::Unordered,
    }
}

fn decode_alp_full<T>(
    nd: &CcNode<'_>,
    dst: &mut [T],
    f8: fn(&mut [T], &[u32], i64, usize),
    f4: fn(&mut [T], &[u32], i64, usize),
    exc_map: fn(i64) -> T,
) -> Result<(), SiftError> {
    let n = dst.len();
    let mut stack_dg = [0u32; 1024];
    let mut heap_dg = Vec::new();
    let dg: &mut [u32] = if n <= stack_dg.len() {
        &mut stack_dg[..n]
    } else {
        heap_dg.resize(n, 0u32);
        &mut heap_dg[..n]
    };
    nd_u32(nd.child_a()?, nd.dmin, dg)?;
    if nd.kind == CcKind::F8 {
        f8(dst, dg, nd.dmin, usize::from(nd.e));
    } else {
        f4(dst, dg, nd.dmin, usize::from(nd.e));
    }
    if !nd.pos.is_empty() {
        let ekeys = nd.ekeys_slice()?;
        for (k, &p) in nd.pos.iter().enumerate() {
            dst[p as usize] = exc_map(read_i64_le(ekeys, k * 8)?);
        }
    }
    Ok(())
}
