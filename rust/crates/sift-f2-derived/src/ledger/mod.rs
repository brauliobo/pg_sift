//! Derived Ledger (`DerivedRootV0..V4` `PGD1..PGD4`), V0..V4 upgrade/read/write,
//! and `ledger_retain` MVCC retention + FSM block retirement
//! matching `src/col/f2/derived/ledger*.c`.

pub mod read;
pub mod write;

pub use read::read_ledger;
pub use write::write_ledger;

use std::collections::HashSet;

use sift_f2_wire::caps::{
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_RETAINED, SiftDerivedLinkHeader,
    SiftDerivedLinkMode, SiftDerivedState,
};
use sift_f2_wire::epoch_wire::{
    BRANCH_CAP, CERT_BRANCH_CAP, DERIVED_DIR_V3_MAGIC, DERIVED_DIR_V4_MAGIC,
    DERIVED_ROOT_V3_DIAG_VERSION, DERIVED_ROOT_V3_HAS_CORR_ACK, DERIVED_ROOT_V3_HAS_DIAG,
    DERIVED_ROOT_V3_HAS_DV, DERIVED_ROOT_V3_HAS_LOOKUP_CERT, DERIVED_ROOT_V3_HAS_RESUME,
    DERIVED_ROOT_V3_HAS_VALIDATED, DerivedRootV3, DerivedRootV4, GRANULE_DIR_MAGIC,
    KEYED_BRANCH_CAP, KEYED_DIR_MAGIC, SiftConnStamp, SiftDerivedEpoch, SiftDerivedResumeCursor,
    SiftDerivedWatermark, V3_BRANCH_CAP, V4_BRANCH_CAP,
};
use sift_host::SiftError;

use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER, PartDesc, is_synthetic_gen};

pub const SIFT_DERIVED_DIAG_HAS_DIRTY: u16 = 1u16 << 0;

/// On-disk version of a derived directory (`PGD1..PGD4`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum DerivedLedgerVersion {
    V0V1,
    V2,
    V3,
    V4,
}

impl DerivedLedgerVersion {
    #[inline]
    pub const fn magic(self) -> u32 {
        match self {
            Self::V0V1 => GRANULE_DIR_MAGIC,
            Self::V2 => KEYED_DIR_MAGIC,
            Self::V3 => DERIVED_DIR_V3_MAGIC,
            Self::V4 => DERIVED_DIR_V4_MAGIC,
        }
    }

    #[inline]
    pub const fn is_keyed(self) -> bool {
        !matches!(self, Self::V0V1)
    }

    #[inline]
    pub const fn is_v3_or_newer(self) -> bool {
        matches!(self, Self::V3 | Self::V4)
    }

    #[inline]
    pub const fn is_v4(self) -> bool {
        matches!(self, Self::V4)
    }
}

/// Complete in-memory state of a derived ledger (`SiftDerivedLedger`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DerivedLedger {
    pub header: SiftDerivedLinkHeader,
    pub version: Option<DerivedLedgerVersion>,
    pub has_dv: bool,
    pub lookup_certified: bool,
    pub has_diag: bool,
    pub epochs_rev: bool,
    pub diag_flags: u16,
    pub diag_dirty_granules: u32,
    pub epoch_levels: u16,
    pub epoch_pages: u32,
    pub epoch_digest: u64,
    pub total_slack_bytes: u64,
    pub root_blk: u32,
    pub certified_lookup: [SiftConnStamp; 2],
    pub validated: SiftDerivedWatermark,
    pub resume: SiftDerivedResumeCursor,
    pub corr_ack_seq: u64,
    pub next_slice_id: u32,
    pub records: Vec<DerivedRecord>,
    pub epochs: Vec<SiftDerivedEpoch>,
    pub leaf_end: Vec<usize>,
    pub epoch_leaf_end: Vec<usize>,
    pub dir_blocks: Vec<u32>,
    pub epoch_blocks: Vec<u32>,
}

