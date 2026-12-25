//! Durable transformation log wire headers (`TRMR`, `TRME` ver 1/2, `TRMC`)
//! matching `src/col/f2/compact/transform_log.{h,c}`.

use sift_host::SiftError;

use crate::le;
use crate::page::crc32c;

pub const SIFT_TRANSFORM_ROOT_MAGIC: u32 = 0x5452_4D52; // "TRMR"
pub const SIFT_TRANSFORM_EVENT_MAGIC: u32 = 0x5452_4D45; // "TRME"
pub const SIFT_TRANSFORM_CORR_MAGIC: u32 = 0x5452_4D43; // "TRMC"
pub const SIFT_TRANSFORM_VERSION: u16 = 1;
pub const SIFT_TRANSFORM_VERSION_V2: u16 = 2;
pub const SIFT_TRANSFORM_DICT_CAP: u64 = 2u64 << 20;
pub const SIFT_TRANSFORM_CORR_CAP: u64 = 2u64 << 20;
pub const SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN: u32 = 8;

// Event flags
pub const SIFT_XFORM_F_COMPLETE_SRC: u16 = 1u16 << 0;
pub const SIFT_XFORM_F_COMPLETE_DST: u16 = 1u16 << 1;
pub const SIFT_XFORM_F_WHOLE_UNION: u16 = 1u16 << 2;
pub const SIFT_XFORM_F_EXACT_RUNS: u16 = 1u16 << 3;
pub const SIFT_XFORM_F_DV_EXCISED: u16 = 1u16 << 4;
pub const SIFT_XFORM_F_DELTA_FOLDED: u16 = 1u16 << 5;
pub const SIFT_XFORM_F_COMPLETE_CORR: u16 = 1u16 << 6;
pub const SIFT_XFORM_F_ABORTED_REMOVED: u16 = 1u16 << 7;
pub const SIFT_XFORM_F_PARTIAL_RUNS: u16 = 1u16 << 8;
pub const SIFT_XFORM_F_COL_LINEAGE: u16 = 1u16 << 9;

// Per-part flags
pub const SIFT_XFORM_PART_FOLDED: u32 = 1u32 << 0;
pub const SIFT_XFORM_PART_DICT_IDENTITY: u32 = 1u32 << 1;
pub const SIFT_XFORM_PART_DV_SETTLED: u32 = 1u32 << 2;
pub const SIFT_XFORM_PART_HAS_DV: u32 = 1u32 << 3;

// Per-run flags
pub const SIFT_XFORM_RUN_EXACT: u32 = 1u32 << 0;
pub const SIFT_XFORM_RUN_DV_EXCISED: u32 = 1u32 << 1;
pub const SIFT_XFORM_RUN_DELTA_FOLDED: u32 = 1u32 << 2;
pub const SIFT_XFORM_RUN_COL_LINEAGE: u32 = 1u32 << 3;

// Per-dict flags
pub const SIFT_XFORM_DICT_IDENTITY: u16 = 1u16 << 0;
pub const SIFT_XFORM_DICT_REMAPPED: u16 = 1u16 << 1;
pub const SIFT_XFORM_DICT_UNAVAILABLE: u16 = 1u16 << 2;

// Per-state flags
pub const SIFT_XFORM_STATE_PART_FOLD: u32 = 1u32 << 0;
pub const SIFT_XFORM_STATE_GRAN_FOLD: u32 = 1u32 << 1;
pub const SIFT_XFORM_STATE_OVERFLOW: u32 = 1u32 << 2;
pub const SIFT_XFORM_STATE_COL_LINEAGE: u32 = 1u32 << 3;

// Correction kinds and flags
pub const SIFT_XFORM_CORR_SIGNED: u16 = 1;
pub const SIFT_XFORM_CORR_DELETE: u16 = 3;
pub const SIFT_XFORM_CORR_PREAGG_SUB: u16 = 4;
pub const SIFT_XFORM_CORR_PREAGG_ADD: u16 = 5;
pub const SIFT_XFORM_CORR_F_DV: u16 = 1u16 << 0;
pub const SIFT_XFORM_CORR_F_CD: u16 = 1u16 << 1;

