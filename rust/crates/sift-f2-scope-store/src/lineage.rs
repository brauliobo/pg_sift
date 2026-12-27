//! Durable compaction lineage log (`SLNG` v1), `TransformLog` (`TRME` v1/v2)
//! handoff planner, `CompactionBridge` (retired part resolution & replacement
//! skip-set), and `ScopeImpactPlan` matching
//! `src/col/f2/scope/{lineage.h,lineage.c,lineage_handoff.c,lineage_remap.c,bridge.h,bridge.c,impact.h,impact.c}`.

use sift_host::SiftError;

use crate::{corrupt, le};

pub const SIFT_LINEAGE_MAGIC: u32 = 0x534C_4E47; // "SLNG"
pub const SIFT_LINEAGE_VERSION: u16 = 1;
pub(crate) const SIFT_LINEAGE_MAX_EVENTS: usize = 64;

pub const SIFT_LINEAGE_F_PURE: u32 = 1u32 << 0;
pub const SIFT_LINEAGE_F_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_LINEAGE_F_FOLDED_DEL: u32 = 1u32 << 2;
pub const SIFT_LINEAGE_F_FOLDED_DELTA: u32 = 1u32 << 3;
pub(crate) const SIFT_LINEAGE_F_OVERFLOW: u32 = 1u32 << 4;
pub(crate) const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 1u32 << 5;

// ---------------------------------------------------------------------------
// Base Part Map Entry (`SiftScopePartMapEntry`, 16 bytes)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `SLNG` v1 Wire Structures (`lineage.h`)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageLogHdr {
    pub magic: u32,
    pub version: u16,
    pub nevents: u16,
    pub next_seq: u64,
}

impl LineageLogHdr {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.magic.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.nevents.to_le_bytes());
        out.extend_from_slice(&self.next_seq.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftLineageLogHdr"));
        }
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            nevents: le::u16_at(bytes, 6),
            next_seq: le::u64_at(bytes, 8),
        })
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineagePartRef {
    pub part_gen: u64,
    pub ngranules: u32,
    pub pad: u32,
    pub nrows: u64,
    pub ndead: u64,
}

impl LineagePartRef {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.part_gen.to_le_bytes());
        out.extend_from_slice(&self.ngranules.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
        out.extend_from_slice(&self.nrows.to_le_bytes());
        out.extend_from_slice(&self.ndead.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftLineagePartRef"));
        }
        Ok(Self {
            part_gen: le::u64_at(bytes, 0),
            ngranules: le::u32_at(bytes, 8),
            pad: le::u32_at(bytes, 12),
            nrows: le::u64_at(bytes, 16),
            ndead: le::u64_at(bytes, 24),
        })
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageGranMap {
    pub old_gen: u64,
    pub old_granule: u32,
    pub ngranules: u32,
    pub new_gen: u64,
    pub new_granule: u32,
    pub flags: u32,
}

impl LineageGranMap {
    pub const WIRE_SIZE: usize = 32;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.old_gen.to_le_bytes());
        out.extend_from_slice(&self.old_granule.to_le_bytes());
        out.extend_from_slice(&self.ngranules.to_le_bytes());
        out.extend_from_slice(&self.new_gen.to_le_bytes());
        out.extend_from_slice(&self.new_granule.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftLineageGranMap"));
        }
        Ok(Self {
            old_gen: le::u64_at(bytes, 0),
            old_granule: le::u32_at(bytes, 8),
            ngranules: le::u32_at(bytes, 12),
            new_gen: le::u64_at(bytes, 16),
            new_granule: le::u32_at(bytes, 24),
            flags: le::u32_at(bytes, 28),
        })
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageFoldedRow {
    pub old_gen: u64,
    pub tid: u64,
    pub old_granule: u32,
    pub old_row: u16,
    pub flags: u16,
}

impl LineageFoldedRow {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.old_gen.to_le_bytes());
        out.extend_from_slice(&self.tid.to_le_bytes());
        out.extend_from_slice(&self.old_granule.to_le_bytes());
        out.extend_from_slice(&self.old_row.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftLineageFoldedRow"));
        }
        Ok(Self {
            old_gen: le::u64_at(bytes, 0),
            tid: le::u64_at(bytes, 8),
            old_granule: le::u32_at(bytes, 16),
            old_row: le::u16_at(bytes, 20),
            flags: le::u16_at(bytes, 22),
        })
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageEventHdr {
    pub seq: u64,
    pub base_manifest_version: u64,
    pub part_id: u64,
    pub flags: u32,
    pub nold: u16,
    pub nnew: u16,
    pub nmap: u16,
    pub nfolded_del: u16,
    pub nfolded_upd: u16,
    pub pad: u16,
}

impl LineageEventHdr {
    pub const WIRE_SIZE: usize = 40;

    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.base_manifest_version.to_le_bytes());
        out.extend_from_slice(&self.part_id.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.nold.to_le_bytes());
        out.extend_from_slice(&self.nnew.to_le_bytes());
        out.extend_from_slice(&self.nmap.to_le_bytes());
        out.extend_from_slice(&self.nfolded_del.to_le_bytes());
        out.extend_from_slice(&self.nfolded_upd.to_le_bytes());
        out.extend_from_slice(&self.pad.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftLineageEventHdr"));
        }
        Ok(Self {
            seq: le::u64_at(bytes, 0),
            base_manifest_version: le::u64_at(bytes, 8),
            part_id: le::u64_at(bytes, 16),
            flags: le::u32_at(bytes, 24),
            nold: le::u16_at(bytes, 28),
            nnew: le::u16_at(bytes, 30),
            nmap: le::u16_at(bytes, 32),
            nfolded_del: le::u16_at(bytes, 34),
            nfolded_upd: le::u16_at(bytes, 36),
            pad: le::u16_at(bytes, 38),
        })
    }
}

