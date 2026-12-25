//! Durable compaction lineage log (`SLNG` v1), `TransformLog` (`TRME` v1/v2)
//! handoff planner, `CompactionBridge` (retired part resolution & replacement
//! skip-set), and `ScopeImpactPlan` matching
//! `src/col/f2/scope/{lineage.h,lineage.c,lineage_handoff.c,lineage_remap.c,bridge.h,bridge.c,impact.h,impact.c}`.

use std::collections::{BTreeMap, BTreeSet};

use sift_f2_wire::transform_log::{
    SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED,
    SIFT_XFORM_F_EXACT_RUNS, SIFT_XFORM_F_PARTIAL_RUNS, SIFT_XFORM_RUN_DV_EXCISED,
    SIFT_XFORM_STATE_PART_FOLD, TransformEventWire,
};
use sift_host::SiftError;

use crate::chunk_tree::ChunkTree;
use crate::delta_journal::ScopeAbsorbed;
use crate::{corrupt, le};

pub const SIFT_LINEAGE_MAGIC: u32 = 0x534C_4E47; // "SLNG"
pub const SIFT_LINEAGE_VERSION: u16 = 1;
pub const SIFT_LINEAGE_MAX_EVENTS: usize = 64;
pub const SIFT_LINEAGE_MAX_OLD: usize = 32;
pub const SIFT_LINEAGE_MAX_FOLDED: usize = 4096;

pub const SIFT_LINEAGE_F_PURE: u32 = 1u32 << 0;
pub const SIFT_LINEAGE_F_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_LINEAGE_F_FOLDED_DEL: u32 = 1u32 << 2;
pub const SIFT_LINEAGE_F_FOLDED_DELTA: u32 = 1u32 << 3;
pub const SIFT_LINEAGE_F_OVERFLOW: u32 = 1u32 << 4;
pub const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 1u32 << 5;

pub const SIFT_LINEAGE_GMAP_EXCISED: u32 = 1u32 << 0;
pub const SIFT_LINEAGE_ROW_DEL: u16 = 1u16 << 0;
pub const SIFT_LINEAGE_ROW_DELTA: u16 = 1u16 << 1;

// ---------------------------------------------------------------------------
// Base Part Map Entry (`SiftScopePartMapEntry`, 16 bytes)
// ---------------------------------------------------------------------------

/// 16-byte scope part-map entry (`SiftScopePartMapEntry`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PartMapEntry {
    pub part_gen: u64,
    pub granule_base: u32,
    pub ngranules: u32,
}

impl PartMapEntry {
    pub const WIRE_SIZE: usize = 16;

    pub fn encode(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.part_gen.to_le_bytes());
        out.extend_from_slice(&self.granule_base.to_le_bytes());
        out.extend_from_slice(&self.ngranules.to_le_bytes());
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt("truncated SiftScopePartMapEntry"));
        }
        Ok(Self {
            part_gen: le::u64_at(bytes, 0),
            granule_base: le::u32_at(bytes, 8),
            ngranules: le::u32_at(bytes, 12),
        })
    }
}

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