impl DerivedLedger {
    pub fn new(
        base_relnumber: u32,
        base_spc_oid: u32,
        base_schema_hash: u32,
        spec_hash: u32,
        state: SiftDerivedState,
        link_mode: SiftDerivedLinkMode,
    ) -> Self {
        Self {
            header: SiftDerivedLinkHeader {
                base_relnumber,
                base_spc_oid,
                base_schema_hash,
                spec_hash,
                derived_state: state as u8,
                link_mode: link_mode as u8,
                global_derived_bytes: [0; 6],
                synced_base_manifest_version: 0,
                total_linked_rows: 0,
                total_derived_bytes: 0,
            },
            validated: SiftDerivedWatermark {
                version: 0,
                head: INVALID_BLOCK_NUMBER,
                count: 0,
            },
            root_blk: INVALID_BLOCK_NUMBER,
            ..Self::default()
        }
    }

    pub fn link_mode(&self) -> Result<SiftDerivedLinkMode, SiftError> {
        SiftDerivedLinkMode::from_u8(self.header.link_mode).ok_or_else(|| SiftError::CorruptIndex {
            msg: "invalid derived link_mode".to_owned(),
            detail: format!("link_mode={}", self.header.link_mode),
        })
    }

    /// Mirrors `sift_derived_dir_wants_v4()` in `ledger_dir_v4.c`.
    pub fn wants_v4(&self, previous: Option<&Self>, f25_write_allowed: bool) -> bool {
        if !f25_write_allowed {
            return false;
        }
        if previous.is_some_and(|p| p.version == Some(DerivedLedgerVersion::V4)) {
            return true;
        }
        self.records.len() > 254 || self.epochs.len() > 254
    }

    /// Chooses target write version respecting write ceiling and previous format.
    pub fn target_write_version(
        &self,
        previous: Option<&Self>,
        requested: Option<DerivedLedgerVersion>,
        f25_write_allowed: bool,
    ) -> DerivedLedgerVersion {
        if let Some(v) = requested {
            if v == DerivedLedgerVersion::V4 && !f25_write_allowed {
                return DerivedLedgerVersion::V3;
            }
            return v;
        }
        if self.wants_v4(previous, f25_write_allowed) {
            DerivedLedgerVersion::V4
        } else {
            DerivedLedgerVersion::V3
        }
    }

    /// All blocks owned by this ledger (directory tree + epoch storage).
    pub fn all_blocks(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.dir_blocks.len() + self.epoch_blocks.len());
        out.extend_from_slice(&self.dir_blocks);
        out.extend_from_slice(&self.epoch_blocks);
        out
    }

    /// Lower bound index for `src_gen` in sorted `self.records`.
    pub fn lower_bound(&self, src_gen: u64) -> usize {
        self.records.partition_point(|r| r.link.src_gen < src_gen)
    }

    /// Finds the first record matching `src_gen`.
    pub fn find_record(&self, src_gen: u64) -> Option<&DerivedRecord> {
        let idx = self.lower_bound(src_gen);
        self.records.get(idx).filter(|r| r.link.src_gen == src_gen)
    }

    /// Finds the record covering `(src_gen, granule)`.
    pub fn find_granule_record(&self, src_gen: u64, granule: u32) -> Option<&DerivedRecord> {
        let mode = self.link_mode().ok()?;
        let mut lo = self.lower_bound(src_gen);
        let mut hi = self.records.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let r = &self.records[mid];
            if r.link.src_gen < src_gen
                || (r.link.src_gen == src_gen && r.record_end(mode) <= u64::from(granule))
            {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        self.records.get(lo).filter(|r| {
            r.link.src_gen == src_gen
                && r.granule <= granule
                && r.record_end(mode) > u64::from(granule)
        })
    }

    /// Encodes a `DerivedRootV3` extension from this ledger's fields.
    pub fn encode_root_v3(&self, validated: SiftDerivedWatermark) -> DerivedRootV3 {
        let mut flags = 0u32;
        if validated.version != 0 || validated.count != 0 {
            flags |= DERIVED_ROOT_V3_HAS_VALIDATED;
        }
        if self.resume.src_gen != 0 {
            flags |= DERIVED_ROOT_V3_HAS_RESUME;
        }
        if self.lookup_certified {
            flags |= DERIVED_ROOT_V3_HAS_LOOKUP_CERT;
        }
        if self.has_dv {
            flags |= DERIVED_ROOT_V3_HAS_DV;
        }
        if self.corr_ack_seq != 0 {
            flags |= DERIVED_ROOT_V3_HAS_CORR_ACK;
        }
        if self.has_diag {
            flags |= DERIVED_ROOT_V3_HAS_DIAG;
        }
        let diag_version = if self.has_diag {
            DERIVED_ROOT_V3_DIAG_VERSION | (u32::from(self.diag_flags) << 16)
        } else {
            0
        };
        DerivedRootV3 {
            validated,
            resume: self.resume,
            certified_lookup: self.certified_lookup,
            flags,
            next_slice_id: self.next_slice_id,
            corr_ack_seq: self.corr_ack_seq,
            total_slack_bytes: self.total_slack_bytes,
            diag_version,
            diag_dirty_granules: self.diag_dirty_granules,
        }
    }

    /// Encodes a `DerivedRootV4` extension from this ledger's fields.
    pub fn encode_root_v4(
        &self,
        validated: SiftDerivedWatermark,
        epoch_digest: u64,
        epoch_levels: u16,
        epoch_pages: u32,
    ) -> DerivedRootV4 {
        DerivedRootV4 {
            v3: self.encode_root_v3(validated),
            epoch_digest,
            epoch_levels,
            v4_flags: 0,
            epoch_pages,
        }
    }
}

