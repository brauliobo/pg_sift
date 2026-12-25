//! `SEC_TID_HASH` (`0x0103`, `TIDH` v2/v3), `SEC_TID_OFFSETS` (`0x0105`),
//! and in-memory sorted `TidDir` matching `src/col/f2/tid/{hash.{h,c},dir.{h,c}}`.

use sift_codec::fmix64;
use sift_f2_wire::tags::{SiftSecDirEntry, SiftSectionTag};
use sift_host::{RelHandle, SiftError};

use crate::container::Part;
use crate::{PartHost, corrupt_data, invalid, le, unsupported};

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
pub const fn tid_hash_slot_bytes(version: u16) -> u64 {
    if version == SIFT_TID_HASH_VER_V3 {
        TidHashSlotV3::WIRE_SIZE as u64
    } else {
        TidHashSlotV2::WIRE_SIZE as u64
    }
}

/// Streaming builder for `SEC_TID_HASH` (`0x0103`).
#[derive(Clone, Debug)]
pub struct TidHashBuilder {
    rpack: bool,
    force_v3: bool,
    granule_rows: Vec<u32>,
    tids: Vec<u64>,
}

impl TidHashBuilder {
    pub fn new(rpack: bool) -> Self {
        Self {
            rpack,
            force_v3: false,
            granule_rows: Vec::new(),
            tids: Vec::new(),
        }
    }

    /// Forces v3 (12-byte slots with 32-bit `granule_id`) even for small granule counts.
    pub fn with_force_v3(mut self, force_v3: bool) -> Self {
        self.force_v3 = force_v3;
        self
    }

    /// Appends one granule's TIDs in row order.
    pub fn add_granule(&mut self, granule_tids: &[u64]) {
        self.granule_rows.push(granule_tids.len() as u32);
        self.tids.extend_from_slice(granule_tids);
    }