impl LineageEvent {
    /// Converts a Format 2.3–2.5 `TransformEventWire` (`TRME` v1/v2) into a [`LineageEvent`].
    pub fn from_transform_event(ev: &TransformEventWire) -> Result<Self, SiftError> {
        let mut flags = 0u32;
        if (ev.hdr.flags & SIFT_XFORM_F_EXACT_RUNS) != 0 {
            flags |= SIFT_LINEAGE_F_GRANULE_MAP;
        }
        if (ev.hdr.flags & SIFT_XFORM_F_PARTIAL_RUNS) != 0 {
            flags |= SIFT_LINEAGE_F_PARTIAL_MAP;
        }
        if (ev.hdr.flags & SIFT_XFORM_F_DV_EXCISED) != 0 {
            flags |= SIFT_LINEAGE_F_FOLDED_DEL;
        }
        if (ev.hdr.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
            flags |= SIFT_LINEAGE_F_FOLDED_DELTA;
        }
        if (flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA)) == 0
            && (flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0
        {
            flags |= SIFT_LINEAGE_F_PURE;
        }

        let old_parts = part_refs_from_xform(&ev.srcs);
        let old_fold_digests: Vec<u64> = ev.srcs.iter().map(|p| p.delta_digest).collect();
        let new_parts = part_refs_from_xform(&ev.outs);

        let mut gran_map = Vec::with_capacity(ev.runs.len());
        for r in &ev.runs {
            let src = ev
                .srcs
                .get(r.src_idx as usize)
                .ok_or_else(|| corrupt("TRME run src_idx out of range"))?;
            let dst = ev
                .outs
                .get(r.dst_idx as usize)
                .ok_or_else(|| corrupt("TRME run dst_idx out of range"))?;
            gran_map.push(LineageGranMap {
                old_gen: src.generation,
                old_granule: r.src_first,
                ngranules: r.count,
                new_gen: dst.generation,
                new_granule: r.dst_first,
                flags: if (r.flags & SIFT_XFORM_RUN_DV_EXCISED) != 0 {
                    SIFT_LINEAGE_GMAP_EXCISED
                } else {
                    0
                },
            });
        }

        let mut folded_att_bloom = 0u64;
        let mut has_folded_bloom = false;
        if (ev.hdr.flags & SIFT_XFORM_F_COL_LINEAGE) != 0 {
            for st in &ev.states {
                if (st.flags & SIFT_XFORM_STATE_PART_FOLD) != 0 {
                    folded_att_bloom |= st.delta_hash_lo;
                    has_folded_bloom = true;
                }
            }
        }

        Ok(Self {
            hdr: LineageEventHdr {
                seq: ev.hdr.seq,
                base_manifest_version: ev.hdr.manifest_after,
                part_id: ev.hdr.part_id,
                flags,
                nold: old_parts.len() as u16,
                nnew: new_parts.len() as u16,
                nmap: gran_map.len() as u16,
                nfolded_del: 0,
                nfolded_upd: 0,
                pad: 0,
            },
            old_parts,
            old_fold_digests,
            folded_att_bloom,
            has_folded_bloom,
            new_parts,
            gran_map,
            folded: Vec::new(),
        })
    }

    /// Checks whether granule mapping `gm` preserves exact cube contents for a
    /// scope summary with `absorbed` and read-column bloom `read_bloom`
    /// (`sift_f2s_lineage_map_holds`).
    pub fn map_holds(
        &self,
        gm: &LineageGranMap,
        absorbed: &ScopeAbsorbed,
        read_bloom: u64,
    ) -> bool {
        // 1. If dead rows were excised in the compacted output, they must already be absorbed.
        if (gm.flags & SIFT_LINEAGE_GMAP_EXCISED) != 0
            || (self.hdr.flags & SIFT_LINEAGE_F_FOLDED_DEL) != 0
        {
            let Some(old_part) = self.old_parts.iter().find(|p| p.part_gen == gm.old_gen) else {
                return false;
            };
            let absorbed_rows =
                absorbed.absorbed_span_rows(gm.old_gen, gm.old_granule, gm.ngranules);
            if absorbed_rows < old_part.ndead {
                return false;
            }
        }
        // 2. If column deltas were folded, either the scope doesn't read any folded
        // column (col-lineage bloom disjoint) OR the absorbed digest matches exactly.
        if (self.hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0 {
            let bloom_disjoint = self.has_folded_bloom
                && read_bloom != 0
                && (self.folded_att_bloom & read_bloom) == 0;
            if !bloom_disjoint {
                let idx = self.old_parts.iter().position(|p| p.part_gen == gm.old_gen);
                let expected = idx
                    .and_then(|i| self.old_fold_digests.get(i).copied())
                    .unwrap_or(0);
                if expected == 0 || absorbed.part_digest(gm.old_gen) != expected {
                    return false;
                }
            }
        }
        true
    }
}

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

fn part_refs_from_xform(
    parts: &[sift_f2_wire::transform_log::SiftTransformPart],
) -> Vec<LineagePartRef> {
    parts
        .iter()
        .map(|p| LineagePartRef {
            part_gen: p.generation,
            ngranules: p.ngranules,
            pad: 0,
            nrows: p.rows,
            ndead: p.ndead,
        })
        .collect()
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

/// Generation swap produced by a metadata-only compaction handoff.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PartGenSwap {
    pub old_gen: u64,
    pub new_gen: u64,
}

/// Diff between parts named by an existing scope summary and the current manifest.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePartDiff {
    pub retired: Vec<u64>,
    pub added: Vec<PartMapEntry>,
}

/// Result of planning a compaction lineage handoff (`SiftScopeHandoffPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HandoffPlan {
    pub any_remapped: bool,
    /// True iff EVERY retired part and EVERY added part was satisfied purely by lineage.
    pub metadata_only: bool,
    pub new_parts: Vec<PartMapEntry>,
    pub gen_swaps: Vec<PartGenSwap>,
    pub extra_added: Vec<PartMapEntry>,
    pub remaining_retired: Vec<u64>,
    pub new_max_gen: u64,
    pub new_total_granules: u64,
}