/// Options governing ledger publication (`write_ledger`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct LedgerWriteOptions {
    pub version: Option<DerivedLedgerVersion>,
    pub f25_write_allowed: bool,
    pub allow_lz4: bool,
    pub below: Option<u32>,
}

impl Default for LedgerWriteOptions {
    fn default() -> Self {
        Self {
            version: None,
            f25_write_allowed: true,
            allow_lz4: true,
            below: None,
        }
    }
}

/// Result of publishing a derived ledger to disk via WAL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LedgerWriteResult {
    pub root_blk: u32,
    pub version: DerivedLedgerVersion,
    pub nrecords: u32,
    pub levels: u16,
    pub nleaves: u32,
    pub dir_blocks: Vec<u32>,
    pub epoch_blocks: Vec<u32>,
    pub leaf_end: Vec<usize>,
    pub epoch_leaf_end: Vec<usize>,
    pub validated: SiftDerivedWatermark,
    pub epoch_digest: u64,
    pub epoch_levels: u16,
    pub epoch_pages: u32,
    pub reused_pages: usize,
}

/// Read mode for `read_ledger`: full decode vs header-only health verification.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LedgerReadMode {
    /// Header-only / health check: reads root and (for multi-level V4) checks
    /// the first leaf via [`crate::V4LeafReadMode::VerifyOnly`] — zero full decode!
    HeaderOnly,
    /// Full read: decodes all records and validated epochs into [`DerivedLedger`].
    Full,
}

pub(crate) fn fanout_for(version: DerivedLedgerVersion, lookup_certified: bool) -> usize {
    match version {
        DerivedLedgerVersion::V4 => V4_BRANCH_CAP,
        DerivedLedgerVersion::V3 => V3_BRANCH_CAP,
        DerivedLedgerVersion::V2 => {
            if lookup_certified {
                CERT_BRANCH_CAP
            } else {
                KEYED_BRANCH_CAP
            }
        }
        DerivedLedgerVersion::V0V1 => BRANCH_CAP,
    }
}