    /// Serializes the `SEC_TID_HASH` section bytes.
    pub fn finish(self) -> Result<Vec<u8>, SiftError> {
        let nrows = self.tids.len() as u64;
        let ng = self.granule_rows.len() as u32;
        if nrows == 0 || ng == 0 || nrows > u64::from(u32::MAX) {
            return Err(invalid("SEC_TID_HASH requires non-empty rows and granules"));
        }
        let log2_buckets = tid_hash_log2(nrows, SIFT_TID_HASH_V2_LOAD);
        let nb = 1usize << log2_buckets;
        let v3 = self.force_v3 || ng > u32::from(u16::MAX) + 1;
        let version = if v3 {
            SIFT_TID_HASH_VER_V3
        } else {
            SIFT_TID_HASH_VER_V2
        };
        let slot_sz = tid_hash_slot_bytes(version) as usize;
        let start_bytes = (nb + 1) * 4;
        let total = TidHashHdr::WIRE_SIZE + start_bytes + (nrows as usize) * slot_sz;

        let hdr = TidHashHdr {
            magic: SIFT_TID_HASH_MAGIC,
            version,
            flags: if self.rpack {
                SIFT_TID_HASH_FLAG_RPACK
            } else {
                0
            },
            log2_buckets,
            nrows: nrows as u32,
        };

        let mut starts = vec![0u32; nb + 1];
        for &tid in &self.tids {
            let b = tid_hash_bucket(tid, log2_buckets) as usize;
            starts[b + 1] += 1;
        }
        for b in 0..nb {
            starts[b + 1] += starts[b];
        }

        let mut out = vec![0u8; total];
        hdr.encode(&mut out[..TidHashHdr::WIRE_SIZE]);

        let mut cursors = starts[..nb].to_vec();
        let entries_at = TidHashHdr::WIRE_SIZE + start_bytes;
        let mut row_idx = 0u32;
        for (g, &grows) in self.granule_rows.iter().enumerate() {
            for _ in 0..grows {
                let tid = self.tids[row_idx as usize];
                let b = tid_hash_bucket(tid, log2_buckets) as usize;
                let pos = cursors[b] as usize;
                cursors[b] += 1;
                let fp = tid_hash_fp(tid);
                let off = entries_at + pos * slot_sz;
                if v3 {
                    TidHashSlotV3 {
                        row_idx,
                        granule_id: g as u32,
                        fp16: fp,
                        pad: 0,
                    }
                    .encode(&mut out[off..off + TidHashSlotV3::WIRE_SIZE]);
                } else {
                    TidHashSlotV2 {
                        row_idx,
                        fp16: fp,
                        granule_id: g as u16,
                    }
                    .encode(&mut out[off..off + TidHashSlotV2::WIRE_SIZE]);
                }
                row_idx += 1;
            }
        }

        for (i, &s) in starts.iter().enumerate() {
            let off = TidHashHdr::WIRE_SIZE + i * 4;
            le::put_u32_at(&mut out, off, s);
        }
        Ok(out)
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

/// Full structural verification of `SEC_TID_HASH` (`sift_tid_hash_check`).
pub fn verify_tid_hash<H: PartHost>(
    host: &H,
    rel: RelHandle,
    part: &Part,
    nrows: u64,
) -> Result<(), SiftError> {
    let Some(reader) = TidHashReader::open(host, rel, part, nrows)? else {
        return Ok(());
    };
    let nb = 1u64 << reader.hdr.log2_buckets;
    let mut sbuf = vec![0u8; ((nb + 1) * 4) as usize];
    part.read_section_bytes(
        host,
        rel,
        &reader.sec,
        TidHashHdr::WIRE_SIZE as u64,
        &mut sbuf,
    )?;
    let mut prev = 0u32;
    for i in 0..=(nb as usize) {
        let cur = le::u32_at(&sbuf, i * 4);
        if cur < prev || u64::from(cur) > nrows || (i == 0 && cur != 0) {
            return Err(corrupt_data(
                "SEC_TID_HASH bucket offsets are non-monotonic",
            ));
        }
        prev = cur;
    }
    if u64::from(prev) != nrows {
        return Err(corrupt_data("SEC_TID_HASH bucket end does not equal nrows"));
    }

    let entries_at = (TidHashHdr::WIRE_SIZE as u64) + (nb + 1) * 4;
    let slot_bytes = tid_hash_slot_bytes(reader.hdr.version) as usize;
    let mut raw = vec![0u8; (nrows as usize) * slot_bytes];
    part.read_section_bytes(host, rel, &reader.sec, entries_at, &mut raw)?;
    for i in 0..(nrows as usize) {
        let off = i * slot_bytes;
        let (row_idx, granule_id) = if reader.hdr.version == SIFT_TID_HASH_VER_V3 {
            let s = TidHashSlotV3::decode(&raw[off..off + TidHashSlotV3::WIRE_SIZE]);
            if s.pad != 0 {
                return Err(corrupt_data("SEC_TID_HASH v3 slot has non-zero pad"));
            }
            (s.row_idx, s.granule_id)
        } else {
            let s = TidHashSlotV2::decode(&raw[off..off + TidHashSlotV2::WIRE_SIZE]);
            (s.row_idx, u32::from(s.granule_id))
        };
        if granule_id >= part.hdr.ngranules || u64::from(row_idx) >= nrows {
            return Err(corrupt_data("SEC_TID_HASH slot out of part bounds"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SEC_TID_OFFSETS (`0x0105`): per-granule `_tid` chunk end offsets (`u32[]`)
// ---------------------------------------------------------------------------

/// Encodes `ngranules` `_tid` chunk end offsets into `SEC_TID_OFFSETS` bytes.
pub fn encode_tid_offsets(ends: &[u32]) -> Vec<u8> {
    let mut out = vec![0u8; ends.len() * 4];
    for (i, &end) in ends.iter().enumerate() {
        le::put_u32_at(&mut out, i * 4, end);
    }
    out
}

/// Decodes and validates `SEC_TID_OFFSETS` against `expected_ngranules`.
pub fn decode_tid_offsets(bytes: &[u8], expected_ngranules: u32) -> Result<Vec<u32>, SiftError> {
    let expect_len = (expected_ngranules as usize) * 4;
    if bytes.len() != expect_len {
        return Err(corrupt_data(format!(
            "SEC_TID_OFFSETS length {} does not match {} granules",
            bytes.len(),
            expected_ngranules
        )));
    }
    let mut out = Vec::with_capacity(expected_ngranules as usize);
    for i in 0..(expected_ngranules as usize) {
        out.push(le::u32_at(bytes, i * 4));
    }
    Ok(out)
}

/// Verifies `SEC_TID_OFFSETS` entries against per-granule data lengths.
pub fn verify_tid_offsets(ends: &[u32], granule_data_lens: &[u32]) -> Result<(), SiftError> {
    if ends.len() != granule_data_lens.len() {
        return Err(corrupt_data("SEC_TID_OFFSETS count mismatch"));
    }
    for (g, (&end, &dlen)) in ends.iter().zip(granule_data_lens.iter()).enumerate() {
        if end == 0 || end > dlen {
            return Err(corrupt_data(format!(
                "SEC_TID_OFFSETS granule {g} end {end} exceeds granule length {dlen}"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// In-memory sorted TidDir (`src/col/f2/tid/dir.c`)
// ---------------------------------------------------------------------------

const TID_DIR_GRANULE_BITS: u32 = 16;
const TID_DIR_GRANULE_MASK: u64 = (1u64 << TID_DIR_GRANULE_BITS) - 1;

/// Sorted `(tid << 16) | granule` binary-search directory (`SiftTidDir`).
#[derive(Clone, Debug, Default)]
pub struct TidDir {
    entries: Vec<u64>,
}

impl TidDir {
    /// Builds a sorted `TidDir` from per-granule TID slices.
    pub fn build(granule_tids: &[&[u64]]) -> Result<Self, SiftError> {
        if granule_tids.len() > (TID_DIR_GRANULE_MASK as usize) + 1 {
            return Err(invalid("TidDir supports at most 65536 granules"));
        }
        let total: usize = granule_tids.iter().map(|s| s.len()).sum();
        let mut entries = Vec::with_capacity(total);
        for (g, tids) in granule_tids.iter().enumerate() {
            for &tid in *tids {
                entries.push((tid << TID_DIR_GRANULE_BITS) | (g as u64));
            }
        }
        entries.sort_unstable();
        Ok(Self { entries })
    }

    /// Returns ascending granule IDs that contain `tid`.
    pub fn granules_for_tid(&self, tid: u64) -> Vec<u32> {
        let lo = self
            .entries
            .partition_point(|&e| (e >> TID_DIR_GRANULE_BITS) < tid);
        let mut out = Vec::new();
        for &e in &self.entries[lo..] {
            if (e >> TID_DIR_GRANULE_BITS) != tid {
                break;
            }
            out.push((e & TID_DIR_GRANULE_MASK) as u32);
        }
        out
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
