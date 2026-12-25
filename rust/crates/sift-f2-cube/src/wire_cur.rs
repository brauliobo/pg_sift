//! Bounded `WireCur` cursor, 128-bit varint/zigzag helpers, and fixed-size wire headers.

use sift_f2_wire::meas_mask::{SiftMeasMask, get_varint};
use sift_host::SiftError;

use crate::le;

pub const CUBE_HEADER_SIZE: usize = 24;
pub const SEC_ENTRY_SIZE: usize = 24;
pub const TRAILER_SIZE: usize = 16;
pub const META_HEADER_SIZE: usize = 160;
pub const L1_NODE_SIZE: usize = 104;
pub const L2_ROOT_SIZE: usize = 104;

// ---------------------------------------------------------------------------
// WireCur & 128-bit varint/zigzag helpers (`wire.h`)
// ---------------------------------------------------------------------------

#[inline]
pub const fn zig128(v: i128) -> u128 {
    ((v as u128) << 1) ^ ((v >> 127) as u128)
}

#[inline]
pub const fn unzig128(v: u128) -> i128 {
    ((v >> 1) as i128) ^ -((v & 1) as i128)
}

#[inline]
pub fn put_var128(out: &mut Vec<u8>, mut v: u128) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Bounded little-endian byte cursor matching `WireCur` in `wire.h`.
#[derive(Clone, Debug)]
pub struct WireCur<'a> {
    buf: &'a [u8],
    pos: usize,
    bad: bool,
}

impl<'a> WireCur<'a> {
    #[inline]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            bad: false,
        }
    }

    #[inline]
    pub const fn is_bad(&self) -> bool {
        self.bad
    }

    #[inline]
    pub fn mark_bad(&mut self) {
        self.bad = true;
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    pub const fn at_end(&self) -> bool {
        self.pos == self.buf.len()
    }

    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub fn get_u8(&mut self) -> u8 {
        if self.pos >= self.buf.len() {
            self.bad = true;
            return 0;
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        b
    }

    #[inline]
    pub fn get_var(&mut self) -> u64 {
        if self.bad {
            return 0;
        }
        match get_varint(&self.buf[self.pos..]) {
            Ok((v, n)) => {
                self.pos += n;
                v
            }
            Err(_) => {
                self.bad = true;
                0
            }
        }
    }

    #[inline]
    pub fn get_var128(&mut self) -> u128 {
        let mut v = 0u128;
        let mut shift = 0u32;
        while shift < 133 {
            let b = self.get_u8();
            if shift < 128 {
                v |= u128::from(b & 0x7F) << shift;
            }
            if (b & 0x80) == 0 {
                return v;
            }
            if self.bad {
                return 0;
            }
            shift += 7;
        }
        self.bad = true;
        0
    }

    #[inline]
    pub fn get_bytes(&mut self, n: usize) -> &'a [u8] {
        if self.bad || self.remaining() < n {
            self.bad = true;
            return &[];
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        s
    }

    #[inline]
    pub fn get_u16_le(&mut self) -> u16 {
        let b = self.get_bytes(2);
        if self.bad { 0 } else { le::u16_at(b, 0) }
    }

    #[inline]
    pub fn get_i64_le(&mut self) -> i64 {
        let b = self.get_bytes(8);
        if self.bad { 0 } else { le::i64_at(b, 0) }
    }

    #[inline]
    pub fn get_f64_le(&mut self) -> f64 {
        let b = self.get_bytes(8);
        if self.bad { 0.0 } else { le::f64_at(b, 0) }
    }

    #[inline]
    pub fn get_mm(&mut self, nmeas: u32) -> SiftMeasMask {
        let w0 = self.get_var();
        let w1 = if nmeas > 64 { self.get_var() } else { 0 };
        SiftMeasMask::new(w0, w1)
    }

    #[inline]
    pub fn sub_slice(&mut self, len: usize) -> Option<WireCur<'a>> {
        if self.bad || self.remaining() < len {
            self.bad = true;
            return None;
        }
        let s = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Some(WireCur::new(s))
    }
}

// ---------------------------------------------------------------------------
// Wire headers (`record.h`)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeCubeHeader {
    pub flags: u16,
    pub nleaf_aggs: u16,
    pub ndims: u16,
    pub nrollups: u16,
    pub raw_len: u32,
    pub comp_len: u32,
    pub row_count: u64,
}

impl SiftScopeCubeHeader {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.nleaf_aggs.to_le_bytes());
        out.extend_from_slice(&self.ndims.to_le_bytes());
        out.extend_from_slice(&self.nrollups.to_le_bytes());
        out.extend_from_slice(&self.raw_len.to_le_bytes());
        out.extend_from_slice(&self.comp_len.to_le_bytes());
        out.extend_from_slice(&self.row_count.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < CUBE_HEADER_SIZE {
            return Err(SiftError::corrupt_data("truncated SiftScopeCubeHeader"));
        }
        Ok(Self {
            flags: le::u16_at(bytes, 0),
            nleaf_aggs: le::u16_at(bytes, 2),
            ndims: le::u16_at(bytes, 4),
            nrollups: le::u16_at(bytes, 6),
            raw_len: le::u32_at(bytes, 8),
            comp_len: le::u32_at(bytes, 12),
            row_count: le::u64_at(bytes, 16),
        })
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeSecEntry {
    pub tag: u16,
    pub flags: u16,
    pub pad: u32,
    pub off: u64,
    pub len: u64,
}

impl SiftScopeSecEntry {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.tag.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.len.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < SEC_ENTRY_SIZE {
            return Err(SiftError::corrupt_data("truncated SiftScopeSecEntry"));
        }
        Ok(Self {
            tag: le::u16_at(bytes, 0),
            flags: le::u16_at(bytes, 2),
            pad: le::u32_at(bytes, 4),
            off: le::u64_at(bytes, 8),
            len: le::u64_at(bytes, 16),
        })
    }
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeTrailer {
    pub magic: u32,
    pub nsec: u32,
    pub dir_off: u64,
}

impl SiftScopeTrailer {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.nsec.to_le_bytes());
        out.extend_from_slice(&self.dir_off.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < TRAILER_SIZE {
            return Err(SiftError::corrupt_data("truncated SiftScopeTrailer"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            nsec: le::u32_at(bytes, 4),
            dir_off: le::u64_at(bytes, 8),
        })
    }
}
