//! LEB128 varints and zigzag (`src/core/varint.h`).

use alloc::vec::Vec;

/// Longest encoding of a `u64`.
pub const VARINT_MAX_BYTES: usize = 10;

/// Bytes `put_varint` writes for `x`.
#[inline]
pub const fn varint_len(mut x: u64) -> usize {
    let mut n = 1;
    while x >= 0x80 {
        x >>= 7;
        n += 1;
    }
    n
}

/// Writes `x` at the start of `dst` and returns the bytes written.
#[inline]
pub fn write_varint(dst: &mut [u8], mut x: u64) -> usize {
    let mut i = 0;
    while x >= 0x80 {
        dst[i] = (x as u8) | 0x80;
        x >>= 7;
        i += 1;
    }
    dst[i] = x as u8;
    i + 1
}

/// Appends `x` to `out`.
#[inline]
pub fn put_varint(out: &mut Vec<u8>, x: u64) {
    if x < 0x80 {
        out.push(x as u8);
        return;
    }
    let mut buf = [0u8; VARINT_MAX_BYTES];
    let n = write_varint(&mut buf, x);
    out.extend_from_slice(&buf[..n]);
}

/// Reads at most `maxshift` payload bits into a u64, rejecting truncation and overflow.
#[inline]
pub fn get_varint_upto(src: &[u8], maxshift: u32) -> Option<(u64, usize)> {
    let mut x = 0u64;
    let bits = maxshift.min(u64::BITS);
    for (i, &b) in src.iter().take(bits.div_ceil(7) as usize).enumerate() {
        let shift = 7 * i as u32;
        let payload = b & 0x7f;
        if payload >> (bits - shift).min(7) != 0 {
            return None;
        }
        x |= u64::from(payload) << shift;
        if b & 0x80 == 0 {
            return Some((x, i + 1));
        }
    }
    None
}

/// Reads a 32-bit LEB128 varint (at most 5 bytes, value <= `u32::MAX`).
#[inline]
pub fn get_varint_u32(src: &[u8]) -> Option<(u32, usize)> {
    let (v, used) = get_varint_upto(src, 32)?;
    let v32 = u32::try_from(v).ok()?;
    Some((v32, used))
}

/// Decodes one unsigned LEB128 `u64` from `buf[*pos..]`, advancing `*pos` on success.
#[inline]
pub fn read_varint_u64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let (v, used) = get_varint_upto(buf.get(*pos..)?, 64)?;
    *pos += used;
    Some(v)
}

#[inline]
pub const fn zigzag(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
pub const fn unzigzag(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}

/// Appends zigzag-encoded signed `v` to `buf`.
#[inline]
pub fn put_svarint(buf: &mut Vec<u8>, v: i64) {
    put_varint(buf, zigzag(v));
}

/// Decodes one zigzag-encoded signed `i64` from `buf[*pos..]`, advancing `*pos` on success.
#[inline]
pub fn read_svarint(buf: &[u8], pos: &mut usize) -> Option<i64> {
    read_varint_u64(buf, pos).map(unzigzag)
}
