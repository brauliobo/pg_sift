//! `SEC_POINT` (`0x0209`, `PNTD` v2) hash-partitioned point lookup directory
//! for single and composite (up to 4 columns) keys matching
//! `src/col/f2/point_dir.{h,c}`.

use sift_codec::{fib64, fmix64};
use sift_host::SiftError;

use crate::{corrupt_data, le};

pub const SIFT_POINT_MAGIC: u32 = 0x4454_4E50; // "PNTD"
pub const SIFT_POINT_VERSION: u16 = 2;
pub const SIFT_POINT_MAX_COLS: usize = 8;
pub const SIFT_POINT_MAX_COMP: usize = 4;
pub const SIFT_POINT_NO_LEAF: u16 = u16::MAX;
pub const SIFT_POINT_MIN_ROWS: u32 = 16_384;
pub const SIFT_POINT_LOAD: u32 = 8;
pub const SIFT_POINT_MAX_VALUES: usize = 4096;
pub const SIFT_POINT_ROW_BITS: u32 = 13;
pub const SIFT_POINT_MAX_PCT: u64 = 25;
pub const SIFT_PCOL_UNIQUE: u16 = 1u16 << 0;

/// Exact format hash of an integer value (`sift_point_hash_i64`).
#[inline]
pub const fn point_hash_i64(v: i64) -> u64 {
    fmix64(v as u64)
}

/// Exact format hash of a byte slice (`sift_point_hash_bytes`).
pub fn point_hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = fmix64(bytes.len() as u64);
    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = fmix64(h ^ w);
    }
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        h = fmix64(h ^ u64::from_le_bytes(tail));
    }
    h
}

/// Exact composite key hash fold (`sift_point_hash_combine`).
#[inline]
pub const fn point_hash_combine(h: u64, x: u64) -> u64 {
    let fib = fib64(1);
    fmix64(
        h ^ x
            .wrapping_add(fib)
            .wrapping_add(h << 6)
            .wrapping_add(h >> 2),
    )
}

/// Bucket index for `hash` in a table of `1 << log2_buckets` (`sift_point_bucket`).
#[inline]
pub const fn point_bucket(hash: u64, log2_buckets: u32) -> u32 {
    (hash >> (64 - log2_buckets)) as u32
}

#[inline]
pub const fn point_column_buckets(nnz: u32) -> u32 {
    let mut log2_buckets = 4u32;
    while (1u64 << log2_buckets) * (SIFT_POINT_LOAD as u64) < (nnz as u64) {
        log2_buckets += 1;
    }
    log2_buckets
}

/// 8-byte `SEC_POINT` header (`SiftPointHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PointHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
}

const _: () = assert!(core::mem::size_of::<PointHdr>() == 8);

impl PointHdr {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_POINT header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            ncols: le::u16_at(b, 6),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.ncols);
    }
}

/// 32-byte per-key descriptor (`SiftPointCol`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PointCol {
    pub leaves: [u16; SIFT_POINT_MAX_COMP],
    pub key_kind: u8,
    pub nleaves: u8,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nentries: u32,
    pub off_buckets: u32,
    pub off_entries: u32,
    pub pad: u32,
}

const _: () = assert!(core::mem::size_of::<PointCol>() == 32);

impl PointCol {
    pub const WIRE_SIZE: usize = 32;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SiftPointCol truncated"));
        }
        Ok(Self {
            leaves: [
                le::u16_at(b, 0),
                le::u16_at(b, 2),
                le::u16_at(b, 4),
                le::u16_at(b, 6),
            ],
            key_kind: b[8],
            nleaves: b[9],
            flags: le::u16_at(b, 10),
            log2_buckets: le::u32_at(b, 12),
            nentries: le::u32_at(b, 16),
            off_buckets: le::u32_at(b, 20),
            off_entries: le::u32_at(b, 24),
            pad: le::u32_at(b, 28),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        for i in 0..SIFT_POINT_MAX_COMP {
            le::put_u16_at(dst, i * 2, self.leaves[i]);
        }
        dst[8] = self.key_kind;
        dst[9] = self.nleaves;
        le::put_u16_at(dst, 10, self.flags);
        le::put_u32_at(dst, 12, self.log2_buckets);
        le::put_u32_at(dst, 16, self.nentries);
        le::put_u32_at(dst, 20, self.off_buckets);
        le::put_u32_at(dst, 24, self.off_entries);
        le::put_u32_at(dst, 28, self.pad);
    }
}

/// Scatters `(hashes, refs)` into `1 << log2_buckets` buckets and determines whether
/// all buckets contain unique hashes (`<= 64` per bucket with no duplicates).
pub fn scatter_point_buckets(
    hashes: &[u64],
    refs: &[u32],
    log2_buckets: u32,
) -> (Vec<u32>, Vec<u32>, Vec<u64>, bool) {
    let n = hashes.len();
    let nb = 1usize << log2_buckets;
    let mut starts = vec![0u32; nb + 1];
    for &h in hashes {
        let b = point_bucket(h, log2_buckets) as usize;
        starts[b + 1] += 1;
    }
    for b in 0..nb {
        starts[b + 1] += starts[b];
    }
    let mut at = starts[..nb].to_vec();
    let mut b_refs = vec![0u32; n];
    let mut b_hashes = vec![0u64; n];
    for (&h, &r) in hashes.iter().zip(refs.iter()) {
        let b = point_bucket(h, log2_buckets) as usize;
        let pos = at[b] as usize;
        at[b] += 1;
        b_refs[pos] = r;
        b_hashes[pos] = h;
    }
    let mut unique = true;
    for b in 0..nb {
        let lo = starts[b] as usize;
        let hi = starts[b + 1] as usize;
        let cnt = hi - lo;
        if cnt > 64 {
            unique = false;
            break;
        }
        if cnt >= 2 {
            let slice = &mut b_hashes[lo..hi];
            slice.sort_unstable();
            if slice.windows(2).any(|w| w[0] == w[1]) {
                unique = false;
                break;
            }
        }
    }
    (starts, b_refs, b_hashes, unique)
}
