//! Canonical PostgreSQL and Sift C-ABI constants shared across the `sift-pg-*` crates.
//!
//! Every constant here is verified against PostgreSQL server headers or `src/**/*.h`
//! by `scripts/check/rust-abi.py`. Constants already exported by `sift-abi` are
//! re-exported rather than redeclared.

use core::ffi::{c_char, c_int};

pub use super::consts_shared::*;

pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::{
    BLCKSZ, INVALID_BLOCK_NUMBER, INVALID_BUFFER, INVALID_OFFSET_NUMBER, INVALID_OID, INVALID_XID,
    NAMEDATALEN, PG_MAX_ALLOC_SIZE, USECS_PER_DAY, USECS_PER_SEC, VARHDRSZ,
};

// ---- PostgreSQL `pull_var_clause` flags (`optimizer/optimizer.h`) ----
pub const PVC_INCLUDE_AGGREGATES: c_int = 0x0001;
pub const PVC_RECURSE_AGGREGATES: c_int = 0x0002;
pub const PVC_INCLUDE_WINDOWFUNCS: c_int = 0x0004;
pub const PVC_RECURSE_WINDOWFUNCS: c_int = 0x0008;
pub const PVC_RECURSE_PLACEHOLDERS: c_int = 0x0020;

// ---- PostgreSQL lock modes (`storage/lockdefs.h`) ----
pub const NO_LOCK: c_int = 0;
pub const ACCESS_SHARE_LOCK: c_int = 1;
pub const ROW_EXCLUSIVE_LOCK: c_int = 3;
pub const SHARE_UPDATE_EXCLUSIVE_LOCK: c_int = 4;
pub const SHARE_LOCK: c_int = 5;
pub const EXCLUSIVE_LOCK: c_int = 7;
pub const ACCESS_EXCLUSIVE_LOCK: c_int = 8;

// ---- sift buffer lock modes (`SIFT_BUF_LOCK_*`, not PostgreSQL's BufferLockMode: `sift_pg_lock_buffer` translates) ----
pub const BUFFER_LOCK_UNLOCK: c_int = sift_abi::SIFT_BUF_LOCK_NONE as c_int;
pub const BUFFER_LOCK_SHARE: c_int = sift_abi::SIFT_BUF_LOCK_SHARE as c_int;
pub const BUFFER_LOCK_EXCLUSIVE: c_int = sift_abi::SIFT_BUF_LOCK_EXCLUSIVE as c_int;

// ---- PostgreSQL locktag types (`storage/lock.h`) ----
pub const LOCKTAG_RELATION_EXTEND: u8 = 1;
pub const LOCKTAG_PAGE: u8 = 3;
pub const LOCKTAG_ADVISORY: u8 = 10;

// ---- PostgreSQL memory / block / geometry limits ----
pub const MCXT_ALLOC_HUGE: c_int = 0x01;
pub const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;
pub const MAX_BLOCK_NUMBER: u32 = 0xFFFF_FFFE;
pub const MAX_KILOBYTES: c_int = i32::MAX;
pub const USECS_PER_MINUTE: i64 = 60 * 1_000_000;
pub const UUID_LEN: usize = 16;
pub const SEEK_SET: i32 = 0;
pub const SIG_BLOCK: c_int = 0;
pub const SIG_SETMASK: c_int = 2;

// ---- PostgreSQL RTE / RelOpt / Param / Join / Relkind / BMS constants ----
pub const RTE_RELATION: u32 = 0;
pub const RTE_SUBQUERY: u32 = 1;
pub const RTE_JOIN: u32 = 2;
pub const RTE_FUNCTION: u64 = 3;
pub const RTE_VALUES: u64 = 5;
pub const RTE_CTE: u64 = 6;
pub const RTE_NAMEDTUPLESTORE: u32 = 7;
pub const RTE_RESULT: u32 = 8;

