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

pub(crate) const V4_FULL_PARTS_CAP: usize = 26;
pub(crate) const V4_STAMPS_CAP: usize = 255;

/// Exhaustive read mode for Format 2.5 V4 derived directory leaves.
///
/// Eliminates the `ledger_dir.c:274` NULL-dereference class on header-only
/// health checks: `VerifyOnly` explicitly decodes record 0 on demand to verify
/// `page.ordinal == rec0.link.src_gen as u32` without allocating or reading a
/// nullable output buffer.
#[derive(Debug)]
pub(crate) enum V4LeafReadMode<'a> {
    /// Header-only / health check: validates the leaf payload and decodes only
    /// record 0 (when `n > 0`) to return `first_src_gen`.
    VerifyOnly,
    /// Full read: decodes all `n` records into the caller's `Vec<DerivedRecord>`.
    DecodeAll(&'a mut Vec<DerivedRecord>),
}

/// Output summary from decoding or verifying a V4 leaf payload.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct V4LeafDecodeResult {
    pub used_bytes: usize,
    pub first_src_gen: Option<u64>,
}

/// Format 2.5 normalized V4 leaf packer with scratch-safe speculative LZ4 staging.
#[derive(Clone, Debug, Default)]
pub(crate) struct V4LeafPack {
    slices: Vec<SiftDerivedSliceRecord>,
    compact: Vec<DerivedCompactPart>,
    full: Vec<PartDesc>,
    stamps: Vec<[SiftConnStamp; 2]>,
    /// Committed LZ4 image for the current accepted record set.
    /// NEVER mutated in place during speculative compression!
    committed_lz4: Vec<u8>,
    has_lz4: bool,
}

/// Reusable scratch buffers for [`V4LeafPack::pack_raw_slice`] to avoid
/// per-leaf and per-LZ4-attempt heap allocations.
#[derive(Default)]
pub(crate) struct V4PackScratch {
    pub(crate) pack: V4LeafPack,
    raw_buf: Vec<u8>,
    lz4_buf: Vec<u8>,
    marks: Vec<(usize, usize, usize)>,
}

impl V4PackScratch {
    pub(crate) fn emit(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.pack.emit(dst, &mut self.raw_buf)
    }
}

impl V4LeafPack {
    pub fn clear(&mut self) {
        self.slices.clear();
        self.compact.clear();
        self.full.clear();
        self.stamps.clear();
        self.committed_lz4.clear();
        self.has_lz4 = false;
    }

    #[inline]
    pub fn header(&self) -> DerivedV4LeafHeader {
        DerivedV4LeafHeader {
            ncompact: self.compact.len() as u16,
            nfull: self.full.len() as u16,
            nstamps: self.stamps.len() as u16,
            flags: if self.has_lz4 { V4_LEAF_FLAG_LZ4 } else { 0 },
        }
    }

    pub(crate) fn raw_bytes(&self) -> usize {
        raw_bytes_for(
            self.slices.len(),
            self.compact.len(),
            self.full.len(),
            self.stamps.len(),
        )
    }

    pub(crate) fn disk_bytes(&self) -> usize {
        if self.has_lz4 {
            self.committed_lz4.len()
        } else {
            self.raw_bytes()
        }
    }