pub const TRME_CRC_OFF: usize = 12;
pub const TRME_CRC_FROM: usize = 16;

pub use sift_abi::align::align8_u64 as align8;

#[inline]
pub const fn transform_corr_payload_stride(len: u32) -> u32 {
    (len + 7) & !7
}

#[inline]
pub const fn xform_state_pack_cols(col_off: u32, col_count: u32) -> u64 {
    ((col_count as u64) << 32) | (col_off as u64)
}

#[inline]
pub const fn xform_state_unpack_cols(packed: u64) -> (u32, u32) {
    ((packed & u32::MAX as u64) as u32, (packed >> 32) as u32)
}

/// 48-byte transformation log root header (`SiftTransformRoot`, `"TRMR"`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformRoot {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub next_seq: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub by_output_blk: u32,
    pub by_sequence_blk: u32,
    pub directory_gen: u64,
}

crate::impl_wire_codec!(
    SiftTransformRoot,
    size = 48,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        flags: u16 => 6,
        next_seq: u64 => 8,
        first_seq: u64 => 16,
        last_seq: u64 => 24,
        by_output_blk: u32 => 32,
        by_sequence_blk: u32 => 36,
        directory_gen: u64 => 40,
    ]
);

/// 80-byte transformation event header (`SiftTransformEvent`, `"TRME"` ver 1/2).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformEvent {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub bytes: u32,
    pub crc32c: u32,
    pub seq: u64,
    pub manifest_before: u64,
    pub manifest_after: u64,
    pub part_id: u64,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncorrections: u32,
    /// v1: 0; v2: trailing `SiftTransformColDigest` count (8-byte aligned after `codes[]`).
    pub ncol_digests: u32,
}

crate::impl_wire_codec!(
    SiftTransformEvent,
    size = 80,
    fields = [
        magic: u32 => 0,
        version: u16 => 4,
        flags: u16 => 6,
        bytes: u32 => 8,
        crc32c: u32 => 12,
        seq: u64 => 16,
        manifest_before: u64 => 24,
        manifest_after: u64 => 32,
        part_id: u64 => 40,
        nsrc: u32 => 48,
        nout: u32 => 52,
        nruns: u32 => 56,
        nstates: u32 => 60,
        ndicts: u32 => 64,
        ncodes: u32 => 68,
        ncorrections: u32 => 72,
        ncol_digests: u32 => 76,
    ]
);

/// 48-byte source/output part descriptor (`SiftTransformPart`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformPart {
    pub generation: u64,
    pub rows: u64,
    pub ndead: u64,
    pub dv_gen: u64,
    pub delta_digest: u64,
    pub ngranules: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftTransformPart,
    size = 48,
    fields = [
        generation: u64 => 0,
        rows: u64 => 8,
        ndead: u64 => 16,
        dv_gen: u64 => 24,
        delta_digest: u64 => 32,
        ngranules: u32 => 40,
        flags: u32 => 44,
    ]
);

/// 24-byte granule run entry (`SiftTransformRun`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformRun {
    pub src_idx: u32,
    pub src_first: u32,
    pub dst_idx: u32,
    pub dst_first: u32,
    pub count: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftTransformRun,
    size = 24,
    fields = [
        src_idx: u32 => 0,
        src_first: u32 => 4,
        dst_idx: u32 => 8,
        dst_first: u32 => 12,
        count: u32 => 16,
        flags: u32 => 20,
    ]
);

/// 24-byte dictionary remap entry (`SiftTransformDict`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformDict {
    pub src_idx: u32,
    pub dst_idx: u32,
    pub leaf: u16,
    pub flags: u16,
    pub ncodes: u32,
    pub code_off: u32,
    pub reserved: u32,
}

crate::impl_wire_codec!(
    SiftTransformDict,
    size = 24,
    fields = [
        src_idx: u32 => 0,
        dst_idx: u32 => 4,
        leaf: u16 => 8,
        flags: u16 => 10,
        ncodes: u32 => 12,
        code_off: u32 => 16,
        reserved: u32 => 20,
    ]
);

