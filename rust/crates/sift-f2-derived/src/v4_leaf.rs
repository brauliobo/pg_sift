//! Format 2.5 V4 normalized leaf packer & reader (`src/col/f2/derived/ledger_dir_v4*.c`).
//!
//! Eliminates two historical C bug classes by construction (Blueprint Section 3.2):
//! 1. `V4LeafReadMode::VerifyOnly` vs `DecodeAll(&mut Vec<DerivedRecord>)` —
//!    no nullable `v4_decoded` pointer, making `ledger_dir.c:274` NULL deref
//!    on header-only health checks unrepresentable.
//! 2. `V4LeafPack::try_pack_lz4(host, max_payload, scratch)` — compresses
//!    speculatively into a separate `scratch` buffer and swaps into
//!    `committed_lz4` ONLY on `Ok(clen)` where `clen <= max_payload`, making
//!    `ledger_dir_v4_write.c:143` in-place scratch-overwrite corruption impossible.

use sift_f2_wire::epoch_wire::{
    DERIVED_SLICE_FULL_PART, DERIVED_SLICE_HAS_STAMPS, DERIVED_SLICE_NO_PART, DerivedCompactPart,
    DerivedV4LeafHeader, LOOKUP_CERT_BYTES, SIFT_PART_DESC_WIRE_SIZE, SiftConnStamp,
    SiftDerivedSliceRecord, V4_LEAF_CAP, V4_LEAF_FLAG_LZ4, V4_LEAF_LZ4_CAP,
};
use sift_host::{Host, SiftError};

/// Compression codec abstraction for Format 2.5 V4 leaves and `EpochTree` leaves.
///
/// Automatically implemented for every [`Host`] (e.g. `CAbiHost`), and also
/// implementable independently for pure-Rust `ShadowDisk` testing.
pub trait Lz4Codec {
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError>;
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError>;
}

impl<H: Host + ?Sized> Lz4Codec for H {
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        Host::lz4_compress(self, src, dst)
    }

    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        Host::lz4_decompress(self, src, dst)
    }
}

use crate::record::{DerivedRecord, PartDesc};

pub const V4_FULL_PARTS_CAP: usize = 26;
pub const V4_STAMPS_CAP: usize = 255;

/// Exhaustive read mode for Format 2.5 V4 derived directory leaves.
///
/// Eliminates the `ledger_dir.c:274` NULL-dereference class on header-only
/// health checks: `VerifyOnly` explicitly decodes record 0 on demand to verify
/// `page.ordinal == rec0.link.src_gen as u32` without allocating or reading a
/// nullable output buffer.
#[derive(Debug)]
pub enum V4LeafReadMode<'a> {
    /// Header-only / health check: validates the leaf payload and decodes only
    /// record 0 (when `n > 0`) to return `first_src_gen`.
    VerifyOnly,
    /// Full read: decodes all `n` records into the caller's `Vec<DerivedRecord>`.
    DecodeAll(&'a mut Vec<DerivedRecord>),
}

/// Output summary from decoding or verifying a V4 leaf payload.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct V4LeafDecodeResult {
    pub used_bytes: usize,
    pub first_src_gen: Option<u64>,
}

/// Format 2.5 normalized V4 leaf packer with scratch-safe speculative LZ4 staging.
#[derive(Clone, Debug, Default)]
pub struct V4LeafPack {
    slices: Vec<SiftDerivedSliceRecord>,
    compact: Vec<DerivedCompactPart>,
    full: Vec<PartDesc>,
    stamps: Vec<[SiftConnStamp; 2]>,
    /// Committed LZ4 image for the current accepted record set.
    /// NEVER mutated in place during speculative compression!
    committed_lz4: Option<Vec<u8>>,
}

