//! Byte-plane transposition, plane-span extraction, and L1 exact-member delta
//! transposition for Format 2 scope chunk streams matching
//! `src/col/f2/scope/{chunk_planes.c,chunk_plane_spans.c,chunk_pack.c,chunk_part_pack.c}`.

use sift_host::SiftError;

use crate::{corrupt, le, range_within};

/// 12-byte on-disk plane-transposition span descriptor (`ScopePlaneSpan`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}

impl ScopePlaneSpan {
    pub const WIRE_SIZE: usize = 12;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.nrec.to_le_bytes());
        out.extend_from_slice(&self.width.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated ScopePlaneSpan"));
        }
        Ok(Self {
            off: le::u32_at(bytes, 0),
            nrec: le::u32_at(bytes, 4),
            width: le::u32_at(bytes, 8),
        })
    }
}

/// Validates that every plane span has non-zero width and lies within `rawlen`
/// (`sift_scope_spans_valid`).
pub fn spans_valid(spans: &[ScopePlaneSpan], rawlen: u64) -> bool {
    for s in spans {
        if s.width == 0 {
            return false;
        }
        let Some(bytes) = u64::from(s.nrec).checked_mul(u64::from(s.width)) else {
            return false;
        };
        if !range_within(u64::from(s.off), bytes, rawlen) {
            return false;
        }
    }
    true
}

/// Byte-plane transposition matching `sift_scope_planes_move`.
///
/// - `put == true`: transposes `(nrec rows x width cols)` -> `(width planes x nrec bytes)`.
/// - `put == false`: inverse transposes `(width planes x nrec bytes)` -> `(nrec rows x width cols)`.
pub(crate) fn planes_move(dst: &mut [u8], src: &[u8], nrec: usize, width: usize, put: bool) {
    let rows = if put { nrec } else { width };
    let cols = if put { width } else { nrec };
    let total = rows * cols;
    if total == 0 {
        return;
    }
    if rows == 1 || cols == 1 {
        dst[..total].copy_from_slice(&src[..total]);
        return;
    }
    for r in 0..rows {
        let srow = &src[r * cols..(r + 1) * cols];
        for (c, &b) in srow.iter().enumerate() {
            dst[c * rows + r] = b;
        }
    }
}

fn clip_span(s: ScopePlaneSpan, off: u64, len: u32) -> Option<(u32, u32)> {
    let s_off = u64::from(s.off);
    let s_width = u64::from(s.width);
    let s_end = s_off.checked_add(u64::from(s.nrec).checked_mul(s_width)?)?;
    let end_off = off.checked_add(u64::from(len))?;
    if end_off <= s_off || off >= s_end || s.width == 0 {
        return None;
    }
    let first = if off <= s_off {
        0u32
    } else {
        ((off - s_off).div_ceil(s_width)) as u32
    };
    let end = u64::from(s.nrec).min((end_off - s_off) / s_width) as u32;
    if end > first && end - first >= 2 {
        Some((first, end))
    } else {
        None
    }
}

/// Applies forward (`put = true`) or inverse (`put = false`) byte-plane
/// transposition for all spans intersecting `[off, off + len)`.
/// Returns `true` iff at least one span was transposed (in which case `dst`
/// holds the complete transformed slice).
pub fn chunk_planes(
    dst: &mut [u8],
    src: &[u8],
    off: u64,
    len: u32,
    spans: &[ScopePlaneSpan],
    put: bool,
) -> bool {
    let mut moved = false;
    let len_usize = len as usize;
    for &s in spans {
        let Some((first, end)) = clip_span(s, off, len) else {
            continue;
        };
        if !moved {
            dst[..len_usize].copy_from_slice(&src[..len_usize]);
            moved = true;
        }
        let at = (u64::from(s.off) + u64::from(first) * u64::from(s.width) - off) as usize;
        let nrec = (end - first) as usize;
        let width = s.width as usize;
        let bytes = nrec * width;
        planes_move(
            &mut dst[at..at + bytes],
            &src[at..at + bytes],
            nrec,
            width,
            put,
        );
    }
    moved
}
