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
    let mut buf = [0u8; VARINT_MAX_BYTES];
    let n = write_varint(&mut buf, x);
    out.extend_from_slice(&buf[..n]);
}

/// Reads a varint of at most `maxshift / 7 + 1` bytes; `(value, bytes used)`, or `None` when it
/// runs past `src` or is longer (`sift_get_varint_upto`).
#[inline]
pub fn get_varint_upto(src: &[u8], maxshift: u32) -> Option<(u64, usize)> {
    let mut x = 0u64;
    for (i, &b) in src.iter().enumerate() {
        let shift = 7 * i as u32;
        if shift >= maxshift {
            break;
        }
        x |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            return Some((x, i + 1));
        }
    }
    None
}

#[inline]
pub const fn zigzag(v: i64) -> u64 {
    ((v as u64) << 1) ^ ((v >> 63) as u64)
}

#[inline]
pub const fn unzigzag(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}
