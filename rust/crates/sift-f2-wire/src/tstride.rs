//! Format 2 granule time-stride (`SEC_GRANULE_TSTRIDE`) bit-packed codec.

use crate::abi_consts::derived_cube::SIFT_GRANULE_STRIDES;
use crate::abi_consts::preagg_scope::SIFT_TSTRIDE_ROWS;
use crate::meas_mask::{get_varint, put_varint_vec};

const TSTRIDE_HAS_EMPTY: u8 = 1;

/// Pure-Rust representation of `SiftTimeStride` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TimeStride {
    pub time_min: i64,
    pub time_max: i64,
}

#[inline]
const fn zig64(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
const fn unzig64(v: u64) -> i64 {
    ((v >> 1) ^ 0u64.wrapping_sub(v & 1)) as i64
}

#[inline]
const fn bit_width(v: u64) -> u32 {
    if v == 0 { 0 } else { 64 - v.leading_zeros() }
}

#[inline]
const fn gcd64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

#[inline]
const fn bits_bytes(nvalues: u64, width: u32) -> usize {
    (nvalues * (width as u64)).div_ceil(8) as usize
}

fn bits_put(buf: &mut [u8], pos: &mut u64, mut v: u64, mut width: u32) {
    while width > 0 {
        let at = (*pos & 7) as u32;
        let take = width.min(8 - at);
        let mask = (1u32 << take) - 1;
        buf[(*pos >> 3) as usize] |= (((v as u32) & mask) << at) as u8;
        v >>= take;
        width -= take;
        *pos += u64::from(take);
    }
}

fn bits_get(buf: &[u8], pos: &mut u64, mut width: u32) -> u64 {
    let (mut v, mut got) = (0u64, 0u32);
    while width > 0 {
        let at = (*pos & 7) as u32;
        let take = width.min(8 - at);
        let mask = ((1u32 << take) - 1) as u8;
        v |= u64::from((buf[(*pos >> 3) as usize] >> at) & mask) << got;
        got += take;
        width -= take;
        *pos += u64::from(take);
    }
    v
}

pub fn build_tstrides(times: &[i64], nulls: Option<&[u8]>, out: &mut [TimeStride]) -> u32 {
    let nrows = times.len() as u32;
    if nrows == 0 {
        return 0;
    }
    let ns = nrows.div_ceil(SIFT_TSTRIDE_ROWS as u32);
    for (s, dst) in out.iter_mut().enumerate().take(ns as usize) {
        let mut t = TimeStride {
            time_min: i64::MAX,
            time_max: i64::MIN,
        };
        let start = s * (SIFT_TSTRIDE_ROWS as usize);
        let end = (nrows as usize).min((s + 1) * (SIFT_TSTRIDE_ROWS as usize));
        for i in start..end {
            if nulls.is_some_and(|n| n[i] != 0) {
                continue;
            }
            let v = times[i];
            if v < t.time_min {
                t.time_min = v;
            }
            if v > t.time_max {
                t.time_max = v;
            }
        }
        *dst = t;
    }
    ns
}

pub fn encode_tstride_block(out: &mut Vec<u8>, st: &[TimeStride]) {
    let n = st.len().min(SIFT_GRANULE_STRIDES);
    let mut m = [0i64; SIFT_GRANULE_STRIDES];
    let mut d = [0u64; SIFT_GRANULE_STRIDES];
    let mut sp = [0u64; SIFT_GRANULE_STRIDES];
    let mut mask = [0u8; SIFT_GRANULE_STRIDES / 8];
    let mut has_empty = false;
    for i in 0..n {
        let empty = st[i].time_min > st[i].time_max;
        if empty {
            mask[i / 8] |= 1 << (i % 8);
            has_empty = true;
            m[i] = if i == 0 { 0 } else { m[i - 1] };
            sp[i] = 0;
        } else {
            m[i] = st[i].time_min;
            sp[i] = (st[i].time_max as u64).wrapping_sub(st[i].time_min as u64);
        }
    }
    let mut base = 0i64;
    for i in 1..n {
        d[i] = (m[i] as u64).wrapping_sub(m[i - 1] as u64);
        if i == 1 || (d[i] as i64) < base {
            base = d[i] as i64;
        }
    }
    let (mut unit, mut maxd, mut maxs) = (0u64, 0u64, 0u64);
    for dv in d.iter_mut().take(n).skip(1) {
        *dv = dv.wrapping_sub(base as u64);
        unit = gcd64(unit, *dv);
        maxd = maxd.max(*dv);
    }
    for &sv in sp.iter().take(n) {
        unit = gcd64(unit, sv);
        maxs = maxs.max(sv);
    }
    unit = unit.max(1);
    let wd = bit_width(maxd / unit);
    let ws = bit_width(maxs / unit);
    put_varint_vec(out, n as u64);
    out.push(if has_empty { TSTRIDE_HAS_EMPTY } else { 0 });
    if has_empty {
        out.extend_from_slice(&mask[..n.div_ceil(8)]);
    }
    out.push(wd as u8);
    out.push(ws as u8);
    put_varint_vec(out, zig64(m[0]));
    put_varint_vec(out, zig64(base));
    put_varint_vec(out, unit);
    let mut bits = vec![0u8; bits_bytes(n as u64, wd) + bits_bytes(n as u64, ws) + 1];
    let mut pos = 0u64;
    for &dv in d.iter().take(n).skip(1) {
        bits_put(&mut bits, &mut pos, dv / unit, wd);
    }
    pos = (pos + 7) & !7;
    for &sv in sp.iter().take(n) {
        bits_put(&mut bits, &mut pos, sv / unit, ws);
    }
    out.extend_from_slice(&bits[..pos.div_ceil(8) as usize]);
}

pub fn encode_tstride_section(granule_strides: &[&[TimeStride]]) -> Vec<u8> {
    let ng = granule_strides.len();
    let mut body: Vec<u8> = Vec::new();
    let mut offs: Vec<u32> = Vec::with_capacity(ng + 1);
    for st in granule_strides {
        offs.push(body.len() as u32);
        if !st.is_empty() {
            encode_tstride_block(&mut body, st);
        }
    }
    let data_len = body.len() as u32;
    offs.push(data_len);
    let mut sec = Vec::with_capacity(8 + offs.len() * 4 + body.len() + 16);
    sec.extend_from_slice(&(ng as u32).to_le_bytes());
    sec.extend_from_slice(&data_len.to_le_bytes());
    for o in offs {
        sec.extend_from_slice(&o.to_le_bytes());
    }
    while sec.len() % 8 != 0 {
        sec.push(0);
    }
    sec.extend_from_slice(&body);
    while sec.len() % 8 != 0 {
        sec.push(0);
    }
    sec
}

pub fn decode_tstride_block(src: &[u8], out: &mut [TimeStride]) -> Option<u32> {
    let mut off = 0usize;
    let (n_u64, adv) = get_varint(src).ok()?;
    off += adv;
    if off >= src.len() {
        return None;
    }
    let flags = src[off];
    off += 1;
    let n = n_u64 as usize;
    if n == 0 || n > SIFT_GRANULE_STRIDES || (flags & !TSTRIDE_HAS_EMPTY) != 0 {
        return None;
    }
    let mut mask = [0u8; SIFT_GRANULE_STRIDES / 8];
    if (flags & TSTRIDE_HAS_EMPTY) != 0 {
        let mlen = n.div_ceil(8);
        if off + mlen > src.len() {
            return None;
        }
        mask[..mlen].copy_from_slice(&src[off..off + mlen]);
        off += mlen;
    }
    if off + 2 > src.len() {
        return None;
    }
    let (wd, ws) = (u32::from(src[off]), u32::from(src[off + 1]));
    off += 2;
    let (m0_zig, adv) = get_varint(&src[off..]).ok()?;
    off += adv;
    let (base_zig, adv) = get_varint(&src[off..]).ok()?;
    off += adv;
    let (unit, adv) = get_varint(&src[off..]).ok()?;
    off += adv;
    let mut cur = unzig64(m0_zig);
    let base = unzig64(base_zig);
    if wd > 64 || ws > 64 || unit == 0 || (n == 1 && wd != 0) {
        return None;
    }
    let need = bits_bytes((n - 1) as u64, wd) + bits_bytes(n as u64, ws);
    if src.len() - off != need {
        return None;
    }
    let bits = &src[off..];
    let mut pos = 0u64;
    for (i, slot) in out.iter_mut().enumerate().take(n) {
        if i > 0 {
            let delta = bits_get(bits, &mut pos, wd).wrapping_mul(unit);
            cur = (cur as u64).wrapping_add(base as u64).wrapping_add(delta) as i64;
        }
        slot.time_min = cur;
    }
    pos = (pos + 7) & !7;
    for i in 0..n {
        let span = bits_get(bits, &mut pos, ws).wrapping_mul(unit);
        if ((mask[i / 8] >> (i % 8)) & 1) != 0 {
            if span != 0 {
                return None;
            }
            out[i] = TimeStride {
                time_min: i64::MAX,
                time_max: i64::MIN,
            };
            continue;
        }
        out[i].time_max = (out[i].time_min as u64).wrapping_add(span) as i64;
        if out[i].time_max < out[i].time_min {
            return None;
        }
    }
    Some(n as u32)
}

pub fn decode_tstride_section(bytes: &[u8], gidx: u32, out: &mut [TimeStride]) -> Option<u32> {
    if bytes.len() < 8 {
        return None;
    }
    let ng = sift_abi::bytes::u32_at(bytes, 0);
    let data_len = sift_abi::bytes::u32_at(bytes, 4);
    let data_off = (8u64 + (u64::from(ng) + 1) * 4).div_ceil(8) * 8;
    let aligned_data = u64::from(data_len).div_ceil(8) * 8;
    if gidx >= ng || (bytes.len() as u64) != data_off.saturating_add(aligned_data) {
        return None;
    }
    let off_a = 8 + (gidx as usize) * 4;
    let a = sift_abi::bytes::u32_at(bytes, off_a);
    let b = sift_abi::bytes::u32_at(bytes, off_a + 4);
    if a > b || b > data_len {
        return None;
    }
    if a == b {
        return Some(0);
    }
    let start = (data_off as usize) + (a as usize);
    let end = (data_off as usize) + (b as usize);
    decode_tstride_block(&bytes[start..end], out)
}
