#![forbid(unsafe_code)]

//! Format 1 version vector codecs and XID stamp arithmetic.

use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::pg::INVALID_XID;
use sift_abi::xid::xid_follows;
use sift_abi::xid::xid_is_normal;
use sift_codec::kernels::bits_of;
const SIFT_CVER_CONST: u8 = 0;
const SIFT_CVER_DELTA: u8 = 1;
const MAX_BITS: u32 = 33;

pub const SIFT_XSTAMP_OPEN_MAX: usize = 64;

/// Encodes `vals` (`vals.len() >= 1`) into a Format 1 version vector byte buffer.
#[must_use]
pub fn cver_encode(vals: &[u32]) -> Vec<u8> {
    if vals.is_empty() {
        return Vec::new();
    }
    let first = vals[0];
    if vals[1..].iter().all(|&x| x == first) {
        let mut buf = Vec::with_capacity(5);
        buf.push(SIFT_CVER_CONST);
        buf.extend_from_slice(&first.to_le_bytes());
        return buf;
    }
    let mut mind = i64::from(vals[1]) - i64::from(vals[0]);
    for i in 2..vals.len() {
        mind = mind.min(i64::from(vals[i]) - i64::from(vals[i - 1]));
    }
    let mut maxres = 0u64;
    for i in 1..vals.len() {
        let res = (i64::from(vals[i]) - i64::from(vals[i - 1]) - mind) as u64;
        maxres = maxres.max(res);
    }
    let bits = bits_of(maxres);
    let nbytes = (((vals.len() as u64 - 1) * u64::from(bits)).div_ceil(8)) as usize;
    let mut buf = Vec::with_capacity(14 + nbytes);
    buf.push(SIFT_CVER_DELTA);
    buf.extend_from_slice(&first.to_le_bytes());
    buf.extend_from_slice(&mind.to_le_bytes());
    buf.push(bits as u8);
    if bits > 0 {
        let mut acc = 0u64;
        let mut nacc = 0u32;
        for i in 1..vals.len() {
            let res = (i64::from(vals[i]) - i64::from(vals[i - 1]) - mind) as u64;
            acc |= res << nacc;
            nacc += bits;
            while nacc >= 8 {
                buf.push((acc & 0xFF) as u8);
                acc >>= 8;
                nacc -= 8;
            }
        }
        if nacc > 0 {
            buf.push((acc & 0xFF) as u8);
        }
    }
    buf
}

/// Decodes a Format 1 version vector `raw` of exact length into `dst`.
#[must_use]
pub fn cver_decode(raw: &[u8], dst: &mut [u32]) -> bool {
    if raw.len() < 5 || dst.is_empty() {
        return false;
    }
    if raw[0] == SIFT_CVER_CONST {
        if raw.len() != 5 {
            return false;
        }
        let x = u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]);
        dst.fill(x);
        return true;
    }
    if raw[0] != SIFT_CVER_DELTA || raw.len() < 14 {
        return false;
    }
    dst[0] = u32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]);
    let mind = i64::from_le_bytes([
        raw[5], raw[6], raw[7], raw[8], raw[9], raw[10], raw[11], raw[12],
    ]);
    let bits = u32::from(raw[13]);
    let mut pos = 14usize;
    let expect = pos + (((dst.len() as u64 - 1) * u64::from(bits)).div_ceil(8)) as usize;
    if bits > MAX_BITS || raw.len() != expect {
        return false;
    }
    let mask = if bits == 0 { 0u64 } else { (1u64 << bits) - 1 };
    let mut acc = 0u64;
    let mut nacc = 0u32;
    for i in 1..dst.len() {
        if nacc < bits {
            let need = (bits - nacc).div_ceil(8) as usize;
            for &b in &raw[pos..pos + need] {
                acc |= u64::from(b) << nacc;
                nacc += 8;
            }
            pos += need;
        }
        let x = i64::from(dst[i - 1])
            .wrapping_add(mind)
            .wrapping_add((acc & mask) as i64);
        if x < 0 || x > i64::from(u32::MAX) {
            return false;
        }
        dst[i] = x as u32;
        acc >>= bits;
        nacc -= bits;
    }
    true
}

/// Safe representation of a Format 1 XID stamp (`SiftXStamp`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct XStamp {
    pub next: u32,
    pub base: u32,
    pub open: u64,
}

#[inline]
const fn xid_advance(mut x: u32) -> u32 {
    x = x.wrapping_add(1);
    if x < FIRST_NORMAL_XID {
        FIRST_NORMAL_XID
    } else {
        x
    }
}

fn xid_gap(hi: u32, mut lo: u32) -> Option<u32> {
    for d in 0..(SIFT_XSTAMP_OPEN_MAX as u32) {
        if lo == hi {
            return Some(d);
        }
        lo = xid_advance(lo);
    }
    None
}

fn open_rebase(open: &mut u64, from: u32, base: u32) -> bool {
    if *open == 0 {
        return true;
    }
    let Some(d) = xid_gap(base, from) else {
        return false;
    };
    let shifted = *open << d;
    if (shifted >> d) != *open {
        return false;
    }
    *open = shifted;
    true
}

/// Records an in-progress inserter XID into `xids[..*n]`, returning `false` if full.
pub fn xwait_note(xids: &mut [u32; SIFT_XSTAMP_OPEN_MAX], n: &mut usize, x: u32) -> bool {
    if xids[..*n].contains(&x) {
        return true;
    }
    if *n >= SIFT_XSTAMP_OPEN_MAX {
        return false;
    }
    xids[*n] = x;
    *n += 1;
    true
}

/// Packs `(top, open_xids)` into an [`XStamp`] (`sift_xstamp_pack`).
#[must_use]
pub fn xstamp_pack(top: u32, xs: &[u32]) -> XStamp {
    let empty = XStamp {
        next: INVALID_XID,
        base: INVALID_XID,
        open: 0,
    };
    if !xid_is_normal(top) {
        return empty;
    }
    let mut base = INVALID_XID;
    for &x in xs {
        if base == INVALID_XID || xid_follows(x, base) {
            base = x;
        }
    }
    let mut open = 0u64;
    for &x in xs {
        let Some(d) = xid_gap(base, x) else {
            return empty;
        };
        open |= 1u64 << d;
    }
    XStamp {
        next: xid_advance(top),
        base,
        open,
    }
}

/// Unions `b` into `a` in place (`sift_xstamp_union`).
pub fn xstamp_union(a: &mut XStamp, b: XStamp) -> bool {
    if !xid_is_normal(a.next) || !xid_is_normal(b.next) {
        return false;
    }
    let mut bo = b.open;
    let base = if bo == 0 {
        a.base
    } else if a.open == 0 || xid_follows(b.base, a.base) {
        b.base
    } else {
        a.base
    };
    if !open_rebase(&mut a.open, a.base, base) || !open_rebase(&mut bo, b.base, base) {
        a.next = INVALID_XID;
        return false;
    }
    a.open |= bo;
    a.base = if a.open == 0 { INVALID_XID } else { base };
    if xid_follows(b.next, a.next) {
        a.next = b.next;
    }
    true
}