/// Decoded compaction lineage event (either from `SLNG` v1 or `TRME` v1/v2).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageEvent {
    pub hdr: LineageEventHdr,
    pub old_parts: Vec<LineagePartRef>,
    /// Per-old-part digest of column deltas folded into its output granules (0 if none).
    pub old_fold_digests: Vec<u64>,
    pub folded_att_bloom: u64,
    pub has_folded_bloom: bool,
    pub new_parts: Vec<LineagePartRef>,
    pub gran_map: Vec<LineageGranMap>,
    pub folded: Vec<LineageFoldedRow>,
}

impl LineageEvent {}

/// Complete `SLNG` v1 lineage log container.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LineageLog {
    pub hdr: LineageLogHdr,
    pub events: Vec<LineageEvent>,
}

impl LineageLog {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let hdr = LineageLogHdr {
            magic: SIFT_LINEAGE_MAGIC,
            version: SIFT_LINEAGE_VERSION,
            nevents: self.events.len() as u16,
            next_seq: self.hdr.next_seq,
        };
        hdr.encode(&mut out);
        for ev in &self.events {
            let eh = LineageEventHdr {
                nold: ev.old_parts.len() as u16,
                nnew: ev.new_parts.len() as u16,
                nmap: ev.gran_map.len() as u16,
                ..ev.hdr
            };
            eh.encode(&mut out);
            for &p in &ev.old_parts {
                p.encode(&mut out);
            }
            for &p in &ev.new_parts {
                p.encode(&mut out);
            }
            for &gm in &ev.gran_map {
                gm.encode(&mut out);
            }
            for &fr in &ev.folded {
                fr.encode(&mut out);
            }
        }
        out
    }

    pub fn decode(raw: &[u8]) -> Result<Self, SiftError> {
        let hdr = LineageLogHdr::decode(raw)?;
        if hdr.magic != SIFT_LINEAGE_MAGIC
            || hdr.version != SIFT_LINEAGE_VERSION
            || usize::from(hdr.nevents) > SIFT_LINEAGE_MAX_EVENTS
        {
            return Err(corrupt("invalid SLNG header"));
        }
        let mut at = LineageLogHdr::WIRE_SIZE;
        let mut events = Vec::with_capacity(usize::from(hdr.nevents));
        for _ in 0..hdr.nevents {
            let eh = LineageEventHdr::decode(&raw[at..])?;
            at += LineageEventHdr::WIRE_SIZE;
            let mut next = |n, sz, dec: fn(&[u8]) -> Result<_, SiftError>| {
                decode_seq(raw, &mut at, n, sz, dec)
            };
            let old_parts = next(
                usize::from(eh.nold),
                LineagePartRef::WIRE_SIZE,
                LineagePartRef::decode,
            )?;
            let new_parts = next(
                usize::from(eh.nnew),
                LineagePartRef::WIRE_SIZE,
                LineagePartRef::decode,
            )?;
            let gran_map = decode_seq(
                raw,
                &mut at,
                usize::from(eh.nmap),
                LineageGranMap::WIRE_SIZE,
                LineageGranMap::decode,
            )?;
            let nfolded = usize::from(eh.nfolded_del) + usize::from(eh.nfolded_upd);
            let folded = decode_seq(
                raw,
                &mut at,
                nfolded,
                LineageFoldedRow::WIRE_SIZE,
                LineageFoldedRow::decode,
            )?;
            events.push(LineageEvent {
                hdr: eh,
                old_parts,
                old_fold_digests: Vec::new(),
                folded_att_bloom: 0,
                has_folded_bloom: false,
                new_parts,
                gran_map,
                folded,
            });
        }
        if at != raw.len() {
            return Err(corrupt("trailing bytes in SLNG log"));
        }
        Ok(Self { hdr, events })
    }
}

fn decode_seq<T>(
    raw: &[u8],
    at: &mut usize,
    count: usize,
    wire_size: usize,
    decode: impl Fn(&[u8]) -> Result<T, SiftError>,
) -> Result<Vec<T>, SiftError> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(decode(&raw[*at..])?);
        *at += wire_size;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// ScopeLineage & Metadata-Only Compaction Handoff
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// CompactionBridge (`bridge.h` / `bridge.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ScopeImpactPlan (`impact.h` / `impact.c`)
// ---------------------------------------------------------------------------
