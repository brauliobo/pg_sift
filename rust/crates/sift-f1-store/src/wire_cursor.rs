#![forbid(unsafe_code)]

//! Zero-copy bounds-checked wire cursor, LEB128 varint/zigzag, and FNV-1a.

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

    #[inline]
    pub(crate) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], SiftError> {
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
    pub(crate) fn read_u16(&mut self) -> Result<u16, SiftError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, SiftError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64, SiftError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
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