impl V4LeafPack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.slices.clear();
        self.compact.clear();
        self.full.clear();
        self.stamps.clear();
        self.committed_lz4 = None;
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.slices.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.slices.is_empty()
    }

    #[inline]
    pub fn is_lz4(&self) -> bool {
        self.committed_lz4.is_some()
    }

    #[inline]
    pub fn committed_lz4(&self) -> Option<&[u8]> {
        self.committed_lz4.as_deref()
    }

    #[inline]
    pub fn header(&self) -> DerivedV4LeafHeader {
        DerivedV4LeafHeader {
            ncompact: self.compact.len() as u16,
            nfull: self.full.len() as u16,
            nstamps: self.stamps.len() as u16,
            flags: if self.committed_lz4.is_some() {
                V4_LEAF_FLAG_LZ4
            } else {
                0
            },
        }
    }

    pub fn raw_bytes(&self) -> usize {
        self.slices.len() * SiftDerivedSliceRecord::WIRE_SIZE
            + self.compact.len() * DerivedCompactPart::WIRE_SIZE
            + self.full.len() * SIFT_PART_DESC_WIRE_SIZE
            + self.stamps.len() * LOOKUP_CERT_BYTES
    }

    pub fn disk_bytes(&self) -> usize {
        match &self.committed_lz4 {
            Some(buf) => buf.len(),
            None => self.raw_bytes(),
        }
    }

    pub fn first_src_gen(&self) -> Option<u64> {
        self.slices.first().map(|s| s.src_gen)
    }

    pub fn serialize_raw(&self) -> Result<Vec<u8>, SiftError> {
        let mut raw = vec![0u8; self.raw_bytes()];
        let mut off = 0usize;
        encode_packed(
            &mut raw,
            &mut off,
            &self.slices,
            SiftDerivedSliceRecord::WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(
            &mut raw,
            &mut off,
            &self.compact,
            DerivedCompactPart::WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(
            &mut raw,
            &mut off,
            &self.full,
            SIFT_PART_DESC_WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(
            &mut raw,
            &mut off,
            &self.stamps,
            LOOKUP_CERT_BYTES,
            |st, b| {
                st[0].encode(&mut b[..16])?;
                st[1].encode(&mut b[16..32])
            },
        )?;
        Ok(raw)
    }

    /// Speculative LZ4 compression writing into caller-supplied `scratch`.
    ///
    /// Swaps into `self.committed_lz4` ONLY on `Ok(clen)` where `clen > 0` and
    /// `clen <= max_payload`. On overflow or host error, `self.committed_lz4`
    /// remains 100% untouched (eliminates `ledger_dir_v4_write.c:143`).
    pub fn try_pack_lz4<C: Lz4Codec + ?Sized>(
        &mut self,
        codec: &C,
        max_payload: usize,
        scratch: &mut Vec<u8>,
    ) -> bool {
        let Ok(raw) = self.serialize_raw() else {
            return false;
        };
        if raw.is_empty() || max_payload == 0 {
            return false;
        }
        scratch.resize(max_payload, 0);
        match codec.lz4_compress(&raw, scratch) {
            Ok(clen) if clen > 0 && clen <= max_payload => {
                scratch.truncate(clen);
                let dst = self.committed_lz4.get_or_insert_with(Vec::new);
                dst.clear();
                dst.extend_from_slice(scratch);
                true
            }
            _ => false,
        }
    }

    /// Attempts to append `record` into the V4 leaf within `max_payload` bytes.
    ///
    /// If adding `record` exceeds both raw and LZ4 capacities, rolls back the
    /// metadata vectors while leaving any previously committed LZ4 image intact.
    pub fn try_add<C: Lz4Codec + ?Sized>(
        &mut self,
        codec: &C,
        record: &DerivedRecord,
        max_payload: usize,
        allow_lz4: bool,
        scratch: &mut Vec<u8>,
    ) -> bool {
        let max_n = if allow_lz4 {
            V4_LEAF_LZ4_CAP
        } else {
            V4_LEAF_CAP
        };
        if self.slices.len() >= max_n {
            return false;
        }

        let prev_n = self.slices.len();
        let prev_ncompact = self.compact.len();
        let prev_nfull = self.full.len();
        let prev_nstamps = self.stamps.len();

        let mut slice_flags = 0u16;
        let mut add_stamp: Option<[SiftConnStamp; 2]> = None;
        if record.stamps_nonzero() {
            let st_idx = match self.stamps.iter().position(|s| *s == record.lookup_stamp) {
                Some(idx) => idx,
                None => {
                    if self.stamps.len() >= V4_STAMPS_CAP {
                        return false;
                    }
                    add_stamp = Some(record.lookup_stamp);
                    self.stamps.len()
                }
            };
            slice_flags |= DERIVED_SLICE_HAS_STAMPS | ((st_idx as u16) << 8);
        }

        let mut add_compact: Option<DerivedCompactPart> = None;
        let mut add_full: Option<PartDesc> = None;
        let part_slot: u16;
        if record.link.derived_gen == 0 && record.part.is_zero() {
            part_slot = DERIVED_SLICE_NO_PART;
        } else if let Some(cp) = record.part.to_compact(record.link.derived_gen) {
            let c_idx = match self.compact.iter().position(|c| *c == cp) {
                Some(idx) => idx,
                None => {
                    if self.compact.len() >= V4_LEAF_LZ4_CAP {
                        return false;
                    }
                    add_compact = Some(cp);
                    self.compact.len()
                }
            };
            part_slot = c_idx as u16;
        } else {
            let f_idx = match self.full.iter().position(|p| *p == record.part) {
                Some(idx) => idx,
                None => {
                    if self.full.len() >= V4_FULL_PARTS_CAP {
                        return false;
                    }
                    add_full = Some(record.part);
                    self.full.len()
                }
            };
            part_slot = f_idx as u16;
            slice_flags |= DERIVED_SLICE_FULL_PART;
        }

        if let Some(cp) = add_compact {
            self.compact.push(cp);
        }
        if let Some(fp) = add_full {
            self.full.push(fp);
        }
        if let Some(st) = add_stamp {
            self.stamps.push(st);
        }
        self.slices.push(SiftDerivedSliceRecord {
            src_gen: record.link.src_gen,
            derived_gen: record.link.derived_gen,
            src_dv_gen: record.link.src_dv_gen,
            src_ndead: record.link.src_ndead,
            flags: record.link.flags,
            granule: record.granule,
            payload_slice: record.payload_slice,
            nrows_lo: record.part.nrows as u32,
            part_slot,
            slice_flags,
        });

        let raw_len = self.raw_bytes();
        if raw_len <= max_payload && self.slices.len() <= V4_LEAF_CAP {
            self.committed_lz4 = None;
            return true;
        }
        if allow_lz4 && self.try_pack_lz4(codec, max_payload, scratch) {
            return true;
        }

        // Roll back metadata; `self.committed_lz4` was never touched on failure!
        self.slices.truncate(prev_n);
        self.compact.truncate(prev_ncompact);
        self.full.truncate(prev_nfull);
        self.stamps.truncate(prev_nstamps);
        false
    }

    /// Serializes `DerivedV4LeafHeader` + leaf body (raw or committed LZ4) into `dst`.
    pub fn emit(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let body_len = self.disk_bytes();
        let total = DerivedV4LeafHeader::WIRE_SIZE + body_len;
        if dst.len() < total {
            return Err(SiftError::InvalidParam {
                msg: format!("V4 leaf emit buffer too short: {} < {total}", dst.len()),
            });
        }
        self.header()
            .encode(&mut dst[..DerivedV4LeafHeader::WIRE_SIZE])?;
        if let Some(lz4) = &self.committed_lz4 {
            dst[DerivedV4LeafHeader::WIRE_SIZE..total].copy_from_slice(lz4);
        } else {
            let raw = self.serialize_raw()?;
            dst[DerivedV4LeafHeader::WIRE_SIZE..total].copy_from_slice(&raw);
        }
        Ok(total)
    }
}

fn decode_v4_slice(
    blkno: u32,
    s: &SiftDerivedSliceRecord,
    compact_base: &[u8],
    ncompact: u16,
    full_base: &[u8],
    nfull: u16,
    stamps_base: &[u8],
    nstamps: u16,
) -> Result<DerivedRecord, SiftError> {
    let mut out = DerivedRecord::default();
    out.link.src_gen = s.src_gen;
    out.link.derived_gen = s.derived_gen;
    out.link.src_dv_gen = s.src_dv_gen;
    out.link.src_ndead = s.src_ndead;
    out.link.flags = s.flags;
    out.granule = s.granule;
    out.payload_slice = s.payload_slice;

    if s.part_slot == DERIVED_SLICE_NO_PART {
        if (s.slice_flags & DERIVED_SLICE_FULL_PART) != 0 {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an invalid Format 2.5 slice part slot."),
                detail: String::new(),
            });
        }
    } else if (s.slice_flags & DERIVED_SLICE_FULL_PART) != 0 {
        if s.part_slot >= nfull {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an out-of-range Format 2.5 full part slot."),
                detail: format!("slot={} nfull={nfull}", s.part_slot),
            });
        }
        let off = usize::from(s.part_slot) * SIFT_PART_DESC_WIRE_SIZE;
        out.part = PartDesc::decode(&full_base[off..off + SIFT_PART_DESC_WIRE_SIZE])?;
    } else {
        if s.part_slot >= ncompact {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an out-of-range Format 2.5 compact part slot."),
                detail: format!("slot={} ncompact={ncompact}", s.part_slot),
            });
        }
        let off = usize::from(s.part_slot) * DerivedCompactPart::WIRE_SIZE;
        let cp =
            DerivedCompactPart::decode(&compact_base[off..off + DerivedCompactPart::WIRE_SIZE])?;
        out.part = PartDesc::from_compact(s.derived_gen, s.nrows_lo, cp);
    }

    if (s.slice_flags & DERIVED_SLICE_HAS_STAMPS) != 0 {
        let st_idx = s.slice_flags >> 8;
        if st_idx >= nstamps {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an out-of-range Format 2.5 lookup stamp slot."),
                detail: format!("st_idx={st_idx} nstamps={nstamps}"),
            });
        }
        let off = usize::from(st_idx) * LOOKUP_CERT_BYTES;
        out.lookup_stamp[0] = SiftConnStamp::decode(&stamps_base[off..off + 16])?;
        out.lookup_stamp[1] = SiftConnStamp::decode(&stamps_base[off + 16..off + 32])?;
    }
    Ok(out)
}