    fn serialize_prefix_into(
        &self,
        ns: usize,
        nc: usize,
        nf: usize,
        nst: usize,
        raw: &mut Vec<u8>,
    ) -> Result<(), SiftError> {
        let need = raw_bytes_for(ns, nc, nf, nst);
        raw.resize(need, 0);
        let mut off = 0usize;
        encode_packed(
            raw,
            &mut off,
            &self.slices[..ns],
            SiftDerivedSliceRecord::WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(
            raw,
            &mut off,
            &self.compact[..nc],
            DerivedCompactPart::WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(
            raw,
            &mut off,
            &self.full[..nf],
            SIFT_PART_DESC_WIRE_SIZE,
            |x, b| x.encode(b),
        )?;
        encode_packed(raw, &mut off, &self.stamps[..nst], LOOKUP_CERT_BYTES, |st, b| {
            st[0].encode(&mut b[..16])?;
            st[1].encode(&mut b[16..32])
        })?;
        Ok(())
    }

    /// Speculative LZ4 compression of the first `ns` slices using caller-supplied
    /// scratch buffers. Commits into `self.committed_lz4` ONLY on `Ok(clen)` where
    /// `0 < clen <= max_payload`.
    fn try_pack_lz4_prefix<C: Lz4Codec + ?Sized>(
        &mut self,
        ns: usize,
        marks: &[(usize, usize, usize)],
        codec: &C,
        max_payload: usize,
        raw_buf: &mut Vec<u8>,
        lz4_buf: &mut Vec<u8>,
    ) -> bool {
        if ns == 0 || max_payload == 0 {
            return false;
        }
        let (nc, nf, nst) = marks[ns - 1];
        if self
            .serialize_prefix_into(ns, nc, nf, nst, raw_buf)
            .is_err()
        {
            return false;
        }
        if raw_buf.is_empty() {
            return false;
        }
        lz4_buf.resize(max_payload, 0);
        match codec.lz4_compress(raw_buf, lz4_buf) {
            Ok(clen) if clen > 0 && clen <= max_payload => {
                self.committed_lz4.clear();
                self.committed_lz4.extend_from_slice(&lz4_buf[..clen]);
                self.has_lz4 = true;
                true
            }
            _ => false,
        }
    }

    fn try_push_meta(&mut self, record: &DerivedRecord) -> bool {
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
        true
    }

    fn truncate_to(&mut self, ns: usize, marks: &[(usize, usize, usize)]) {
        if ns == 0 {
            self.slices.clear();
            self.compact.clear();
            self.full.clear();
            self.stamps.clear();
        } else {
            let (nc, nf, nst) = marks[ns - 1];
            self.slices.truncate(ns);
            self.compact.truncate(nc);
            self.full.truncate(nf);
            self.stamps.truncate(nst);
        }
    }

    /// Packs the maximal prefix of `raws` fitting within `max_payload` bytes.
    ///
    /// When `exact_only` is true, returns `raws.len()` if all records fit or `0`
    /// immediately without binary searching a shorter prefix (used for coalescing
    /// and single-root-leaf checks).
    ///
    /// When `allow_lz4` is enabled and raw size exceeds `max_payload`, attempts
    /// the full candidate chunk first and falls back to binary search (`O(log L)`
    /// LZ4 calls instead of `O(L)`), reusing scratch buffers across attempts.
    pub(crate) fn pack_raw_slice<C: Lz4Codec + ?Sized>(
        scratch: &mut V4PackScratch,
        codec: &C,
        raws: &[[u8; 384]],
        max_payload: usize,
        allow_lz4: bool,
        exact_only: bool,
    ) -> Result<usize, SiftError> {
        let V4PackScratch {
            pack,
            raw_buf,
            lz4_buf,
            marks,
        } = scratch;
        pack.clear();
        marks.clear();

        let max_n = if allow_lz4 {
            V4_LEAF_LZ4_CAP
        } else {
            V4_LEAF_CAP
        };
        if exact_only && raws.len() > max_n {
            return Ok(0);
        }
        let limit = raws.len().min(max_n);
        let mut raw_fit = 0usize;

        for r in &raws[..limit] {
            let rec = DerivedRecord::decode(r)?;
            let prev = (
                pack.slices.len(),
                pack.compact.len(),
                pack.full.len(),
                pack.stamps.len(),
            );
            if !pack.try_push_meta(&rec) {
                break;
            }
            let raw_len = pack.raw_bytes();
            if raw_len <= max_payload && pack.slices.len() <= V4_LEAF_CAP {
                raw_fit = pack.slices.len();
                marks.push((pack.compact.len(), pack.full.len(), pack.stamps.len()));
            } else if !allow_lz4 {
                pack.slices.truncate(prev.0);
                pack.compact.truncate(prev.1);
                pack.full.truncate(prev.2);
                pack.stamps.truncate(prev.3);
                break;
            } else {
                marks.push((pack.compact.len(), pack.full.len(), pack.stamps.len()));
            }
        }

        let cand = pack.slices.len();
        if exact_only && cand < raws.len() {
            return Ok(0);
        }
        if cand == 0 || cand == raw_fit {
            return Ok(cand);
        }

        if pack.try_pack_lz4_prefix(cand, marks, codec, max_payload, raw_buf, lz4_buf) {
            return Ok(cand);
        }
        if exact_only {
            return Ok(0);
        }

        let mut lo = raw_fit;
        let mut hi = cand;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if pack.try_pack_lz4_prefix(mid, marks, codec, max_payload, raw_buf, lz4_buf) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        pack.truncate_to(lo, marks);
        if lo == raw_fit {
            pack.has_lz4 = false;
            pack.committed_lz4.clear();
        }
        Ok(lo)
    }

    /// Serializes `DerivedV4LeafHeader` + leaf body (raw or committed LZ4) into `dst`.
    pub fn emit(&self, dst: &mut [u8], raw_buf: &mut Vec<u8>) -> Result<usize, SiftError> {
        let body_len = self.disk_bytes();
        let total = DerivedV4LeafHeader::WIRE_SIZE + body_len;
        if dst.len() < total {
            return Err(SiftError::invalid(format!(
                "V4 leaf emit buffer too short: {} < {total}",
                dst.len()
            )));
        }
        self.header()
            .encode(&mut dst[..DerivedV4LeafHeader::WIRE_SIZE])?;
        if self.has_lz4 {
            dst[DerivedV4LeafHeader::WIRE_SIZE..total].copy_from_slice(&self.committed_lz4);
        } else {
            self.serialize_prefix_into(
                self.slices.len(),
                self.compact.len(),
                self.full.len(),
                self.stamps.len(),
                raw_buf,
            )?;
            dst[DerivedV4LeafHeader::WIRE_SIZE..total].copy_from_slice(raw_buf);
        }
        Ok(total)
    }
}

#[inline]
fn raw_bytes_for(ns: usize, nc: usize, nf: usize, nst: usize) -> usize {
    ns * SiftDerivedSliceRecord::WIRE_SIZE
        + nc * DerivedCompactPart::WIRE_SIZE
        + nf * SIFT_PART_DESC_WIRE_SIZE
        + nst * LOOKUP_CERT_BYTES
}

struct DecodeV4SliceArgs<'a0, 'a1, 'a2, 'a3> {
    blkno: u32,
    s: &'a0 SiftDerivedSliceRecord,
    compact_base: &'a1 [u8],
    ncompact: u16,
    full_base: &'a2 [u8],
    nfull: u16,
    stamps_base: &'a3 [u8],
    nstamps: u16,
}
fn decode_v4_slice(
    DecodeV4SliceArgs {
        blkno,
        s,
        compact_base,
        ncompact,
        full_base,
        nfull,
        stamps_base,
        nstamps,
    }: DecodeV4SliceArgs<'_, '_, '_, '_>,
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
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has an invalid Format 2.5 slice part slot."
            )));
        }
    } else if (s.slice_flags & DERIVED_SLICE_FULL_PART) != 0 {
        if s.part_slot >= nfull {
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has an out-of-range Format 2.5 full part slot."
            ))
            .with_detail(format!("slot={} nfull={nfull}", s.part_slot)));
        }
        let off = usize::from(s.part_slot) * SIFT_PART_DESC_WIRE_SIZE;
        out.part = PartDesc::decode(&full_base[off..off + SIFT_PART_DESC_WIRE_SIZE])?;
    } else {
        if s.part_slot >= ncompact {
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has an out-of-range Format 2.5 compact part slot."
            ))
            .with_detail(format!("slot={} ncompact={ncompact}", s.part_slot)));
        }
        let off = usize::from(s.part_slot) * DerivedCompactPart::WIRE_SIZE;
        let cp =
            DerivedCompactPart::decode(&compact_base[off..off + DerivedCompactPart::WIRE_SIZE])?;
        out.part = PartDesc::from_compact(s.derived_gen, s.nrows_lo, cp);
    }

    if (s.slice_flags & DERIVED_SLICE_HAS_STAMPS) != 0 {
        let st_idx = s.slice_flags >> 8;
        if st_idx >= nstamps {
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has an out-of-range Format 2.5 lookup stamp slot."
            ))
            .with_detail(format!("st_idx={st_idx} nstamps={nstamps}")));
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
        return Err(SiftError::corrupt_index(format!(
            "Block {blkno} has a truncated Format 2.5 derived leaf."
        ))
        .with_detail(format!("payload_len={} n={n}", payload.len())));
    }
    let hdr = DerivedV4LeafHeader::decode(payload)?;
    let raw_need = hdr.raw_body_bytes(n).ok_or_else(|| {
        SiftError::corrupt_index(format!("Block {blkno} Format 2.5 leaf size overflow."))
    })?;
    let body_slice = &payload[DerivedV4LeafHeader::WIRE_SIZE..];
    if (hdr.flags & V4_LEAF_FLAG_LZ4) != 0 {
        if raw_need == 0 || body_slice.is_empty() {
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has an empty LZ4 Format 2.5 derived leaf."
            )));
        }
        let mut raw = vec![0u8; raw_need];
        codec.lz4_decompress(body_slice, &mut raw).map_err(|_| {
            SiftError::corrupt_index(format!(
                "Block {blkno} has a corrupted LZ4 Format 2.5 derived leaf."
            ))
        })?;
        Ok((hdr, PreparedBody::Decompressed(raw), payload.len()))
    } else {
        let total = DerivedV4LeafHeader::WIRE_SIZE
            .checked_add(raw_need)
            .ok_or_else(|| {
                SiftError::corrupt_index(format!("Block {blkno} Format 2.5 leaf payload overflow."))
            })?;
        if n > V4_LEAF_CAP || total > payload.len() {
            return Err(SiftError::corrupt_index(format!(
                "Block {blkno} has a Format 2.5 derived leaf payload overflow."
            ))
            .with_detail(format!("n={n} need={total} avail={}", payload.len())));
        }
        Ok((hdr, PreparedBody::Borrowed(&body_slice[..raw_need]), total))
    }
}

