//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug)]
pub struct F2RsCardKeepMetaC {
    pub card_built: bool,
    pub card_view_present: bool,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub old_manifest_version: u64,
    pub old_total_rows: u64,
    pub old_total_dead: u64,
    pub old_total_bytes: u64,
    pub new_manifest_version: u64,
    pub new_total_rows: u64,
    pub new_total_dead: u64,
    pub new_total_bytes: u64,
    pub old_npartitions: u32,
    pub new_npartitions: u32,
    pub new_nparts: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct F2RsPartKeyC {
    pub part_gen: u64,
    pub header_blk: u32,
}

pub use crate::f2_root::cache_plan::PlanPartFpEntry as F2RsPartFpEntryC;

#[derive(Copy, Clone, Debug)]
pub struct F2RsPlanPartStatInC {
    pub nparts: u32,
    pub uncomp_raw: u64,
    pub has_tail: bool,
}

pub use sift_f2_wire::cost_est::CostPartStats as F2RsPlanPartStatsOutC;

#[derive(Copy, Clone, Debug)]
pub struct F2RsAutoCandSummaryC {
    pub hatt: i16,
    pub is_time: bool,
    pub is_entity: bool,
    pub is_fk: bool,
    pub is_unique: bool,
    pub nn: u32,
    pub ndv: u32,
}

impl From<&F2RsPartFpEntryC> for crate::f2_root::cache_plan::PlanPartFpEntry {
    #[inline]
    fn from(e: &F2RsPartFpEntryC) -> Self {
        *e
    }
}

impl From<&F2RsAutoCandSummaryC> for crate::f2_root::order_choices::AutoCandSummary {
    #[inline]
    fn from(c: &F2RsAutoCandSummaryC) -> Self {
        Self {
            is_time: c.is_time,
            is_entity: c.is_entity,
            is_fk: c.is_fk,
            is_unique: c.is_unique,
            nn: c.nn,
            ndv: c.ndv,
        }
    }
}