enum PreparedBody<'a> {
    Borrowed(&'a [u8]),
    Decompressed(Vec<u8>),
}

impl<'a> PreparedBody<'a> {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Decompressed(v) => v.as_slice(),
        }
    }
}

fn prepare_v4_leaf<'a, C: Lz4Codec + ?Sized>(
    codec: &C,
    blkno: u32,
    payload: &'a [u8],
    n: usize,
) -> Result<(DerivedV4LeafHeader, PreparedBody<'a>, usize), SiftError> {
    if payload.len() < DerivedV4LeafHeader::WIRE_SIZE || n > V4_LEAF_LZ4_CAP {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} has a truncated Format 2.5 derived leaf."),
            detail: format!("payload_len={} n={n}", payload.len()),
        });
    }
    let hdr = DerivedV4LeafHeader::decode(payload)?;
    let raw_need = hdr
        .raw_body_bytes(n)
        .ok_or_else(|| SiftError::CorruptIndex {
            msg: format!("Block {blkno} Format 2.5 leaf size overflow."),
            detail: String::new(),
        })?;
    let body_slice = &payload[DerivedV4LeafHeader::WIRE_SIZE..];
    if (hdr.flags & V4_LEAF_FLAG_LZ4) != 0 {
        if raw_need == 0 || body_slice.is_empty() {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has an empty LZ4 Format 2.5 derived leaf."),
                detail: String::new(),
            });
        }
        let mut raw = vec![0u8; raw_need];
        codec
            .lz4_decompress(body_slice, &mut raw)
            .map_err(|_| SiftError::CorruptIndex {
                msg: format!("Block {blkno} has a corrupted LZ4 Format 2.5 derived leaf."),
                detail: String::new(),
            })?;
        Ok((hdr, PreparedBody::Decompressed(raw), payload.len()))
    } else {
        let total = DerivedV4LeafHeader::WIRE_SIZE
            .checked_add(raw_need)
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: format!("Block {blkno} Format 2.5 leaf payload overflow."),
                detail: String::new(),
            })?;
        if n > V4_LEAF_CAP || total > payload.len() {
            return Err(SiftError::CorruptIndex {
                msg: format!("Block {blkno} has a Format 2.5 derived leaf payload overflow."),
                detail: format!("n={n} need={total} avail={}", payload.len()),
            });
        }
        Ok((hdr, PreparedBody::Borrowed(&body_slice[..raw_need]), total))
    }
}

