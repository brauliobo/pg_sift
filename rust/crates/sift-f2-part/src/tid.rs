//! `SEC_TID_HASH` (`0x0103`, `TIDH` v2/v3), `SEC_TID_OFFSETS` (`0x0105`),
//! and in-memory sorted `TidDir` matching `src/col/f2/tid/{hash.{h,c},dir.{h,c}}`.

use sift_codec::fmix64;
use sift_f2_wire::tags::{SiftSecDirEntry, SiftSectionTag};
use sift_host::{RelHandle, SiftError};

use crate::container::Part;
use crate::{PartHost, corrupt_data, le, unsupported};

pub const SIFT_TID_HASH_MAGIC: u32 = 0x4844_4954; // "TIDH"
pub const SIFT_TID_HASH_VER_V2: u16 = 2;
pub const SIFT_TID_HASH_VER_V3: u16 = 3;
pub const SIFT_TID_HASH_V2_LOAD: u32 = 2;
pub const SIFT_TID_HASH_MIN_ROWS: u64 = 4096;
pub const SIFT_TID_HASH_FLAG_RPACK: u16 = 1u16 << 0;

/// 16-byte `SEC_TID_HASH` header (`SiftTidHashHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nrows: u32,
}

const _: () = assert!(core::mem::size_of::<TidHashHdr>() == 16);

impl TidHashHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("SEC_TID_HASH header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            log2_buckets: le::u32_at(b, 8),
            nrows: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.log2_buckets);
        le::put_u32_at(dst, 12, self.nrows);
    }
}

/// 8-byte v2 hash slot (`SiftTidHashSlotV2`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashSlotV2 {
    pub row_idx: u32,
    pub fp16: u16,
    pub granule_id: u16,
}

const _: () = assert!(core::mem::size_of::<TidHashSlotV2>() == 8);

impl TidHashSlotV2 {
    pub const WIRE_SIZE: usize = 8;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            row_idx: le::u32_at(b, 0),
            fp16: le::u16_at(b, 4),
            granule_id: le::u16_at(b, 6),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.row_idx);
        le::put_u16_at(dst, 4, self.fp16);
        le::put_u16_at(dst, 6, self.granule_id);
    }
}

/// 12-byte v3 hash slot for parts with `> 65536` granules (`SiftTidHashSlotV3`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TidHashSlotV3 {
    pub row_idx: u32,
    pub granule_id: u32,
    pub fp16: u16,
    pub pad: u16,
}

const _: () = assert!(core::mem::size_of::<TidHashSlotV3>() == 12);

impl TidHashSlotV3 {
    pub const WIRE_SIZE: usize = 12;

    pub fn decode(b: &[u8]) -> Self {
        Self {
            row_idx: le::u32_at(b, 0),
            granule_id: le::u32_at(b, 4),
            fp16: le::u16_at(b, 8),
            pad: le::u16_at(b, 10),
        }
    }

    pub fn encode(self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.row_idx);
        le::put_u32_at(dst, 4, self.granule_id);
        le::put_u16_at(dst, 8, self.fp16);
        le::put_u16_at(dst, 10, self.pad);
    }
}

/// Candidate match returned by [`TidHashReader::find`] (`SiftTidHashHit`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TidHashHit {
    pub row_idx: u32,
    pub granule_id: u32,
}

/// Exact `ceil(log2(nrows / load))` clamped to `[1, 30]` (`sift_tid_hash_log2`).
#[inline]
pub const fn tid_hash_log2(nrows: u64, load: u32) -> u32 {
    let q = if load == 0 {
        nrows
    } else {
        nrows / (load as u64)
    };
    let l = if q <= 1 {
        1
    } else {
        64 - (q - 1).leading_zeros()
    };
    if l > 30 { 30 } else { l }
}

/// Hash bucket index for `tid` (`sift_tid_hash_bucket`).
#[inline]
pub const fn tid_hash_bucket(tid: u64, log2_buckets: u32) -> u32 {
    (fmix64(tid) >> (64 - log2_buckets)) as u32
}

/// 16-bit fingerprint tag for `tid` (`sift_tid_hash_fp`).
#[inline]
pub const fn tid_hash_fp(tid: u64) -> u16 {
    (fmix64(tid) & 0xFFFF) as u16
}

#[inline]
pub(crate) const fn tid_hash_slot_bytes(version: u16) -> u64 {
    if version == SIFT_TID_HASH_VER_V3 {
        TidHashSlotV3::WIRE_SIZE as u64
    } else {
        TidHashSlotV2::WIRE_SIZE as u64
    }
}

/// Zero-scan O(1) `SEC_TID_HASH` reader operating directly on an opened [`Part`].
#[derive(Copy, Clone, Debug)]
pub struct TidHashReader {
    pub sec: SiftSecDirEntry,
    pub hdr: TidHashHdr,
}

