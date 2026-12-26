//! Thin C-ABI FFI wrapper for zone-pruned Top-N tournament (`src/agg/topn/tourn.h`),
//! backed by `#![forbid(unsafe_code)]` `sift_planner::tourn_sched::TournamentCore`.

pub use sift_pg_agg_exec::shared::plan_order_tournament::SiftRsTournament;

pub use sift_planner::tourn_sched::{
    MAX_ALLOC_SIZE, SIFT_TOPN_FRONTIER, STOK_GRANULE, STOK_KEY_FRONTIER, STOK_PART, STOK_PARTITION,
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournKey, SiftTournSpec, SiftTournStats,
    TieEffect, TournamentCore, Verdict, best_of, row_cmp, tournament_bytes,
};

pub(crate) use crate::abi::consts::SEEK_SET;

/// Action code returned by `sift_rs_tourn_pop_step` to the C trampoline.
pub const TOURN_STEP_STOP: i32 = 0;
pub const TOURN_STEP_SKIP: i32 = 1;
pub const TOURN_STEP_EXPAND: i32 = 2;
pub const TOURN_STEP_FRONTIER_SCAN: i32 = 3;
pub const TOURN_STEP_SCAN: i32 = 4;