pub const RELOPT_BASEREL: u64 = 0;
pub const PARAM_EXTERN: u32 = 0;
pub const PARAM_EXEC: u32 = 1;
pub const BMS_SINGLETON: u64 = 1;

pub const CMD_UPDATE: u32 = 2;
pub const CMD_DELETE: u32 = 4;
pub const CMD_MERGE: u32 = 5;

pub const JOIN_LEFT: u64 = 1;
pub const JOIN_SEMI: u64 = 4;
pub const JOIN_ANTI: u64 = 5;
pub const JOIN_UNIQUE_OUTER: u64 = 8;
pub const JOIN_UNIQUE_INNER: u64 = 9;

pub const EXEC_FLAG_EXPLAIN_ONLY: c_int = 0x0001;
pub const TABLE_INSERT_FROZEN: c_int = 0x0004;
pub const RLS_ENABLED: c_int = 2;
pub const UPPERREL_GROUP_AGG: c_int = 2;
pub const SIFT_XI_KEEP: c_int = 1;

pub const ARRAY_SUBLINK: u32 = 6;
pub const AGGKIND_NORMAL: u64 = b'n' as u64;
pub const BTORDER_PROC: u64 = 1;

pub const RELKIND_RELATION: u32 = b'r' as u32;
pub const RELKIND_INDEX: u32 = b'i' as u32;
pub const RELKIND_MATVIEW: u32 = b'm' as u32;
pub const RELKIND_PARTITIONED_TABLE: u64 = b'p' as u64;

// ---- PostgreSQL catalog OIDs & builtins ----
pub const RELATION_RELATION_ID: u32 = 1259;
pub const INDEX_RELATION_ID: u32 = 2610;
pub const BTREE_AM_OID: u32 = 403;
pub const TIDOID: u32 = 27;
pub const UNKNOWNOID: u32 = 705;
pub const TEXTARRAYOID: u32 = 1009;
pub const INT8ARRAYOID: u32 = 1016;
pub const REGCLASSOID: u32 = 2205;
pub const ROLE_PG_READ_ALL_STATS: u32 = 3375;
pub const F_JSONB_BUILD_ARRAY_ANY: u32 = 3271;
pub const F_JSONB_BUILD_OBJECT_ANY: u32 = 3273;

// ---- PostgreSQL GUC / Xact / SubXact / OAT / Backend / SPI / Progress ----
pub const PGC_SIGHUP: c_int = 2;
pub const PGC_SUSET: c_int = 5;
pub const PGC_USERSET: c_int = 6;
pub const PGC_S_OVERRIDE: c_int = 10;
pub const GUC_UNIT_KB: c_int = 0x0100_0000;
pub const GUC_UNIT_MS: c_int = 0x1000_0000;
pub const GUC_NO_SHOW_ALL: c_int = 0x0004;
pub const GUC_NOT_IN_SAMPLE: c_int = 0x0080;
pub const GUC_NO_RESET: c_int = 0x0008;
pub const GUC_NO_RESET_ALL: c_int = 0x0010;
pub const GUC_DISALLOW_IN_FILE: c_int = 0x0100;
pub const GUC_DISALLOW_IN_AUTO_FILE: c_int = 0x2000;

pub const XACT_EVENT_COMMIT: c_int = 0;
pub const XACT_EVENT_PARALLEL_COMMIT: c_int = 1;
pub const XACT_EVENT_ABORT: c_int = 2;
pub const XACT_EVENT_PARALLEL_ABORT: c_int = 3;
pub const XACT_EVENT_PREPARE: c_int = 4;
pub const XACT_EVENT_PRE_COMMIT: c_int = 5;
pub const XACT_EVENT_PRE_PREPARE: c_int = 7;

pub const SUBXACT_EVENT_COMMIT_SUB: c_int = 1;
pub const SUBXACT_EVENT_ABORT_SUB: c_int = 2;

pub const OAT_POST_CREATE: c_int = 0;
pub const OAT_DROP: c_int = 1;
pub const OAT_POST_ALTER: c_int = 2;

