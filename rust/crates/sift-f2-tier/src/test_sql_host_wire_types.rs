//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-storage-maint` (`#![forbid(unsafe_code)]`).

pub const LOCK_ROW_EXCL: i64 = 3;

pub const TEST_SHARE_UPDATE_EXCLUSIVE_LOCK: i64 = 4;

pub const LOCK_SHARE: i64 = 5;

pub const BUF_LOCK_SHARE: i64 = 1;

pub const BUF_LOCK_EXCL: i64 = 2;

pub const REL_OPEN_RAW: i64 = 0;

pub const REL_OPEN_INDEX: i64 = 1;

pub const REL_OPEN_COL_INDEX: i64 = 2;

pub const REL_OPEN_PG_INDEX: i64 = 3;

pub const REL_OPEN_PG_TABLE: i64 = 4;

pub const REL_OPEN_STORE_TEST: i64 = 5;

pub const REL_CLOSE_REL: i64 = 0;

pub const REL_CLOSE_INDEX: i64 = 1;

pub const REL_CLOSE_TABLE: i64 = 2;

pub const RELKIND_INDEX_BYTE: i64 = b'i' as i64;

pub const F2T_FORMAT2_MAJOR: i64 = 2;

pub const F2T_FROZEN_XID: u32 = 2;

#[derive(Copy, Clone, Debug, Default)]
pub struct PgUsage {
    pub shared_blks_hit: i64,
    pub shared_blks_read: i64,
    pub shared_blks_dirtied: i64,
    pub shared_blks_written: i64,
    pub temp_blks_read: i64,
    pub temp_blks_written: i64,
    pub wal_bytes: u64,
}