/// 48-byte per-granule state record (`SiftTransformState`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformState {
    pub src_idx: u32,
    pub granule: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub delta_hash_lo: u64,
    pub delta_hash_hi: u64,
    pub ndead: u32,
    pub flags: u32,
}

crate::impl_wire_codec!(
    SiftTransformState,
    size = 48,
    fields = [
        src_idx: u32 => 0,
        granule: u32 => 4,
        dv_gen: u64 => 8,
        delta_cut: u64 => 16,
        delta_hash_lo: u64 => 24,
        delta_hash_hi: u64 => 32,
        ndead: u32 => 40,
        flags: u32 => 44,
    ]
);

/// 24-byte per-column 128-bit digest (`SiftTransformColDigest`, `TRME` v2 bit 58).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformColDigest {
    pub attnum: i16,
    pub reserved: [u16; 3],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

crate::impl_wire_codec!(
    SiftTransformColDigest,
    size = 24,
    fields = [
        attnum: i16 => 0,
        reserved: [u16; 3] => 2,
        hash_lo: u64 => 8,
        hash_hi: u64 => 16,
    ]
);

/// 40-byte correction entry (`SiftTransformCorrection`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformCorrection {
    pub consumer_identity: u64,
    pub source_gen: u64,
    pub src_granule: u32,
    pub dst_idx: u32,
    pub dst_granule: u32,
    pub kind: u16,
    pub flags: u16,
    pub payload_off: u32,
    pub payload_len: u32,
}

impl SiftTransformCorrection {
    pub const WIRE_SIZE: usize = 40;
}

/// 16-byte compact folded row deletion/update payload (`SiftTransformFoldPayload`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformFoldPayload {
    pub tid: u64,
    pub old_row: u16,
    pub row_flags: u16,
    pub reserved: u32,
}

impl SiftTransformFoldPayload {
    pub const WIRE_SIZE: usize = 16;
}

/// 16-byte corrections section header (`SiftTransformCorrHdr`, `"TRMC"`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformCorrHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ncorrections: u32,
    pub payload_bytes: u32,
}

impl SiftTransformCorrHdr {
    pub const WIRE_SIZE: usize = 16;
}

/// 16-byte transform directory header (`SiftTransformDirHdr`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformDirHdr {
    pub ndir: u32,
    pub nout_idx: u32,
    pub retired_seq: u64,
}

impl SiftTransformDirHdr {
    pub const WIRE_SIZE: usize = 16;
}

/// 32-byte transform directory entry (`SiftTransformDirEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformDirEntry {
    pub seq: u64,
    pub event_gen: u64,
    pub header_blk: u32,
    pub flags: u32,
    pub manifest_after: u64,
}

impl SiftTransformDirEntry {
    pub const WIRE_SIZE: usize = 32;
}

/// 16-byte transform output index entry (`SiftTransformOutEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTransformOutEntry {
    pub out_gen: u64,
    pub dir_idx: u32,
    pub dst_idx: u32,
}

impl SiftTransformOutEntry {
    pub const WIRE_SIZE: usize = 16;
}

/// Decoded `SEC_TRANSFORM_EVENT` (`TRME` v1 or v2) payload.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TransformEventWire {
    pub hdr: SiftTransformEvent,
    pub srcs: Vec<SiftTransformPart>,
    pub outs: Vec<SiftTransformPart>,
    pub runs: Vec<SiftTransformRun>,
    pub states: Vec<SiftTransformState>,
    pub dicts: Vec<SiftTransformDict>,
    pub codes: Vec<u32>,
    pub col_digests: Vec<SiftTransformColDigest>,
}