/// Decodes a single slice record at `idx` from a Format 2.5 V4 leaf payload.
pub(crate) fn decode_v4_leaf_one<C: Lz4Codec + ?Sized>(
    codec: &C,
    blkno: u32,
    payload: &[u8],
    n: usize,
    idx: usize,
) -> Result<DerivedRecord, SiftError> {
    if n == 0 || idx >= n || n > V4_LEAF_LZ4_CAP {
        return Err(SiftError::corrupt_index(format!(
            "Block {blkno} has an invalid Format 2.5 derived leaf index."
        ))
        .with_detail(format!("idx={idx} n={n}")));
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
    decode_v4_slice(DecodeV4SliceArgs {
        blkno,
        s: &s,
        compact_base: &raw[slices_end..compact_end],
        ncompact: hdr.ncompact,
        full_base: &raw[compact_end..full_end],
        nfull: hdr.nfull,
        stamps_base: &raw[full_end..],
        nstamps: hdr.nstamps,
    })
}

/// Decodes or verifies a Format 2.5 V4 leaf payload using the exhaustive
/// [`V4LeafReadMode`] enum (eliminating NULL-deref on `VerifyOnly` checks).
pub(crate) fn decode_v4_leaf<C: Lz4Codec + ?Sized>(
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
            let rec0 = decode_v4_slice(DecodeV4SliceArgs {
                blkno,
                s: &s0,
                compact_base,
                ncompact: hdr.ncompact,
                full_base,
                nfull: hdr.nfull,
                stamps_base,
                nstamps: hdr.nstamps,
            })?;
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
                let rec = decode_v4_slice(DecodeV4SliceArgs {
                    blkno,
                    s: &s,
                    compact_base,
                    ncompact: hdr.ncompact,
                    full_base,
                    nfull: hdr.nfull,
                    stamps_base,
                    nstamps: hdr.nstamps,
                })?;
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