pub const B_BACKEND: c_int = 1;
pub const B_AUTOVAC_WORKER: c_int = 4;
pub const SPI_OK_SELECT: c_int = 5;
pub const PG_NOTICE: i32 = 18;
pub const DEPENDENCY_NORMAL: c_char = b'n' as c_char;
pub const PERFORM_DELETION_CONCURRENTLY: c_int = 0x02;

pub const PROGRESS_COMMAND_CREATE_INDEX: u64 = 3;
pub const PROGRESS_CREATEIDX_COMMAND_CREATE: u64 = 1;
pub const PROGRESS_CREATEIDX_COMMAND_CREATE_CONCURRENTLY: u64 = 2;
pub const PROGRESS_CREATEIDX_COMMAND_REINDEX: u64 = 3;
pub const PROGRESS_CREATEIDX_COMMAND_REINDEX_CONCURRENTLY: u64 = 4;
pub const PROGRESS_CREATEIDX_SUBPHASE: c_int = 10;
pub const PROGRESS_CREATEIDX_TUPLES_TOTAL: c_int = 11;
pub const PROGRESS_CREATEIDX_TUPLES_DONE: c_int = 12;

// ---- PostgreSQL SQLSTATE encoding (`utils/errcodes.h`) ----
#[inline]
pub const fn pg_sqlstate(code: &[u8; 5]) -> u32 {
    (((code[0].wrapping_sub(b'0')) & 0x3F) as u32)
        + ((((code[1].wrapping_sub(b'0')) & 0x3F) as u32) << 6)
        + ((((code[2].wrapping_sub(b'0')) & 0x3F) as u32) << 12)
        + ((((code[3].wrapping_sub(b'0')) & 0x3F) as u32) << 18)
        + ((((code[4].wrapping_sub(b'0')) & 0x3F) as u32) << 24)
}

pub const ERRCODE_INVALID_PARAMETER_VALUE: u32 = pg_sqlstate(b"22023");
pub const ERRCODE_INTERNAL_ERROR: u32 = pg_sqlstate(b"XX000");
pub const ERRCODE_WRONG_OBJECT_TYPE: u32 = pg_sqlstate(b"42809");
pub const ERRCODE_INSUFFICIENT_PRIVILEGE: u32 = pg_sqlstate(b"42501");
pub const ERRCODE_FEATURE_NOT_SUPPORTED: u32 = pg_sqlstate(b"0A000");
pub const ERRCODE_NULL_NOT_ALLOWED: u32 = pg_sqlstate(b"22004");
pub const ERRCODE_UNDEFINED_TABLE: u32 = pg_sqlstate(b"42P01");
pub const ERRCODE_UNDEFINED_FUNCTION: u32 = pg_sqlstate(b"42883");
pub const ERRCODE_TRIGGER_VIOLATED: u32 = pg_sqlstate(b"39P01");
pub const ERRCODE_PROGRAM_LIMIT_EXCEEDED: u32 = pg_sqlstate(b"54000");

// ---- Sift page, segment, and superblock geometry (`src/core/page.h`, `src/core/sift.h`) ----
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
pub const SIFT_FORMAT_MAJOR: u16 = 1;
pub const SIFT_FORMAT_MINOR: u16 = 11;
pub const SIFT_LANES: usize = 8;
pub const SIFT_META_BM25_64BIT: u32 = 2048;
pub const SIFT_SEG_SCOPE: u16 = 0x0008;
pub const SIFT_PT_SEGHEADER: u16 = 3;
pub const SIFT_PT_WBUFDATA: u16 = 7;

pub const SIFT_SB_PAGES: usize = if cfg!(feature = "sb-shift-3") { 8 } else { 256 };
pub const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);