/// Decodes a single slice record at `idx` from a Format 2.5 V4 leaf payload.
pub fn decode_v4_leaf_one<C: Lz4Codec + ?Sized>(
    codec: &C,
    blkno: u32,
    payload: &[u8],
    n: usize,
    idx: usize,
) -> Result<DerivedRecord, SiftError> {
    if n == 0 || idx >= n || n > V4_LEAF_LZ4_CAP {
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blkno} has an invalid Format 2.5 derived leaf index."),
            detail: format!("idx={idx} n={n}"),
        });
    }
    let (hdr, body, _) = prepare_v4_leaf(codec, blkno, payload, n)?;
    let raw = body.as_slice();
    let slices_end = n * SiftDerivedSliceRecord::WIRE_SIZE;
    let compact_end = slices_end + usize::from(hdr.ncompact) * DerivedCompactPart::WIRE_SIZE;
    let full_end = compact_end + usize::from(hdr.nfull) * SIFT_PART_DESC_WIRE_SIZE;
    let slice_off = idx * SiftDerivedSliceRecord::WIRE_SIZE;
    let s = SiftDerivedSliceRecord::decode(
        &raw[slice_off..slice_off + SiftDerivedSliceRecord::WIRE_SIZE],
    )?;
    decode_v4_slice(
        blkno,
        &s,
        &raw[slices_end..compact_end],
        hdr.ncompact,
        &raw[compact_end..full_end],
        hdr.nfull,
        &raw[full_end..],
        hdr.nstamps,
    )
}

