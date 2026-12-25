//! Parallel DSM execution protocol and worker state machines (`par/`).
//!
//! Covers all 4 strategies (`TwoStage`, `RadixGrouped`, `RadixUngroupedDist`, `Rows`),
//! zero-pointer `#[repr(C)]` DSM layout, partitioned radix exchange, parallel star-lookup
//! publishing, and parallel window partitioning.

pub mod derive;
pub mod dsm;
pub mod exec_helpers;
pub mod radix;
pub mod radix_buf;
pub mod runner;
pub mod threads_pack;
pub mod win_slots;

pub use dsm::{
    AGGREC_DATUM_KEYS, AGGREC_DIST, AGGREC_DIST_FUSED, AGGREC_DIST_INT, AGGREC_PLAIN, AGGREC_WIDE,
    CacheAlignedAtomicU32, PAR_CACHE_LINE, PAR_DSM_MAGIC, PAR_LOCAL_BYTES, PAR_NO_OWNER,
    PAR_RADIX_PARTS, PAR_RADIX_PARTS_WIDE, PAR_SHM_ALIGN, PAR_TWO_STAGE_MAX_GROUPS, ParDistRec,
    ParDsmHdr, ParDsmLayout, ParPartialRing, ParPlanInput, ParRecHdr, ParShape, ParStrategy,
    ParSync, ParWorkerStats, StdParSync, choose_strategy, compute_dsm_layout, radix_parts_for,
    two_stage_cap,
};
pub use radix::{
    ParWireRecord, RadixExchange, decode_dist_int_record, decode_group_row_record,
    encode_dist_int_record, encode_group_row_record,
};
pub use runner::{ParCoordinator, ParStarPub, ParWinPartitioner};