/// Tracks base part generations for a scope summary and executes zero-decode
/// compaction handoffs using `SLNG` / `TransformEventWire` events.
#[derive(Clone, Debug, Default)]
pub struct ScopeLineage {
    pub parts: Vec<PartMapEntry>,
    pub events: Vec<LineageEvent>,
    pub next_seq: u64,
}

impl ScopeLineage {
    pub fn new(parts: Vec<PartMapEntry>) -> Self {
        Self {
            parts,
            events: Vec::new(),
            next_seq: 1,
        }
    }

    /// Appends a compaction lineage event, evicting oldest beyond `SIFT_LINEAGE_MAX_EVENTS`.
    pub fn push_event(&mut self, mut ev: LineageEvent) {
        if ev.hdr.seq == 0 {
            ev.hdr.seq = self.next_seq;
        }
        self.next_seq = self.next_seq.max(ev.hdr.seq + 1);
        self.events.push(ev);
        if self.events.len() > SIFT_LINEAGE_MAX_EVENTS {
            let drop_n = self.events.len() - SIFT_LINEAGE_MAX_EVENTS;
            self.events.drain(..drop_n);
        }
    }

    /// Appends a `TRME` v1/v2 `TransformEventWire` directly.
    pub fn push_transform_event(&mut self, ev: &TransformEventWire) -> Result<(), SiftError> {
        let le = LineageEvent::from_transform_event(ev)?;
        self.push_event(le);
        Ok(())
    }

    /// Plans a compaction lineage handoff for `diff` against `absorbed` and `read_bloom`.
    pub fn plan_handoff(
        &self,
        diff: &ScopePartDiff,
        absorbed: &ScopeAbsorbed,
        read_bloom: u64,
        allow_extra_added: bool,
    ) -> HandoffPlan {
        let retired_set: BTreeSet<u64> = diff.retired.iter().copied().collect();
        let added_map: BTreeMap<u64, PartMapEntry> = diff
            .added
            .iter()
            .copied()
            .map(|p| (p.part_gen, p))
            .collect();

        // Walk events in sequence order, mapping retired old_gen -> new_gen chains.
        let mut gen_map: BTreeMap<u64, u64> = BTreeMap::new();
        let mut produced_added: BTreeSet<u64> = BTreeSet::new();
        let mut satisfied_retired: BTreeSet<u64> = BTreeSet::new();

        for ev in &self.events {
            if (ev.hdr.flags & SIFT_LINEAGE_F_OVERFLOW) != 0 {
                continue;
            }
            // Check whether every old_part in this event is either in retired_set or already mapped.
            if ev.old_parts.is_empty() || ev.new_parts.is_empty() {
                continue;
            }
            let mut ev_ok = true;
            for gm in &ev.gran_map {
                if !ev.map_holds(gm, absorbed, read_bloom) {
                    ev_ok = false;
                    break;
                }
            }
            if !ev_ok || ev.gran_map.is_empty() {
                continue;
            }
            // Verify every old part of the event is fully covered by gran_map entries
            // mapping into `ev.new_parts`.
            let mut old_covered: BTreeMap<u64, u32> = BTreeMap::new();
            let mut single_dst_for_old: BTreeMap<u64, u64> = BTreeMap::new();
            for gm in &ev.gran_map {
                *old_covered.entry(gm.old_gen).or_insert(0) += gm.ngranules;
                single_dst_for_old.entry(gm.old_gen).or_insert(gm.new_gen);
            }
            for op in &ev.old_parts {
                let cov = old_covered.get(&op.part_gen).copied().unwrap_or(0);
                if cov < op.ngranules {
                    ev_ok = false;
                    break;
                }
            }
            if !ev_ok {
                continue;
            }

            // Advance chain: any tracked generation whose current target is in ev.old_parts
            // moves to its new_gen.
            for op in &ev.old_parts {
                let Some(&dst_gen) = single_dst_for_old.get(&op.part_gen) else {
                    continue;
                };
                if retired_set.contains(&op.part_gen) {
                    gen_map.insert(op.part_gen, dst_gen);
                    satisfied_retired.insert(op.part_gen);
                }
                for target in gen_map.values_mut() {
                    if *target == op.part_gen {
                        *target = dst_gen;
                    }
                }
            }
            for np in &ev.new_parts {
                if added_map.contains_key(&np.part_gen) {
                    produced_added.insert(np.part_gen);
                }
            }
        }

        // Only keep swaps whose final target exists in added_map.
        let mut gen_swaps = Vec::new();
        let mut valid_retired = BTreeSet::new();
        for (&old_g, &new_g) in &gen_map {
            if added_map.contains_key(&new_g) {
                gen_swaps.push(PartGenSwap {
                    old_gen: old_g,
                    new_gen: new_g,
                });
                valid_retired.insert(old_g);
            }
        }

        let remaining_retired: Vec<u64> = diff
            .retired
            .iter()
            .copied()
            .filter(|g| !valid_retired.contains(g))
            .collect();
        let extra_added: Vec<PartMapEntry> = diff
            .added
            .iter()
            .copied()
            .filter(|p| !produced_added.contains(&p.part_gen))
            .collect();

        let any_remapped = !gen_swaps.is_empty();
        let metadata_only = any_remapped
            && remaining_retired.is_empty()
            && (extra_added.is_empty() || !allow_extra_added && false);
        let can_apply = any_remapped && (allow_extra_added || extra_added.is_empty());

        // Rebuild part map with swapped generations (preserving granule bases).
        let mut new_parts = Vec::new();
        let mut seen_new = BTreeSet::new();
        let mut gbase = 0u32;
        if can_apply {
            for &p in &self.parts {
                if let Some(swap) = gen_swaps.iter().find(|s| s.old_gen == p.part_gen) {
                    if seen_new.insert(swap.new_gen)
                        && let Some(&added_p) = added_map.get(&swap.new_gen)
                    {
                        new_parts.push(PartMapEntry {
                            part_gen: added_p.part_gen,
                            granule_base: gbase,
                            ngranules: added_p.ngranules,
                        });
                        gbase = gbase.saturating_add(added_p.ngranules);
                    }
                } else if !retired_set.contains(&p.part_gen) {
                    new_parts.push(PartMapEntry {
                        part_gen: p.part_gen,
                        granule_base: gbase,
                        ngranules: p.ngranules,
                    });
                    gbase = gbase.saturating_add(p.ngranules);
                }
            }
        } else {
            new_parts = self.parts.clone();
            gbase = new_parts.iter().map(|p| p.ngranules).sum();
        }
        let new_max_gen = new_parts.iter().map(|p| p.part_gen).max().unwrap_or(0);

        HandoffPlan {
            any_remapped: can_apply,
            metadata_only: metadata_only && extra_added.is_empty(),
            new_parts,
            gen_swaps: if can_apply { gen_swaps } else { Vec::new() },
            extra_added,
            remaining_retired,
            new_max_gen,
            new_total_granules: u64::from(gbase),
        }
    }