// ---- Sift memory budget & write modes (`src/core/memtrack.h`, `src/core/page_io.h`) ----
pub const SIFT_BUDGET_WORK_MEM: c_int = 0;
pub const SIFT_BUDGET_MAINT_MEM: c_int = 2;
pub const SIFT_MEM_MIN_QUERY_BYTES: usize = 256 * 1024;
pub const SIFT_MEM_MIN_MAINT_BYTES: usize = 1024 * 1024;
pub const SIFT_ADMIT_SPILL: i32 = 1;
pub const SIFT_ADMIT_DENY: i32 = 2;

pub const SIFT_WRITE_BULK: c_int = 0;
pub const SIFT_WRITE_SHARED: c_int = 1;
pub const SIFT_WRITE_INIT: c_int = 2;
pub const SIFT_WRITE_LAYOUT: c_int = 3;

// ---- Sift maintenance, scheduler, and picker constants (`src/core/maint/*.h`) ----
pub const SIFT_MAINT_MAX_WORKERS: usize = 256;
pub const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
pub const SIFT_MAINT_TIER_DEFAULT: i32 = -1;
pub const SIFT_MAINT_COALESCED_SHARDS: usize = 8;
pub const SIFT_MAINT_REL_HOLDS: usize = 64;
pub const SIFT_MAINT_MODE_OFF: u32 = 0;
pub const SIFT_MAINT_MODE_DYNAMIC: u32 = 2;
pub const SIFT_MAINT_MODE_LAUNCHER: u32 = 3;

pub const SIFT_MSTEP_DONE: u32 = 0;
pub const SIFT_MSTEP_MORE: u32 = 1;
pub const SIFT_MSTEP_BUSY: u32 = 2;
pub const SIFT_MSTEP_DEFERRED: u32 = 3;
pub const SIFT_MSTEP_FAILED: u32 = 4;
pub const SIFT_MSTEP_GONE: u32 = 5;
pub const SIFT_STEP_DONE: c_int = 1;

pub const SIFT_MK_QUARANTINE_MARK: u32 = 0;
pub const SIFT_MK_SLAB_FLUSH: u32 = 1;
pub const SIFT_MK_COMPACT_PART: u32 = 3;
pub const SIFT_MK_DERIVED_REFRESH: u32 = 10;
pub const SIFT_MK_N: u32 = 14;

pub const SIFT_TIER_P0: i32 = 0;
pub const SIFT_TIER_P1: i32 = 1;
pub const SIFT_TIER_P2: i32 = 2;
pub const SIFT_TIER_P3: i32 = 3;

pub const SIFT_NJOBS: usize = 10;
pub const SIFT_JOB_NONE: i32 = 0;
pub const SIFT_JOB_ROLLUP: i32 = 6;
pub const SIFT_KICK_SPAWNED: u32 = 2;

pub const SIFT_SKIP_NONE: u32 = 0;
pub const SIFT_SKIP_LOCK_BUSY: u32 = 1;
pub const SIFT_SKIP_PACER_OLTP: u32 = 2;
pub const SIFT_SKIP_ERROR: u32 = 4;
pub const SIFT_SKIP_QUARANTINED: u32 = 6;
pub const SIFT_SKIP_PREPARED_XACT: u32 = 7;
pub const SIFT_SKIP_STANDBY_STREAM: u32 = 8;
pub const SIFT_SKIP_STANDBY_LAG: u32 = 9;
pub const SIFT_SKIP_CAP_REACHED: u32 = 15;
pub const SIFT_SKIP_PAUSED: u32 = 16;

pub const PICK_BEST: u32 = 0;
pub const PICK_FAIR: u32 = 1;
pub const PICK_UNSERVED: u32 = 2;
pub const PICK_STARVED: u32 = 3;

