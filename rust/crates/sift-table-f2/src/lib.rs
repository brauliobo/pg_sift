#![forbid(unsafe_code)]

//! Format 2 `sift_table` Table Access Method (`sift-table-f2`).
//!
//! Zero `sift-f1-*` dependencies (enforced at compile time by Cargo DAG).
//! Provides:
//! - [`am`]: `F2TableRel` lifecycle, DML (`INSERT`/`UPDATE`/`DELETE`/speculative/bulk),
//!   `TidPool` exponential vblock allocator, `RPK2` v2 point fetch.
//! - [`options`]: All 13 documented Format 2 options + 13 Format 1 compatibility options.
//! - [`ddl`]: Online schema evolution (`F2ColMap`: `Direct`/`Missing`/`WidenN64`/`Recast`),
//!   fast defaults, JSONB declared paths, and publication guard.
//! - [`blob`]: Wide blob spilling (>16 KiB, inline LZ4 or FSM extents) & reclamation.
//! - [`row`]: `SEC_ROW_PACK` (`RPK2` v1 & v2 with CRC32C) and `SiftRowState`.
//! - [`mvcc`]: Vectorized granule MVCC visibility, SSI predicate hooks, BM25 `filter_page`,
//!   and update/HOT chain caches.
//! - [`col_delta`]: In-place column delta planning, subtransaction staging, WAL flush,
//!   incremental `ColDeltaWatch`, `ColDeltaMapCache`, EPQ/FK verdicts, and **safe atomic
//!   `LeafStorage` + `ElemGroup` folding** eliminating the `fold_group.c:143` NULL-leaf
//!   bug class by construction.
//! - [`lock`]: 3-tier SHM Row Lock Manager (256-stripe 128 B Tier 1 + 63-entry overflow
//!   arena + `MultiXactId`, Tier 1.5 fast intentions, Tier 2A/2B partition/relation
//!   escalation, touched spill runs, and 2PC durability).
//! - [`vm`]: Visibility Map (V1–V5), atomic writer leases, single-pass orphan tracking
//!   & sweep, and generation-stamped closed-vblock recycling.
//! - [`scan`]: Sequential, parallel, TID-range, bitmap, and `TABLESAMPLE` scans,
//!   zone-map pruning, bounded `GCache`, lazy `F2TupleSlot`, and planner cost hook.
//! - [`vacuum`]: Format 2 `VACUUM` (dead-TID runs, col-delta fold, blob reclaim, VM/recycle,
//!   `FREEZE`) and neutral F1→F2 `upgrade_table` state machine.

pub mod am;
pub mod blob;
pub mod col_delta;
pub mod ddl;
pub mod dml;
pub mod lock;
pub mod mvcc;
pub mod options;
pub mod pending_probe;
pub mod row;
pub mod scan;
pub mod vacuum;
pub mod vm;

