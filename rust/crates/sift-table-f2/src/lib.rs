#![forbid(unsafe_code)]

pub mod blob;
pub mod col_delta;
pub mod lock;
pub mod options;
pub mod pending_probe;
pub mod row;
pub mod scan;
pub mod vacuum;
pub mod vm;

pub use col_delta::{
    ElemChildCol, ElemGroup, ElemRowWrite, FoldKey, FoldRowBuf, FoldValue, LeafStorage,
    SpilledFoldStore, TypedCell,
};
pub use lock::{
    EscModes, LockConflictMatrix, LockTupleMode, LockWaitPolicy, PartEscEntry, RowLockEntry,
    RowLockHolder, RowLockKey, RowLockPeek, SIFT_ESC_BUCKETS, SIFT_ESC_FLAG_ACTIVE,
    SIFT_ESC_FLAG_PREPARED, SIFT_ESC_PART_ALL, SIFT_ESC_STRIPES, SIFT_F2_ROW_2PC_LOCK_BLKNO,
    SIFT_FAST_SHARDS, SIFT_LOCK_PART_KEY_BASE, SIFT_LOCK_REL_KEY_BLKNO, SIFT_ROWLOCK_BUCKETS,
    SIFT_ROWLOCK_CHUNK_ENTRIES, SIFT_ROWLOCK_COL_DELTA, SIFT_ROWLOCK_COMMITTED_UPD,
    SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_ENDING_FLAGS, SIFT_ROWLOCK_ESCALATE_AT,
    SIFT_ROWLOCK_INLINE_MAX, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_NEED_FLUSH,
    SIFT_ROWLOCK_PART_TO_REL_AT, SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD,
    SIFT_ROWLOCK_PROTECT_ON_ESC, SIFT_ROWLOCK_REL_ROW_CAP, SIFT_ROWLOCK_RETRY_ROWS,
    SIFT_ROWLOCK_SPECULATIVE, SIFT_ROWLOCK_STAGED_INSERT, SIFT_ROWLOCK_UPDATE_CHAIN, SpecProbe,
    esc_coarse_modes, esc_intent_modes, esc_modes_conflict, rowlock_stripe_of, rowlock_tag,
    spec_aborted, spec_end, spec_flushed, spec_probe, spec_range_key, spec_stage, spec_succeeded,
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