/// Decodes or verifies a Format 2.5 V4 leaf payload using the exhaustive
/// [`V4LeafReadMode`] enum (eliminating NULL-deref on `VerifyOnly` checks).
pub fn decode_v4_leaf<C: Lz4Codec + ?Sized>(
    codec: &C,
    blkno: u32,
    payload: &[u8],
    n: usize,
    mode: V4LeafReadMode<'_>,
) -> Result<V4LeafDecodeResult, SiftError> {
    let (hdr, body, used_bytes) = prepare_v4_leaf(codec, blkno, payload, n)?;
    let raw = body.as_slice();
    let slices_end = n * SiftDerivedSliceRecord::WIRE_SIZE;
    let compact_end = slices_end + usize::from(hdr.ncompact) * DerivedCompactPart::WIRE_SIZE;
    let full_end = compact_end + usize::from(hdr.nfull) * SIFT_PART_DESC_WIRE_SIZE;
    let compact_base = &raw[slices_end..compact_end];
    let full_base = &raw[compact_end..full_end];
    let stamps_base = &raw[full_end..];

    match mode {
        V4LeafReadMode::VerifyOnly => {
            if n == 0 {
                return Ok(V4LeafDecodeResult {
                    used_bytes,
                    first_src_gen: None,
                });
            }
            let s0 = SiftDerivedSliceRecord::decode(&raw[..SiftDerivedSliceRecord::WIRE_SIZE])?;
            let rec0 = decode_v4_slice(
                blkno,
                &s0,
                compact_base,
                hdr.ncompact,
                full_base,
                hdr.nfull,
                stamps_base,
                hdr.nstamps,
            )?;
            Ok(V4LeafDecodeResult {
                used_bytes,
                first_src_gen: Some(rec0.link.src_gen),
            })
        }
        V4LeafReadMode::DecodeAll(out) => {
            out.reserve(n);
            let mut first_src_gen = None;
            for i in 0..n {
                let off = i * SiftDerivedSliceRecord::WIRE_SIZE;
                let s = SiftDerivedSliceRecord::decode(
                    &raw[off..off + SiftDerivedSliceRecord::WIRE_SIZE],
                )?;
                let rec = decode_v4_slice(
                    blkno,
                    &s,
                    compact_base,
                    hdr.ncompact,
                    full_base,
                    hdr.nfull,
                    stamps_base,
                    hdr.nstamps,
                )?;
                if i == 0 {
                    first_src_gen = Some(rec.link.src_gen);
                }
                out.push(rec);
            }
            Ok(V4LeafDecodeResult {
                used_bytes,
                first_src_gen,
            })
        }
    }
}

fn encode_packed<T>(
    raw: &mut [u8],
    off: &mut usize,
    items: &[T],
    stride: usize,
    mut enc: impl FnMut(&T, &mut [u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    for item in items {
        enc(item, &mut raw[*off..*off + stride])?;
        *off += stride;
    }
    Ok(())
}