impl TidHashReader {
    /// Opens and validates the header of `SEC_TID_HASH` from `part`.
    pub fn open<H: PartHost>(
        host: &H,
        rel: RelHandle,
        part: &Part,
        nrows: u64,
    ) -> Result<Option<Self>, SiftError> {
        let Some(&sec) = part.section_tag(SiftSectionTag::SecTidHash) else {
            return Ok(None);
        };
        let mut hbuf = [0u8; TidHashHdr::WIRE_SIZE];
        if (sec.len as usize) < TidHashHdr::WIRE_SIZE {
            return Err(corrupt_data("SEC_TID_HASH is shorter than its header"));
        }
        part.read_section_bytes(host, rel, &sec, 0, &mut hbuf)?;
        let hdr = TidHashHdr::decode(&hbuf)?;
        validate_tid_hash_hdr(&hdr, sec.len, nrows)?;
        Ok(Some(Self { sec, hdr }))
    }

    /// Reads ONLY the target bucket's `[start, end)` pair and its slot slice,
    /// filtering by `fp16` to return O(1) candidate `(row_idx, granule_id)` hits.
    pub fn find<H: PartHost>(
        &self,
        host: &H,
        rel: RelHandle,
        part: &Part,
        tid: u64,
    ) -> Result<Vec<TidHashHit>, SiftError> {
        let b = tid_hash_bucket(tid, self.hdr.log2_buckets);
        let span_off = (TidHashHdr::WIRE_SIZE as u64) + u64::from(b) * 4;
        let mut sbuf = [0u8; 8];
        part.read_section_bytes(host, rel, &self.sec, span_off, &mut sbuf)?;
        let lo = le::u32_at(&sbuf, 0);
        let hi = le::u32_at(&sbuf, 4);
        if lo > hi || hi > self.hdr.nrows {
            return Err(corrupt_data("SEC_TID_HASH bucket past entries"));
        }
        let cnt = (hi - lo) as usize;
        if cnt == 0 {
            return Ok(Vec::new());
        }
        let nb = 1u64 << self.hdr.log2_buckets;
        let entries_at = (TidHashHdr::WIRE_SIZE as u64) + (nb + 1) * 4;
        let slot_bytes = tid_hash_slot_bytes(self.hdr.version);
        let mut raw = vec![0u8; cnt * (slot_bytes as usize)];
        part.read_section_bytes(
            host,
            rel,
            &self.sec,
            entries_at + u64::from(lo) * slot_bytes,
            &mut raw,
        )?;
        let fp = tid_hash_fp(tid);
        let mut hits = Vec::new();
        for i in 0..cnt {
            let off = i * (slot_bytes as usize);
            let (row_idx, granule_id, slot_fp) = if self.hdr.version == SIFT_TID_HASH_VER_V3 {
                let s = TidHashSlotV3::decode(&raw[off..off + TidHashSlotV3::WIRE_SIZE]);
                if s.pad != 0 {
                    return Err(corrupt_data("SEC_TID_HASH v3 slot has non-zero pad"));
                }
                (s.row_idx, s.granule_id, s.fp16)
            } else {
                let s = TidHashSlotV2::decode(&raw[off..off + TidHashSlotV2::WIRE_SIZE]);
                (s.row_idx, u32::from(s.granule_id), s.fp16)
            };
            if granule_id >= part.hdr.ngranules || row_idx >= self.hdr.nrows {
                return Err(corrupt_data(
                    "SEC_TID_HASH entry names a granule or row outside part",
                ));
            }
            if slot_fp == fp {
                hits.push(TidHashHit {
                    row_idx,
                    granule_id,
                });
            }
        }
        Ok(hits)
    }
}

fn validate_tid_hash_hdr(hdr: &TidHashHdr, sec_len: u64, nrows: u64) -> Result<(), SiftError> {
    if hdr.magic == SIFT_TID_HASH_MAGIC && hdr.version == 1 {
        return Err(unsupported(
            "TID hash v1 is retired",
            "REINDEX the index to rebuild it in Format 2.3+.",
        ));
    }
    if hdr.magic != SIFT_TID_HASH_MAGIC
        || (hdr.version != SIFT_TID_HASH_VER_V2 && hdr.version != SIFT_TID_HASH_VER_V3)
        || u64::from(hdr.nrows) != nrows
        || hdr.log2_buckets == 0
        || hdr.log2_buckets > 30
    {
        return Err(corrupt_data("SEC_TID_HASH header does not match its part"));
    }
    let nb = 1u64 << hdr.log2_buckets;
    let slot_bytes = tid_hash_slot_bytes(hdr.version);
    let expect_len = (TidHashHdr::WIRE_SIZE as u64) + (nb + 1) * 4 + nrows * slot_bytes;
    if sec_len != expect_len {
        return Err(corrupt_data(format!(
            "SEC_TID_HASH length {sec_len} does not match expected {expect_len}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SEC_TID_OFFSETS (`0x0105`): per-granule `_tid` chunk end offsets (`u32[]`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// In-memory sorted TidDir (`src/col/f2/tid/dir.c`)
// ---------------------------------------------------------------------------
