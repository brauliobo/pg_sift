//! Safe streaming Rice bit-writer and header planner for large (>1 MB) position blocks
//! (`src/bm25/bridge/posblk.c:PosFileBits` + `sift_posblk_stream`).

use crate::posting::posblk::rice_param;

pub const BLK_RAW: u8 = 0x80;
pub(crate) const BLK_MULTI: u8 = 0x40;
pub(crate) const RICE_BITS: u32 = 4;

/// Streaming LSB-first bit packer into a byte `Vec<u8>`.
#[derive(Clone, Debug, Default)]
pub struct PosStreamBits {
    acc: u64,
    bits: u32,
    buf: Vec<u8>,
}

impl PosStreamBits {
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            acc: 0,
            bits: 0,
            buf: Vec::with_capacity(cap),
        }
    }

    #[inline]
    pub(crate) fn put_bits(&mut self, value: u32, n: u32) {
        self.acc |= u64::from(value) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.buf.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    pub(crate) fn put_unary(&mut self, mut n: u32) {
        while n >= 32 {
            self.put_bits(0, 32);
            n -= 32;
        }
        self.put_bits(1u32 << n, n + 1);
    }

    #[inline]
    pub fn flush_pad(&mut self) {
        if self.bits > 0 {
            self.put_bits(0, 8 - self.bits);
        }
    }

    /// Takes currently buffered whole bytes (clearing the internal buffer, preserving partial bits).
    pub fn take_bytes(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.buf)
    }

    #[must_use]
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}

/// Output of [`posblk_stream_plan`]: `None` means store raw (`BLK_RAW`), `Some` gives header + Rice params.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PosblkStreamPlan {
    pub header: u8,
    pub width: u32,
    pub multi: u32,
    pub kr: u32,
}

/// Plans header and Rice parameter for a streamed position block of `k` records (`first[..k]`, `count[..k]`).
#[must_use]
pub fn posblk_stream_plan(
    first: &[u32],
    count: &[u32],
    ngaps: u32,
    sum: u64,
    raw_len: usize,
) -> Option<PosblkStreamPlan> {
    let k = first.len();
    let mut largest = 0u32;
    let mut multi = 0u32;
    for i in 0..k {
        largest |= first[i];
        if count[i] != 0 {
            multi |= 1u32 << i;
        }
    }
    let width = if largest == 0 {
        0
    } else {
        32 - largest.leading_zeros()
    };
    let mut bits = (k as u64) * u64::from(width);
    let mut kr = 0u32;
    if multi != 0 {
        let (k_param, gbits) = rice_param(ngaps, sum);
        kr = k_param as u32;
        bits += (k as u64) + u64::from(RICE_BITS) + gbits;
        for &c in count {
            if c != 0 {
                let nb = 31 - c.leading_zeros();
                bits += 2 * u64::from(nb) + 1;
            }
        }
    }
    if bits.div_ceil(8) > raw_len as u64 {
        return None;
    }
    let header = (width as u8) | if multi != 0 { BLK_MULTI } else { 0 };
    Some(PosblkStreamPlan {
        header,
        width,
        multi,
        kr,
    })
}

/// Writes the header, multi mask, first positions, Rice `kr`, and gamma-coded gap counts into `w`.
pub fn posblk_stream_write_preamble(
    w: &mut PosStreamBits,
    plan: PosblkStreamPlan,
    first: &[u32],
    count: &[u32],
) {
    let k = first.len() as u32;
    if plan.multi != 0 {
        w.put_bits(plan.multi, k);
    }
    for &f in first {
        w.put_bits(f, plan.width);
    }
    if plan.multi != 0 {
        w.put_bits(plan.kr, RICE_BITS);
        for &c in count {
            if c != 0 {
                let nb = 31 - c.leading_zeros();
                w.put_unary(nb);
                w.put_bits(c & ((1u32 << nb) - 1), nb);
            }
        }
    }
}

/// Encodes one gap into `w` (either upper unary quotient or lower `kr`-bit remainder).
#[inline]
pub fn posblk_stream_put_gap(w: &mut PosStreamBits, gap: u32, kr: u32, upper: bool) {
    if upper {
        w.put_unary(gap >> kr);
    } else {
        w.put_bits(gap & ((1u32 << kr) - 1), kr);
    }
}
