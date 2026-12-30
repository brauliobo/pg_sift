//! Bounded `WireCur` cursor, 128-bit varint/zigzag helpers, and fixed-size wire headers.

use sift_f2_wire::meas_mask::{SiftMeasMask, get_varint};

use crate::le;

// ---------------------------------------------------------------------------
// WireCur & 128-bit varint/zigzag helpers (`wire.h`)
// ---------------------------------------------------------------------------

#[inline]
pub(crate) const fn zig128(v: i128) -> u128 {
    ((v as u128) << 1) ^ ((v >> 127) as u128)
}

#[inline]
pub(crate) fn put_var128(out: &mut Vec<u8>, mut v: u128) {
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
    pub const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    #[inline]
    pub const fn at_end(&self) -> bool {
        self.pos == self.buf.len()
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
        for shift in (0..133).step_by(7) {
            let b = self.get_u8();
            if shift == 126 && b > 3 {
                self.bad = true;
                return 0;
            }
            v |= u128::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return v;
            }
            if self.bad {
                return 0;
            }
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
    pub(crate) fn get_i64_le(&mut self) -> i64 {
        let b = self.get_bytes(8);
        if self.bad { 0 } else { le::i64_at(b, 0) }
    }

    #[inline]
    pub fn get_mm(&mut self, nmeas: u32) -> SiftMeasMask {
        let w0 = self.get_var();
        let w1 = if nmeas > 64 { self.get_var() } else { 0 };
        SiftMeasMask::new(w0, w1)
    }
}

// ---------------------------------------------------------------------------
// Wire headers (`record.h`)
// ---------------------------------------------------------------------------