    /// Applies an accepted [`HandoffPlan`] to `self.parts` and prunes retired
    /// parts from `absorbed`.
    pub fn apply_handoff(&mut self, plan: &HandoffPlan, absorbed: &mut ScopeAbsorbed) {
        if !plan.any_remapped {
            return;
        }
        self.parts = plan.new_parts.clone();
        let live: BTreeSet<u64> = self.parts.iter().map(|p| p.part_gen).collect();
        absorbed.retain_parts(|pg| live.contains(&pg));
    }
}

// ---------------------------------------------------------------------------
// CompactionBridge (`bridge.h` / `bridge.c`)
// ---------------------------------------------------------------------------

/// Entry published by a compaction retiring `old_gens` in favor of `new_gens`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BridgeEntry {
    pub slot_id: u64,
    pub part_id: u64,
    pub old_gens: Vec<u64>,
    pub new_gens: Vec<u64>,
    pub committed: bool,
}

/// Per-query skip set preventing readers from double-counting replacement parts
/// whose retired inputs are still named by the active scope summary.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BridgePin {
    pub skip_replacements: BTreeSet<u64>,
}

impl BridgePin {
    pub fn mark_replacements(&mut self, new_gens: &[u64]) {
        for &g in new_gens {
            self.skip_replacements.insert(g);
        }
    }

    #[inline]
    pub fn is_replacement(&self, part_gen: u64) -> bool {
        self.skip_replacements.contains(&part_gen)
    }
}

/// Shared compaction bridge coordinating retired part resolution and quarantine
/// fences between concurrent compactions and live scope summary readers.
#[derive(Clone, Debug, Default)]
pub struct CompactionBridge {
    next_slot: u64,
    entries: Vec<BridgeEntry>,
}

impl CompactionBridge {
    pub fn begin(&mut self, part_id: u64, old_gens: Vec<u64>, new_gens: Vec<u64>) -> u64 {
        self.next_slot += 1;
        let slot_id = self.next_slot;
        self.entries.push(BridgeEntry {
            slot_id,
            part_id,
            old_gens,
            new_gens,
            committed: false,
        });
        slot_id
    }