pub use am::{
    F2TablePart, F2TableRel, SIFT_TBL_OFFMASK_WORDS, SIFT_TBL_ROWS_PER_VBLOCK,
    SIFT_TBL_VBLOCK_BULK_RESERVE, SIFT_TBL_VBLOCK_FIRST_RESERVE, SIFT_TBL_VBLOCK_RESERVE, TidPool,
    UpdateOutcome,
};
pub use blob::{
    BLOB_EXTENT_SIZE, BLOB_REF_HDR_SIZE, BlobRef, SIFT_BLOB_FLAG_INLINE, SIFT_BLOB_FLAG_LZ4,
    SIFT_COLTAG_WIDE_BLOB, SIFT_COLTAG_WIDE_RAW, SIFT_TBL_BLOB_MAGIC, SIFT_TBL_BLOB_MAX,
    SIFT_TBL_WIDE_THRESHOLD, SiftTblBlobRefHdr, read_blob, reclaim_dead_blobs, release_blob_ref,
    spill_blob, spill_rowbuf_blobs,
};
pub use col_delta::{
    ColDeltaHeadSeen, ColDeltaMapCache, ColDeltaPlan, ColDeltaReason, ColDeltaScanOverlay,
    ColDeltaStage, ColDeltaTarget, ColDeltaVerdict, ColDeltaWatch, ColDeltaWatchRead, ElemChildCol,
    ElemGroup, ElemRowWrite, FkRecheckOutcome, FoldKey, FoldRowBuf, FoldValue, LeafStorage,
    SIFT_COL_DELTA_MAX_COLS_PER_REC, SpilledFoldStore, StagedColDelta, TypedCell,
    epq_modify_verdict, fk_recheck_row, flush_col_delta_stage, plan_col_delta,
};
pub use ddl::{
    ColMapMode, DeclaredPath, DeclaredPathSet, F2ColIdentity, F2ColMap, SIFT_TBL_F2_MAX_COLS,
    TableColSpec, build_schema_defaults, guard_publication,
};
pub use lock::{
    CoarseLockManager, EscModes, FastIntentTable, LockAcquireResult, LockConflictMatrix,
    LockTupleMode, LockWaitPolicy, MultiXactMember, MultiXactTable, PartEscEntry, RowLockChunk,
    RowLockCount, RowLockEntry, RowLockHolder, RowLockKey, RowLockManager, RowLockPeek,
    RowLockTable, SIFT_ESC_BUCKETS, SIFT_ESC_FLAG_ACTIVE, SIFT_ESC_FLAG_PREPARED,
    SIFT_ESC_PART_ALL, SIFT_ESC_STRIPES, SIFT_F2_ROW_2PC_LOCK_BLKNO, SIFT_FAST_SHARDS,
    SIFT_LOCK_PART_KEY_BASE, SIFT_LOCK_REL_KEY_BLKNO, SIFT_ROWLOCK_BUCKETS,
    SIFT_ROWLOCK_CHUNK_ENTRIES, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_ENDING_FLAGS, SIFT_ROWLOCK_ESCALATE_AT,
    SIFT_ROWLOCK_INLINE_MAX, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_NEED_FLUSH,
    SIFT_ROWLOCK_PART_TO_REL_AT, SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD,
    SIFT_ROWLOCK_PROTECT_ON_ESC, SIFT_ROWLOCK_REL_ROW_CAP, SIFT_ROWLOCK_RETRY_ROWS,
    SIFT_ROWLOCK_SPECULATIVE, SIFT_ROWLOCK_STAGED_INSERT, SIFT_ROWLOCK_UPDATE_CHAIN, SpecProbe,
    TouchedRow, TouchedTracker, TwoPcLockManager, esc_coarse_modes, esc_intent_modes,
    esc_modes_conflict, rowlock_stripe_of, rowlock_tag, spec_aborted, spec_end, spec_flushed,
    spec_probe, spec_range_key, spec_stage, spec_succeeded,
};
pub use mvcc::{
    ChainCache, ColDeltaLog, DirtySnapOut, GranuleVisInput, NoopSsiHook, PendDelLog,
    RecordingSsiHook, SiftTblVis, SnapshotKind, SsiHook, unpack_tid,
};
pub use options::{
    F2_HIDDEN_OPTION_NAMES, F2_OPTION_NAMES, F2TableOptions, OptionCheckOutcome, OptionDefault,
    SIFT_TBL_F2_HIDDEN_OPTIONS, SIFT_TBL_F2_OPTIONS, check_set_option, option_default,
    option_known,
};
pub use row::{
    RowPackBlock, RowPackCell, RowPackRow, SIFT_MOVED_PARTITIONS_TID, SIFT_ROW_PACK_EXT_SENTINEL,
    SIFT_ROW_PACK_INLINE_MAX, SIFT_ROW_PACK_MAGIC, SIFT_ROW_PACK_ROWS, SIFT_ROW_PACK_SAMPLE_BLOCKS,
    SIFT_ROW_PACK_SHARE_PERCENT, SIFT_ROW_PACK_VER, SIFT_ROW_PACK_VER_1, SIFT_RPACK_CODEC_LZ4,
    SIFT_RPACK_CODEC_MASK, SIFT_RPACK_CODEC_RAW, SIFT_RPACK_FLAG_HAS_WIDE, SIFT_RPACK_FLAG_NONE,
    SiftRowPackBlockEntry, SiftRowPackBlockEntryV2, SiftRowPackCol, SiftRowPackHdr, SiftRowState,
    TmFailureData, TmResult, build_row_pack, build_row_pack_with_share, read_row_pack_block,
    row_dead_to_all, row_state_result, row_version_with_deltas, verify_row_pack,
};
pub use scan::{
    CachedFrame, F2TupleSlot, GCache, ParallelScanCoord, SIFT_TBL_SCAN_UNIT_GRANULES, ScanMode,
    ScanPrunePred, SlotSource, TableCostEstimate, estimate_table_cost, prune_granule,
    sample_accepts,
};
pub use vacuum::{
    DeadTidRunStage, SourceFormatStatus, SourceTableScan, UpgradeReport, UpgradeState,
    VacuumParams, VacuumReport, upgrade_table, vacuum_table,
};
pub use vm::{
    OrphanPrep, OrphanTracker, RecycledRun, SIFT_VM_ALL_FROZEN, SIFT_VM_ALL_VISIBLE,
    SIFT_VM_EVEN_BITS, VblockRecycler, VmBitmap, VmClearRange, VmFractions, VmLeaseSlot,
    VmLeaseTable, VmMeta, VmOrphanSeen, VmVacuumInput, VmVacuumPass, VmVacuumReport, VmWalKind,
    VmWalRecord, vm_horizon_xid,
};

use sift_host::SiftError;

#[inline]
pub(crate) fn corrupt_data(msg: impl Into<String>) -> SiftError {
    SiftError::corrupt_data(msg)
}

#[inline]
pub(crate) fn invalid(msg: impl Into<String>) -> SiftError {
    SiftError::invalid(msg)
}
