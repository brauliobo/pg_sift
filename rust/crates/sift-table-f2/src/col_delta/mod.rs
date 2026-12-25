//! In-place column delta engine (`src/table/f2/col_delta/*`).
//!
//! Includes:
//! - [`fold`]: Safe atomic `LeafStorage` + `ElemGroup` folding engine
//!   (eliminating the `fold_group.c:143` NULL-leaf / sibling-drift bug class by
//!   construction!) and bounded-LRU `SpilledFoldStore`.
//! - [`plan`]: In-place column delta planning, subtransaction-aware staging, and
//!   WAL persistence (`CDLT` / `CDDR` via `sift-f2-manifest`).
//! - [`watch`]: Incremental chain watcher (`ColDeltaWatch`), ref-counted
//!   settled overlay cache (`ColDeltaMapCache`), scan/point overlay, and EPQ/FK
//!   verdicts.

pub mod chain_ops;
pub mod dir_cov;
pub mod disk_ops;
pub mod epq;
pub mod fold;
pub mod fold_btree;
pub mod fold_engine;
pub mod fold_idx;
pub mod foreign;
pub mod page_ops;
pub mod plan;
pub mod trail;
pub mod watch;
pub mod watch_exec;

pub use epq::{EpqAckLast, EpqState};
pub use fold::{
    ElemChildCol, ElemGroup, ElemRowWrite, FoldKey, FoldRowBuf, FoldValue, LeafStorage,
    SpilledFoldStore, TypedCell,
};
pub use fold_idx::{
    FOLD_GRAN_TRACK_MAX, FOLD_WIN_MAX_PATCHES, FoldIdxState, FoldWinProbe, cd_part_bit,
    finalize_gran_col_digests,
};
pub use foreign::{
    ForeignEntryHdr, ForeignKey, ForeignRun, INLINE_SCAN_CAP, SIFT_GRANULE_ROWS, ScanHdrs,
    lru_remove, lru_touch, merge_runs_tail, retain_runs_in_place, scan_matching_runs,
};
pub use plan::{
    ColDeltaPlan, ColDeltaReason, ColDeltaStage, ColDeltaTarget, SIFT_COL_DELTA_MAX_COLS_PER_REC,
    StagedColDelta, flush_col_delta_stage, plan_col_delta,
};
pub use watch::{
    ColDeltaHeadSeen, ColDeltaMapCache, ColDeltaScanOverlay, ColDeltaVerdict, ColDeltaWatch,
    ColDeltaWatchRead, FkRecheckOutcome, WatchEntryAction, WatchHeadSeenRaw, epq_modify_verdict,
    fk_recheck_row, walk_reverse_check_data_blk, watch_compute_head_seen, watch_decide_entry,
    watch_matches_fields, watch_page_used, watch_same_page_bytes,
};
