//! 3-Tier SHM Row Lock Manager (`src/table/f2/lock/*`).
//!
//! - **Tier 1** ([`tier1`], [`table`]): 256-stripe 128-byte cache-line-aligned
//!   SHM lock table + 63-entry overflow chunk arena + `MultiXactId` overflow past
//!   `SIFT_ROWLOCK_INLINE_MAX = 8` + speculative/staged insert handshakes.
//! - **Tier 1.5** ([`esc::FastIntentTable`]): Zero-lock-manager shared-memory
//!   fast intention slots while `coarse_active == 0`.
//! - **Tier 2A/2B & 2PC** ([`esc`], [`manager`]): Partition (`32,768` rows) and
//!   relation (`16` partitions) escalation with PostgreSQL heap-compatible lock
//!   conflict matrix, touched-row tracking & sorted spill runs, and 2PC durability.

pub mod esc;
pub mod manager;
pub mod mxid;
pub mod spill;
pub mod table;
pub mod tier1;
pub mod touched;

pub use esc::{
    CoarseLockManager, EscModes, FastIntentTable, PartEscEntry, SIFT_ESC_BUCKETS,
    SIFT_ESC_FLAG_ACTIVE, SIFT_ESC_FLAG_PREPARED, SIFT_ESC_PART_ALL, SIFT_ESC_STRIPES,
    SIFT_F2_ROW_2PC_LOCK_BLKNO, SIFT_FAST_SHARDS, SIFT_LOCK_PART_KEY_BASE, SIFT_LOCK_REL_KEY_BLKNO,
    SIFT_ROWLOCK_ESCALATE_AT, SIFT_ROWLOCK_PART_TO_REL_AT, SIFT_ROWLOCK_REL_ROW_CAP,
    SIFT_ROWLOCK_RETRY_ROWS, esc_coarse_modes, esc_intent_modes, esc_modes_conflict,
};
pub use manager::{RowLockManager, TouchedRow, TouchedTracker, TwoPcLockManager};
pub use table::RowLockTable;
pub use tier1::{
    LockAcquireResult, LockConflictMatrix, LockTupleMode, LockWaitPolicy, MultiXactMember,
    MultiXactTable, RowLockChunk, RowLockCount, RowLockEntry, RowLockHolder, RowLockKey,
    RowLockPeek, SIFT_ROWLOCK_BUCKETS, SIFT_ROWLOCK_CHUNK_ENTRIES, SIFT_ROWLOCK_COL_DELTA,
    SIFT_ROWLOCK_COMMITTED_UPD, SIFT_ROWLOCK_DELETED, SIFT_ROWLOCK_ENDING_FLAGS,
    SIFT_ROWLOCK_INLINE_MAX, SIFT_ROWLOCK_LAST_LOCKER, SIFT_ROWLOCK_NEED_FLUSH,
    SIFT_ROWLOCK_PARTITIONS, SIFT_ROWLOCK_PREPARE_HELD, SIFT_ROWLOCK_PROTECT_ON_ESC,
    SIFT_ROWLOCK_SPECULATIVE, SIFT_ROWLOCK_STAGED_INSERT, SIFT_ROWLOCK_UPDATE_CHAIN, SpecProbe,
    rowlock_dirty_probe_entry, rowlock_peek_entry, rowlock_range_bounds, rowlock_stage_range,
    rowlock_stripe_of, rowlock_tag, spec_aborted, spec_end, spec_flushed, spec_probe,
    spec_range_key, spec_stage, spec_succeeded,
};
