//! Derived Ledger (`DerivedRootV0..V4` `PGD1..PGD4`), V0..V4 upgrade/read/write,
//! and `ledger_retain` MVCC retention + FSM block retirement
//! matching `src/col/f2/derived/ledger*.c`.

use sift_f2_wire::caps::{SiftDerivedLinkHeader, SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{
    SiftConnStamp, SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark,
};

use crate::record::{DerivedRecord, INVALID_BLOCK_NUMBER};

pub const SIFT_DERIVED_DIAG_HAS_DIRTY: u16 = 1u16 << 0;

/// On-disk version of a derived directory (`PGD1..PGD4`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum DerivedLedgerVersion {
    V0V1,
    V2,
    V3,
    V4,
}

impl DerivedLedgerVersion {}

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
}
