//! Core data types and constants for the quarantine registry (`src/core/quarantine/int.h`).

use sift_shm::{Oid, RelFileLocator};

/// Maximum entries in the shared quarantine table.
pub const QUAR_ENTRIES: usize = 1024;
/// Open-addressed hash table capacity inside `QuarShm`.
pub const QUAR_HASH_SLOTS: usize = 2 * QUAR_ENTRIES;
/// Backend-local pending quarantine slots (`QuarLocal[8]`).
pub const QUAR_LOCAL: usize = 8;
/// Overflow spill set capacity when all 1024 slots are unpersisted/unflaggable.
pub const QUAR_SPILL: usize = 64;
/// Maximum stored diagnostic reason length (bytes, matches `SIFT_MAINT_ERRMSG_LEN`).
pub const QUAR_REASON_LEN: usize = 192;
/// Retry interval before requesting another `SIFT_MK_QUARANTINE_MARK` worker (10 seconds).
pub const QUAR_ASK_RETRY_US: i64 = 10 * 1_000_000;

/// Policy GUC `sift.on_corruption`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum OnCorruption {
    /// Raise the corruption error only; do not record quarantine state.
    Error,
    /// Record damage, fail the triggering statement once, then take the index out of service.
    #[default]
    Quarantine,
}

/// Kind of operation skipped because an index is quarantined.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum QuarSkip {
    Write,
    Vacuum,
    Scan,
}

/// Unique physical file identifier of a quarantined index (`QuarKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct QuarKey {
    pub db: Oid,
    pub spc: Oid,
    pub rel: u32,
}

impl QuarKey {
    #[inline]
    pub const fn new(db: Oid, spc: Oid, rel: u32) -> Self {
        Self { db, spc, rel }
    }

    #[inline]
    pub const fn hash_slot(self) -> usize {
        let x = (self.db as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (self.spc as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
            ^ (self.rel as u64).wrapping_mul(0x1656_67b1_9e37_79f9);
        ((x >> 40) as usize) & (QUAR_HASH_SLOTS - 1)
    }
}

impl From<RelFileLocator> for QuarKey {
    #[inline]
    fn from(loc: RelFileLocator) -> Self {
        Self {
            db: loc.db_oid,
            spc: loc.spc_oid,
            rel: loc.rel_number,
        }
    }
}

impl From<QuarKey> for RelFileLocator {
    #[inline]
    fn from(k: QuarKey) -> Self {
        Self {
            spc_oid: k.spc,
            db_oid: k.db,
            rel_number: k.rel,
        }
    }
}

/// Truncate a UTF-8 reason string to `QUAR_REASON_LEN` bytes on a char boundary.
pub fn truncate_reason(reason: &str) -> String {
    if reason.len() <= QUAR_REASON_LEN {
        return reason.to_owned();
    }
    let mut end = QUAR_REASON_LEN;
    while end > 0 && !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

/// One quarantine entry in shared memory or backend-local pending cache (`QuarEntry`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuarEntry {
    pub used: bool,
    pub confirmed: bool,
    pub persisted: bool,
    /// Block 0 cannot be written (damaged metapage): never evict from `QuarShm`.
    pub unflaggable: bool,
    pub file: QuarKey,
    pub index_oid: Oid,
    pub detected_at: i64,
    pub asked_at: i64,
    pub sqlerrcode: i32,
    pub reason: String,
    pub detections: u32,
    pub skipped_writes: u64,
    pub skipped_vacuums: u64,
    pub refused_scans: u64,
}

impl QuarEntry {
    #[inline]
    pub fn matches_key(&self, key: QuarKey) -> bool {
        self.used && self.file == key
    }

    #[inline]
    pub fn has_pending_counts(&self) -> bool {
        self.used
            && (self.detections > 0
                || self.skipped_writes > 0
                || self.skipped_vacuums > 0
                || self.refused_scans > 0)
    }

    /// True if this slot may be safely evicted when `QuarShm` is full:
    /// ONLY when `persisted && !unflaggable` (Block 0 durability guarantees out-of-service).
    #[inline]
    pub fn is_evictable(&self) -> bool {
        self.used && self.persisted && !self.unflaggable
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.used && self.confirmed
    }
}

/// Diagnostic row returned by SQL inspection (`sift.quarantine`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuarDiagnosticRow {
    pub file: QuarKey,
    pub index_oid: Oid,
    pub confirmed: bool,
    pub persisted: bool,
    pub unflaggable: bool,
    pub spilled: bool,
    pub detected_at: i64,
    pub sqlerrcode: i32,
    pub reason: String,
    pub detections: u32,
    pub skipped_writes: u64,
    pub skipped_vacuums: u64,
    pub refused_scans: u64,
}

/// Summary counters for the quarantine registry.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct QuarRegistryStats {
    pub active_count: u32,
    pub used_slots: usize,
    pub spill_count: u32,
    pub overflowed: u32,
    pub generation: u64,
}

/// Point-in-time diagnostic snapshot of [`crate::QuarRegistry`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuarSnapshot {
    pub stats: QuarRegistryStats,
    pub rows: Vec<QuarDiagnosticRow>,
}
