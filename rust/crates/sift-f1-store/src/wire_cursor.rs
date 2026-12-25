#![forbid(unsafe_code)]

//! Zero-copy bounds-checked wire cursor, LEB128 varint/zigzag, and FNV-1a.

use sift_abi::varint::put_varint;
use sift_abi::varint::unzigzag;
use sift_abi::varint::zigzag;
use sift_host::SiftError;

use crate::wire::corrupt_data;

/// Zero-copy bounds-checked little-endian wire cursor.
#[derive(Clone, Debug)]
pub struct WireCursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> WireCursor<'a> {
    #[inline]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Validates minimum length and leading little-endian magic word, returning a cursor
    /// positioned right after the 4-byte magic.
    pub fn open_with_magic(
        bytes: &'a [u8],
        min_len: usize,
        expected: u32,
        label: &str,
        is_index: bool,
    ) -> Result<Self, SiftError> {
        let mk = |msg: String| {
            if is_index {
                SiftError::corrupt_index(msg)
            } else {
                SiftError::corrupt_data(msg)
            }
        };
        if bytes.len() < min_len {
            return Err(mk(format!("{label} header truncated")));
        }
        let mut c = Self::new(bytes);
        let magic = c.read_u32()?;
        if magic != expected {
            return Err(mk(format!(
                "invalid {label} magic 0x{magic:08x} (expected 0x{expected:08x})"
            )));
        }
        Ok(c)
    }

    #[inline]
    pub fn read_array<const N: usize>(&mut self) -> Result<[u8; N], SiftError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.read_bytes(N)?);
        Ok(out)
    }

    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    pub const fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    #[inline]
    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], SiftError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| corrupt_data("wire cursor offset overflow"))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| corrupt_data("truncated wire payload"))?;
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, SiftError> {
        Ok(self.read_bytes(1)?[0])
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, SiftError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, SiftError> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, SiftError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, SiftError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, SiftError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_i64(&mut self) -> Result<i64, SiftError> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, SiftError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64, SiftError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    #[inline]
    fn read_varint_impl(
        &mut self,
        max_bytes: usize,
        last_shift: u32,
        last_invalid_mask: u8,
        overflow_msg: &str,
        unterm_msg: &str,
    ) -> Result<u128, SiftError> {
        let mut out = 0u128;
        let mut shift = 0u32;
        for _ in 0..max_bytes {
            let b = self.read_u8()?;
            if shift == last_shift && (b & last_invalid_mask) != 0 {
                return Err(corrupt_data(overflow_msg));
            }
            out |= u128::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
        }
        Err(corrupt_data(unterm_msg))
    }

    #[inline]
    pub fn read_varint_u64(&mut self) -> Result<u64, SiftError> {
        self.read_varint_impl(
            10,
            63,
            0xFE,
            "u64 varint overflow",
            "unterminated u64 varint",
        )
        .map(|v| v as u64)
    }

    #[inline]
    pub fn read_varint_u128(&mut self) -> Result<u128, SiftError> {
        self.read_varint_impl(
            19,
            126,
            0xFC,
            "u128 varint overflow",
            "unterminated u128 varint",
        )
    }

    #[inline]
    pub fn read_zigzag_i64(&mut self) -> Result<i64, SiftError> {
        Ok(unzigzag(self.read_varint_u64()?))
    }

    #[inline]
    pub fn read_zigzag_i128(&mut self) -> Result<i128, SiftError> {
        Ok(unzigzag_i128(self.read_varint_u128()?))
    }

    #[inline]
    pub fn align(&mut self, a: usize) -> Result<(), SiftError> {
        let rem = self.pos % a;
        if rem != 0 {
            let _ = self.read_bytes(a - rem)?;
        }
        Ok(())
    }
}

#[inline]
pub const fn zigzag_i128(v: i128) -> u128 {
    ((v << 1) ^ (v >> 127)) as u128
}

#[inline]
pub const fn unzigzag_i128(u: u128) -> i128 {
    ((u >> 1) as i128) ^ (-((u & 1) as i128))
}

pub fn put_varint_u128(out: &mut Vec<u8>, mut v: u128) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
pub fn put_zigzag_i64(out: &mut Vec<u8>, v: i64) {
    put_varint(out, zigzag(v));
}

#[inline]
pub fn put_zigzag_i128(out: &mut Vec<u8>, v: i128) {
    put_varint_u128(out, zigzag_i128(v));
}

/// FNV-1a 32-bit checksum matching `sift_live2_bounds_checksum`.
pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut h = 2_166_136_261u32;
    for &b in data {
        h ^= u32::from(b);
        h = h.wrapping_mul(16_777_619);
    }
    h
}

pub fn put_varint_u64(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}