impl TransformEventWire {
    /// Encodes `TRME` v1 or v2 with exact 8-byte alignment before `col_digests[]` and CRC32C.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        let is_v2 = self.hdr.version == SIFT_TRANSFORM_VERSION_V2 || !self.col_digests.is_empty();
        let version = if is_v2 {
            SIFT_TRANSFORM_VERSION_V2
        } else {
            SIFT_TRANSFORM_VERSION
        };
        if version == SIFT_TRANSFORM_VERSION && !self.col_digests.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: "TRME v1 cannot carry col_digests".to_owned(),
            });
        }
        let base_need = (SiftTransformEvent::WIRE_SIZE as u64)
            + (self.srcs.len() as u64) * (SiftTransformPart::WIRE_SIZE as u64)
            + (self.outs.len() as u64) * (SiftTransformPart::WIRE_SIZE as u64)
            + (self.runs.len() as u64) * (SiftTransformRun::WIRE_SIZE as u64)
            + (self.states.len() as u64) * (SiftTransformState::WIRE_SIZE as u64)
            + (self.dicts.len() as u64) * (SiftTransformDict::WIRE_SIZE as u64)
            + (self.codes.len() as u64) * 4;
        let col_off = if self.col_digests.is_empty() {
            base_need
        } else {
            align8(base_need)
        };
        let total_u64 =
            col_off + (self.col_digests.len() as u64) * (SiftTransformColDigest::WIRE_SIZE as u64);
        let total_u32 = u32::try_from(total_u64).map_err(|_| SiftError::Limit {
            msg: "TRME event exceeds u32 byte limit".to_owned(),
            detail: String::new(),
            hint: "Split compaction batch.".to_owned(),
        })?;
        let mut out = vec![0u8; total_u32 as usize];
        let mut hdr = self.hdr;
        hdr.magic = SIFT_TRANSFORM_EVENT_MAGIC;
        hdr.version = version;
        hdr.bytes = total_u32;
        hdr.crc32c = 0;
        hdr.nsrc = self.srcs.len() as u32;
        hdr.nout = self.outs.len() as u32;
        hdr.nruns = self.runs.len() as u32;
        hdr.nstates = self.states.len() as u32;
        hdr.ndicts = self.dicts.len() as u32;
        hdr.ncodes = self.codes.len() as u32;
        hdr.ncol_digests = self.col_digests.len() as u32;
        hdr.encode(&mut out)?;

        let mut at = SiftTransformEvent::WIRE_SIZE;
        le::encode_slice(&self.srcs, &mut out, &mut at)?;
        le::encode_slice(&self.outs, &mut out, &mut at)?;
        le::encode_slice(&self.runs, &mut out, &mut at)?;
        le::encode_slice(&self.states, &mut out, &mut at)?;
        le::encode_slice(&self.dicts, &mut out, &mut at)?;
        for &c in &self.codes {
            le::put_u32_at(&mut out, at, c);
            at += 4;
        }
        if !self.col_digests.is_empty() {
            at = col_off as usize;
            le::encode_slice(&self.col_digests, &mut out, &mut at)?;
        }
        let crc = crc32c(&out[TRME_CRC_FROM..]);
        le::put_u32_at(&mut out, TRME_CRC_OFF, crc);
        Ok(out)
    }

    /// Decodes and validates a `TRME` v1 or v2 event section (`parse_event_bytes`).
    pub fn decode(raw: &[u8]) -> Result<Self, SiftError> {
        let hdr = SiftTransformEvent::decode(raw)?;
        if hdr.magic != SIFT_TRANSFORM_EVENT_MAGIC
            || (hdr.version != SIFT_TRANSFORM_VERSION && hdr.version != SIFT_TRANSFORM_VERSION_V2)
        {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation event header is invalid.".to_owned(),
                detail: format!("magic=0x{:08x} version={}", hdr.magic, hdr.version),
            });
        }
        if hdr.version == SIFT_TRANSFORM_VERSION && hdr.ncol_digests != 0 {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation event header has invalid v1 digest count.".to_owned(),
                detail: format!("ncol_digests={}", hdr.ncol_digests),
            });
        }
        if u64::from(hdr.bytes) != raw.len() as u64 {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation event byte length does not match.".to_owned(),
                detail: format!("header={} actual={}", hdr.bytes, raw.len()),
            });
        }
        let computed = crc32c(&raw[TRME_CRC_FROM..]);
        if computed != hdr.crc32c {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation event checksum does not match.".to_owned(),
                detail: format!("stored=0x{:08x} computed=0x{computed:08x}", hdr.crc32c),
            });
        }

        let sz0 = u64::from(hdr.nsrc) * (SiftTransformPart::WIRE_SIZE as u64);
        let sz1 = u64::from(hdr.nout) * (SiftTransformPart::WIRE_SIZE as u64);
        let sz2 = u64::from(hdr.nruns) * (SiftTransformRun::WIRE_SIZE as u64);
        let sz3 = u64::from(hdr.nstates) * (SiftTransformState::WIRE_SIZE as u64);
        let sz4 = u64::from(hdr.ndicts) * (SiftTransformDict::WIRE_SIZE as u64);
        let sz5 = u64::from(hdr.ncodes) * 4;
        let base_need = (SiftTransformEvent::WIRE_SIZE as u64)
            .checked_add(sz0)
            .and_then(|v| v.checked_add(sz1))
            .and_then(|v| v.checked_add(sz2))
            .and_then(|v| v.checked_add(sz3))
            .and_then(|v| v.checked_add(sz4))
            .and_then(|v| v.checked_add(sz5))
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "The transformation event payload size overflows.".to_owned(),
                detail: String::new(),
            })?;
        let col_off = if hdr.ncol_digests > 0 {
            align8(base_need)
        } else {
            base_need
        };
        let need = col_off
            .checked_add(u64::from(hdr.ncol_digests) * (SiftTransformColDigest::WIRE_SIZE as u64))
            .ok_or_else(|| SiftError::CorruptIndex {
                msg: "The transformation event payload size overflows.".to_owned(),
                detail: String::new(),
            })?;
        if need != raw.len() as u64 {
            return Err(SiftError::CorruptIndex {
                msg: "The transformation event payload size does not match counts.".to_owned(),
                detail: format!("need={need} actual={}", raw.len()),
            });
        }

        let mut at = SiftTransformEvent::WIRE_SIZE;
        let srcs = le::decode_vec(raw, &mut at, hdr.nsrc as usize)?;
        let outs = le::decode_vec(raw, &mut at, hdr.nout as usize)?;
        let runs = le::decode_vec(raw, &mut at, hdr.nruns as usize)?;
        let states: Vec<SiftTransformState> = le::decode_vec(raw, &mut at, hdr.nstates as usize)?;
        let dicts: Vec<SiftTransformDict> = le::decode_vec(raw, &mut at, hdr.ndicts as usize)?;
        for d in &dicts {
            if u64::from(d.code_off) + u64::from(d.ncodes) > u64::from(hdr.ncodes) {
                return Err(SiftError::CorruptIndex {
                    msg: "The transformation event dictionary remap is out of range.".to_owned(),
                    detail: String::new(),
                });
            }
        }
        let mut codes = Vec::with_capacity(hdr.ncodes as usize);
        for _ in 0..hdr.ncodes {
            codes.push(le::u32_at(raw, at));
            at += 4;
        }
        let col_digests = if hdr.ncol_digests > 0 {
            at = col_off as usize;
            le::decode_vec(raw, &mut at, hdr.ncol_digests as usize)?
        } else {
            Vec::new()
        };
        if hdr.version >= SIFT_TRANSFORM_VERSION_V2 {
            for st in &states {
                if (st.flags & (SIFT_XFORM_STATE_GRAN_FOLD | SIFT_XFORM_STATE_COL_LINEAGE)) != 0 {
                    let (coff, ccnt) = xform_state_unpack_cols(st.delta_hash_hi);
                    if st.src_idx >= hdr.nsrc
                        || u64::from(coff) + u64::from(ccnt) > u64::from(hdr.ncol_digests)
                    {
                        return Err(SiftError::CorruptIndex {
                            msg: "The transformation event column digest slice is out of range."
                                .to_owned(),
                            detail: String::new(),
                        });
                    }
                }
            }
        }
        Ok(Self {
            hdr,
            srcs,
            outs,
            runs,
            states,
            dicts,
            codes,
            col_digests,
        })
    }
}
