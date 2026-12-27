#![forbid(unsafe_code)]

//! Format 1 segment auxiliary blocks: `MRR1` mirror, `COLV` version vectors, and `LST1` leaf stats.

use sift_host::SiftError;

use crate::enc::{get_bits_le, put_bits_le};

use crate::wire::{WireCursor, corrupt_data, corrupt_index};

const LST_MAGIC: u32 = 0x3154_534C;
const MIRROR_MAGIC: u32 = 0x3152_524D;
const SIFT_CVER_CONST: u8 = 0;
const SIFT_CVER_DELTA: u8 = 1;

/// 24-byte `MRR1` header-page mirror header + 16-byte ranges (`src/col/f1/seg/mirror.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct MirrorRange {
    pub off: u64,
    pub len: u32,
    pub at: u32,
}

/// Exact multiplicative hash matching `seg_mirror_sum` in `src/col/f1/seg/mirror.c`.
pub fn seg_mirror_sum(data: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    let chunks = data.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    let mut tail = [0u8; 8];
    tail[..rem.len()].copy_from_slice(rem);
    let w = u64::from_le_bytes(tail);
    (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Encodes an `MRR1` mirror block over sorted non-overlapping `(stream_off, bytes)` slices.
pub fn encode_mirror(ranges: &[(u64, &[u8])]) -> Result<Vec<u8>, SiftError> {
    let nranges = ranges.len();
    let hdr_and_dir = 24 + nranges * 16;
    let total_data: usize = ranges.iter().map(|(_, b)| b.len()).sum();
    let total_len = hdr_and_dir + total_data;

    let mut body = Vec::with_capacity(total_len - 24);
    let mut at = hdr_and_dir as u32;
    let mut prev_end = 0u64;
    for &(off, bytes) in ranges {
        if bytes.is_empty() || off < prev_end {
            return Err(SiftError::InvalidParam {
                msg: "mirror ranges must be non-empty, sorted, and disjoint".to_owned(),
            });
        }
        prev_end = off + bytes.len() as u64;
        body.extend_from_slice(&off.to_le_bytes());
        body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&at.to_le_bytes());
        at += bytes.len() as u32;
    }
    for &(_, bytes) in ranges {
        body.extend_from_slice(bytes);
    }
    let sum = seg_mirror_sum(&body);
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&MIRROR_MAGIC.to_le_bytes());
    out.extend_from_slice(&(nranges as u32).to_le_bytes());
    out.extend_from_slice(&(total_len as u64).to_le_bytes());
    out.extend_from_slice(&sum.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decodes and checksum-verifies an `MRR1` mirror block.
pub fn decode_mirror(data: &[u8]) -> Result<Vec<(u64, Vec<u8>)>, SiftError> {
    if data.len() < 24 {
        return Err(corrupt_index("MRR1 mirror truncated"));
    }
    let mut c = WireCursor::new(data);
    let magic = c.read_u32()?;
    let nranges = c.read_u32()? as usize;
    let len = c.read_u64()? as usize;
    let sum = c.read_u64()?;
    if magic != MIRROR_MAGIC || len > data.len() || len < 24 + nranges * 16 {
        return Err(corrupt_index("MRR1 mirror header invalid"));
    }
    if seg_mirror_sum(&data[24..len]) != sum {
        return Err(corrupt_index("MRR1 mirror checksum mismatch"));
    }
    let mut out = Vec::with_capacity(nranges);
    let mut prev_end = 0u64;
    for _ in 0..nranges {
        let off = c.read_u64()?;
        let rlen = c.read_u32()? as usize;
        let at = c.read_u32()? as usize;
        if rlen == 0 || at + rlen > len || off < prev_end {
            return Err(corrupt_index("MRR1 mirror range out of bounds or unsorted"));
        }
        prev_end = off + rlen as u64;
        out.push((off, data[at..at + rlen].to_vec()));
    }
    Ok(out)
}

// ============================================================================
// Version vector codec (`COLV`, `src/col/f1/ver.c`)
// ============================================================================

/// Encodes a `u32` version vector (`SIFT_CVER_CONST` or `SIFT_CVER_DELTA`).
pub fn encode_cver(vals: &[u32]) -> Result<Vec<u8>, SiftError> {
    if vals.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: "cver vector must be non-empty".to_owned(),
        });
    }
    let mut out = Vec::new();
    if vals.iter().all(|&v| v == vals[0]) {
        out.push(SIFT_CVER_CONST);
        out.extend_from_slice(&vals[0].to_le_bytes());
        return Ok(out);
    }
    let mut mind = i64::from(vals[1]) - i64::from(vals[0]);
    for w in vals.windows(2) {
        mind = mind.min(i64::from(w[1]) - i64::from(w[0]));
    }
    let mut maxres = 0u64;
    for w in vals.windows(2) {
        let res = (i64::from(w[1]) - i64::from(w[0]) - mind) as u64;
        maxres = maxres.max(res);
    }
    let bits = if maxres == 0 {
        0u32
    } else {
        64 - maxres.leading_zeros()
    };
    out.push(SIFT_CVER_DELTA);
    out.extend_from_slice(&vals[0].to_le_bytes());
    out.extend_from_slice(&mind.to_le_bytes());
    out.push(bits as u8);
    if bits > 0 {
        let p0 = out.len();
        let nbytes = ((vals.len() - 1) * bits as usize).div_ceil(8);
        out.resize(p0 + nbytes, 0);
        for (i, w) in vals.windows(2).enumerate() {
            let res = (i64::from(w[1]) - i64::from(w[0]) - mind) as u64;
            put_bits_le(&mut out[p0..], i * bits as usize, res, bits as usize);
        }
    }
    Ok(out)
}