// ---- Sift SHM / lease / parallel / pacer constants (`src/core/shm/*.h`) ----
pub const SIFT_SHM_TID_LEASES: usize = 4096;
pub const SIFT_SHM_TID_UNLEASED: usize = 4096;
pub const SIFT_SHM_MANIFEST_SLOTS: usize = 8192;
pub const SIFT_DHASH_SHARDS: usize = 64;
pub const SIFT_LEASE_SLOTS: usize = 4096;
pub const SIFT_LEASE_CLAIM_SHARDS: usize = 64;
pub const SIFT_RETIRED_SHARDS: usize = 16;
pub const SIFT_PART_APPEND_SLOTS: usize = 4096;
pub const SIFT_PART_LOCK_STRIPES: usize = 4096;
pub const SIFT_PAR_MAX_THREADS: usize = 256;
pub const SIFT_TID_DYN_MAX_CHUNKS: usize = 32;
pub const SIFT_TID_DYN_SHARDS: usize = 128;
pub const SIFT_TID_LEASE_CLAIMING: u32 = u32::MAX;
pub const LOCK_YIELD_SLOTS: usize = 64;
pub const PACER_DB_SLOTS: usize = 64;
pub const WAL_REL_SLOTS: usize = 64;

// ---- Sift metadata / inspection / directory / core misc constants ----
pub const SIFT_META_FAILURES_MASK: u32 = 0xFF;
pub const SIFT_META_LONG_WORDS: u32 = 256;
pub const SIFT_META_QUARANTINED: u32 = 0x0004_0000;
pub const SIFT_FMT_EMPTY: u32 = 0;
pub const SIFT_FMT_KNOWN: u32 = 1;
pub const SIFT_FMT_OTHER: u32 = 2;
pub const SIFT_FMT_BAD: u32 = 3;

pub const SIFT_BGW_BUILD_OFFSET: usize = 112;
pub const SIFT_DSM_CODE_ID_BYTES: usize = 16;
pub const SIFT_CHECK_WHOLE: u64 = u64::MAX;
pub const SIFT_DIR_FLAT_MAX: c_int = 128;
pub const SIFT_DIR_POLICY_MAX: c_int = 1024;
pub const SIFT_ERR_ARENA_FULL: u32 = 6;
pub const SIFT_ESC_PART_ALL: u64 = 0;
pub const SIFT_F2_VACUUM_READ_LOCK_BLKNO: u32 = 0xFFFF_F804;
pub const SIFT_UNCONNECTED_DB_GONE: u32 = 2;
pub const SIFT_WK_TBL_SETTLE: u32 = 8;

// ---- Sift column / table / agg / col_delta constants ----
pub const SIFT_COL_MAX_COLS: usize = 128;
pub const SIFT_GQ_Q: u32 = 4;
pub const SIFT_CDCOL_IS_NULL: u8 = 1 << 0;
pub const SIFT_CDENT_FLAG_LEAF_ADDR: u8 = 1 << 4;

pub const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub const SIFT_TBL_REC_SPEC: u16 = 0x0002;
pub const SIFT_TBL_VER_ALL: c_int = 0;
pub const SIFT_TBL_VER_NONE: c_int = 1;
pub const SIFT_SPEC_NONE: c_int = 0;
pub const SIFT_TOMB_UPDATE: u16 = 2;
pub const TBL_PAGE_INIT: u32 = 600;
pub const TBL_WBUF_HDR_PAGE_OFF: usize = 128;
pub const FIRST_DATA_BLKNO: u32 = 2;

pub const SAGG_SRC_ATTR: u32 = 0;
pub const SAGG_E_RECORDSET: u32 = 1;
pub const SAGG_J_INNER_EQUI: u32 = 1;
pub const SAGG_J_LEFT_EQUI: u32 = 2;
pub const SIFT_AGG_SCALE_DATUM: i32 = -1;
pub const SIFT_AGG_BQ_RELID: u32 = 1;
pub const SIFT_SIP_PRIV_FACT_QUALS: i32 = 1;
pub const SIFT_SIP_PRIV_DIM_QUALS: i32 = 2;

pub const SCV_I32: c_int = 0;
pub const SCV_I64: c_int = 1;
pub const SCV_CODE: c_int = 3;

pub const QUANTITY_BUFFER_BYTES: usize = 40;
pub const UNNEST_BATCH_ROWS: u32 = 1024;