/// Validates record ordering and slice invariants (`check_record` in `ledger_dir.c`).
pub fn validate_record(
    mode: SiftDerivedLinkMode,
    r: &DerivedRecord,
    prev: Option<&DerivedRecord>,
    continuation: bool,
) -> Result<(), SiftError> {
    if r.link.src_gen == 0 || r.link.derived_gen != r.part.part_gen {
        return Err(SiftError::CorruptIndex {
            msg: "An invalid record is in the derived directory.".to_owned(),
            detail: format!(
                "src_gen={} derived_gen={} part_gen={}",
                r.link.src_gen, r.link.derived_gen, r.part.part_gen
            ),
        });
    }
    if let Some(p) = prev
        && p.cmp_in_mode(r, mode) != core::cmp::Ordering::Less
    {
        return Err(SiftError::CorruptIndex {
            msg: "Derived directory records are not strictly ordered.".to_owned(),
            detail: format!("prev_gen={} cur_gen={}", p.link.src_gen, r.link.src_gen),
        });
    }
    match mode {
        SiftDerivedLinkMode::Part1To1 | SiftDerivedLinkMode::MultiGen => {
            if r.is_slice() || r.payload_slice != 0 {
                return Err(SiftError::CorruptIndex {
                    msg: "Unexpected payload slice in non-granule derived directory.".to_owned(),
                    detail: String::new(),
                });
            }
            if let Some(p) = prev
                && p.link.src_gen == r.link.src_gen
                && (p.link.derived_gen == 0 || mode == SiftDerivedLinkMode::Part1To1)
            {
                return Err(SiftError::CorruptIndex {
                    msg: "Duplicate source generation in derived directory.".to_owned(),
                    detail: format!("src_gen={}", r.link.src_gen),
                });
            }
        }
        SiftDerivedLinkMode::GranuleLinks => {
            let expected_granule = match prev {
                Some(p) if p.link.src_gen == r.link.src_gen => {
                    u64::from(p.granule) + u64::from(p.granule_span())
                }
                _ => 0,
            };
            let span = r.granule_span();
            let single = (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0;
            let slice = r.is_slice();
            let slot_off = r.slice_offset();
            if (single && r.link.derived_gen != 0 && r.part.ngranules != 1)
                || (!slice && r.payload_slice != 0)
                || (slice
                    && (single
                        || r.link.derived_gen == 0
                        || r.granule < slot_off
                        || u64::from(slot_off) + u64::from(span) > u64::from(r.part.ngranules)))
                || span == 0
                || (!continuation && u64::from(r.granule) != expected_granule)
                || u64::from(r.granule) + u64::from(span) > u64::from(u32::MAX)
            {
                return Err(SiftError::CorruptIndex {
                    msg: "An invalid record is in the preaggregate granule directory.".to_owned(),
                    detail: format!(
                        "src_gen={} granule={} span={span} expected={expected_granule}",
                        r.link.src_gen, r.granule
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Retains compaction-superseded source generation records from `previous` into
/// `current` whenever a pending compacted part's lineage references them
/// (`sift_derived_retain_superseded` in `src/col/f2/derived/ledger_retain.c`).
pub fn retain_superseded_records(
    previous: &DerivedLedger,
    current: &mut DerivedLedger,
    lineage_source_gens: &HashSet<u64>,
) -> Result<usize, SiftError> {
    if lineage_source_gens.is_empty() || previous.records.is_empty() {
        return Ok(0);
    }
    let mode = current.link_mode()?;
    let mut existing: HashSet<u64> = HashSet::with_capacity(current.records.len());
    for r in &current.records {
        existing.insert(r.link.src_gen);
    }
    let mut added = 0usize;
    for prev_rec in &previous.records {
        let sg = prev_rec.link.src_gen;
        if !is_synthetic_gen(sg) && lineage_source_gens.contains(&sg) && !existing.contains(&sg) {
            let mut retained = *prev_rec;
            retained.link.flags |= SIFT_DERIVED_RETAINED;
            current.records.push(retained);
            added += 1;
        }
    }
    if added > 0 {
        current.records.sort_by(|a, b| a.cmp_in_mode(b, mode));
    }
    Ok(added)
}

/// Computes the exact set of physical metadata blocks from `previous` that are
/// NO LONGER referenced by `next` and must be quarantined/released to the FSM.
pub fn compute_retired_blocks(previous: &DerivedLedger, next: &DerivedLedger) -> Vec<u32> {
    let live: HashSet<u32> = next.all_blocks().into_iter().collect();
    let mut retired: Vec<u32> = previous
        .all_blocks()
        .into_iter()
        .filter(|blk| *blk != INVALID_BLOCK_NUMBER && !live.contains(blk))
        .collect();
    retired.sort_unstable();
    retired.dedup();
    retired
}

/// Computes the exact set of derived payload `PartDesc` headers from `previous`
/// that are no longer referenced by any record in `next` (ready for FSM release).
pub fn compute_retired_payloads(previous: &DerivedLedger, next: &DerivedLedger) -> Vec<PartDesc> {
    let live_gens: HashSet<u64> = next
        .records
        .iter()
        .map(|r| r.link.derived_gen)
        .filter(|&g| g != 0)
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in &previous.records {
        let dg = r.link.derived_gen;
        if dg != 0 && !live_gens.contains(&dg) && seen.insert(dg) {
            out.push(r.part);
        }
    }
    out
}