/// Decodes a `u32` version vector of exact length `n`.
pub fn decode_cver(data: &[u8], n: usize) -> Result<Vec<u32>, SiftError> {
    if data.len() < 5 || n == 0 {
        return Err(corrupt_data("cver vector truncated or empty"));
    }
    if data[0] == SIFT_CVER_CONST {
        if data.len() != 5 {
            return Err(corrupt_data("cver CONST length != 5"));
        }
        let v = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        return Ok(vec![v; n]);
    }
    if data[0] != SIFT_CVER_DELTA || data.len() < 14 {
        return Err(corrupt_data("cver DELTA header invalid"));
    }
    let first = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
    let mind = i64::from_le_bytes(data[5..13].try_into().unwrap_or([0u8; 8]));
    let bits = usize::from(data[13]);
    let expected = 14 + ((n - 1) * bits).div_ceil(8);
    if bits > 33 || data.len() != expected {
        return Err(corrupt_data("cver DELTA bit width or length mismatch"));
    }
    let mut out = Vec::with_capacity(n);
    out.push(first);
    let body = &data[14..];
    for i in 1..n {
        let res = if bits == 0 {
            0u64
        } else {
            get_bits_le(body, (i - 1) * bits, bits)
        };
        let next = i64::from(out[i - 1]) + mind + (res as i64);
        if next < 0 || next > i64::from(u32::MAX) {
            return Err(corrupt_data("cver DELTA decoded xid out of u32 range"));
        }
        out.push(next as u32);
    }
    Ok(out)
}

/// 32-byte `COLV` section header (`VersHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VersHeader {
    pub version: u32,
    pub nsb: u32,
    pub flags: u32,
    pub min_xid: u32,
    pub max_xid: u32,
    pub blob_bytes: u64,
}

/// 32-byte per-unit entry in `COLV` (`VersUnit`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct VersUnit {
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
    pub flags: u32,
    pub off: u64,
    pub xlen: u32,
    pub clen: u32,
}

/// 80-byte leaf statistics record (`LstLeaf` inside `LST1`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct LstLeaf {
    pub nvals: f64,
    pub nnull: f64,
    pub sum: f64,
    pub span: f64,
    pub nzone: f64,
    pub novf: f64,
    pub min: i64,
    pub max: i64,
    pub sample_off: u64,
    pub flags: u32,
    pub pad: u32,
}

impl LstLeaf {
    pub const WIRE_SIZE: usize = 80;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.nvals.to_bits().to_le_bytes());
        out.extend_from_slice(&self.nnull.to_bits().to_le_bytes());
        out.extend_from_slice(&self.sum.to_bits().to_le_bytes());
        out.extend_from_slice(&self.span.to_bits().to_le_bytes());
        out.extend_from_slice(&self.nzone.to_bits().to_le_bytes());
        out.extend_from_slice(&self.novf.to_bits().to_le_bytes());
        out.extend_from_slice(&self.min.to_le_bytes());
        out.extend_from_slice(&self.max.to_le_bytes());
        out.extend_from_slice(&self.sample_off.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(c: &mut WireCursor<'_>) -> Result<Self, SiftError> {
        Ok(Self {
            nvals: c.read_f64()?,
            nnull: c.read_f64()?,
            sum: c.read_f64()?,
            span: c.read_f64()?,
            nzone: c.read_f64()?,
            novf: c.read_f64()?,
            min: c.read_i64()?,
            max: c.read_i64()?,
            sample_off: c.read_u64()?,
            flags: c.read_u32()?,
            pad: c.read_u32()?,
        })
    }
}

/// Encodes an `LST1` leaf statistics block (`LstHeader` 24 B + `ncols * LstLeaf` 80 B).
pub fn encode_lst1(nsb: u32, leaves: &[LstLeaf]) -> Vec<u8> {
    let total_len = 24 + leaves.len() * LstLeaf::WIRE_SIZE;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&LST_MAGIC.to_le_bytes());
    out.extend_from_slice(&(leaves.len() as u32).to_le_bytes());
    out.extend_from_slice(&nsb.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u64).to_le_bytes());
    for l in leaves {
        l.encode(&mut out);
    }
    out
}

/// Decodes and validates an `LST1` leaf statistics block.
pub fn decode_lst1(data: &[u8]) -> Result<(u32, Vec<LstLeaf>), SiftError> {
    if data.len() < 24 {
        return Err(corrupt_data("LST1 header truncated"));
    }
    let mut c = WireCursor::new(data);
    let magic = c.read_u32()?;
    let ncols = c.read_u32()? as usize;
    let nsb = c.read_u32()?;
    let _nsample = c.read_u32()?;
    let len = c.read_u64()? as usize;
    if magic != LST_MAGIC || len > data.len() || len < 24 + ncols * LstLeaf::WIRE_SIZE {
        return Err(corrupt_data("LST1 header magic or length invalid"));
    }
    let mut leaves = Vec::with_capacity(ncols);
    for _ in 0..ncols {
        leaves.push(LstLeaf::decode(&mut c)?);
    }
    Ok((nsb, leaves))
}