    pub fn finish(&mut self, slot_id: u64, committed: bool) {
        if committed {
            if let Some(e) = self.entries.iter_mut().find(|e| e.slot_id == slot_id) {
                e.committed = true;
            }
        } else {
            self.entries.retain(|e| e.slot_id != slot_id);
        }
    }

    /// Resolves a retired `old_gen` to its committed bridge entry.
    pub fn lookup_retired(&self, old_gen: u64) -> Option<&BridgeEntry> {
        self.entries
            .iter()
            .find(|e| e.committed && e.old_gens.contains(&old_gen))
    }

    /// Builds a query [`BridgePin`] for an active scope summary naming `named_gens`.
    pub fn pin_for_summary(&self, named_gens: &BTreeSet<u64>) -> BridgePin {
        let mut pin = BridgePin::default();
        for e in &self.entries {
            if e.committed && e.old_gens.iter().any(|g| named_gens.contains(g)) {
                pin.mark_replacements(&e.new_gens);
            }
        }
        pin
    }

    /// Returns `true` if any active summary still names an `old_gen` in the bridge.
    pub fn fence_needed(&self, active_summary_gens: &BTreeSet<u64>) -> bool {
        self.entries
            .iter()
            .any(|e| e.old_gens.iter().any(|g| active_summary_gens.contains(g)))
    }

    /// Prunes committed bridge entries whose `old_gens` are no longer named by any
    /// active summary.
    pub fn prune(&mut self, active_summary_gens: &BTreeSet<u64>) -> usize {
        let before = self.entries.len();
        self.entries
            .retain(|e| !e.committed || e.old_gens.iter().any(|g| active_summary_gens.contains(g)));
        before - self.entries.len()
    }
}

// ---------------------------------------------------------------------------
// ScopeImpactPlan (`impact.h` / `impact.c`)
// ---------------------------------------------------------------------------

/// Read-only refresh impact assessment (`SiftScopeImpactPlan`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeImpactPlan {
    pub valid: bool,
    pub can_handoff: bool,
    pub metadata_only_handoff: bool,
    pub pairs_dirty: bool,
    pub dirty_parts: u32,
    pub dirty_granules: u64,
    pub est_rewrite_bytes: u64,
    pub changed_members: u32,
    pub dirty_chunks: u32,
    pub total_chunks: u32,
    pub chunk_dirty: Vec<bool>,
}

impl ScopeImpactPlan {
    /// Plans refresh impact given an existing `ChunkTree`, lineage handoff plan,
    /// and dirty scope keys (`sift_f2s_mark_dirty_chunks` + `sift_scope_am_plan_impact`).
    pub fn evaluate(
        tree: Option<&ChunkTree>,
        diff: &ScopePartDiff,
        handoff: &HandoffPlan,
        dirty_keys: &[i64],
        changed_members: u32,
    ) -> Self {
        let total_chunks = tree.map_or(0, |t| u32::from(t.hdr.nchunks));
        let mut chunk_dirty = vec![false; total_chunks as usize];
        let mut est_rewrite_bytes = 0u64;
        let mut dirty_chunks = 0u32;

        if let Some(t) = tree {
            for &key in dirty_keys {
                for c in t.find_chunks_for_key(key) {
                    let idx = usize::from(c);
                    if !chunk_dirty[idx] {
                        chunk_dirty[idx] = true;
                        dirty_chunks += 1;
                        est_rewrite_bytes +=
                            u64::from(t.chunks[idx].hot_len) + u64::from(t.chunks[idx].cold_len);
                    }
                }
            }
        }

        let dirty_parts = (handoff.extra_added.len() + handoff.remaining_retired.len()) as u32;
        let dirty_granules: u64 = handoff
            .extra_added
            .iter()
            .map(|p| u64::from(p.ngranules))
            .sum();
        let pairs_dirty = changed_members > 0 || !dirty_keys.is_empty();
        let metadata_only_handoff = handoff.metadata_only && !pairs_dirty;

        Self {
            valid: true,
            can_handoff: handoff.any_remapped,
            metadata_only_handoff,
            pairs_dirty,
            dirty_parts: if diff.retired.is_empty() && diff.added.is_empty() {
                0
            } else {
                dirty_parts
            },
            dirty_granules,
            est_rewrite_bytes,
            changed_members,
            dirty_chunks,
            total_chunks,
            chunk_dirty,
        }
    }
}
