//! Pure-Rust data records and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

pub const RELKIND_PARTITIONED_INDEX: u8 = b'I';

pub const SHARE_UPDATE_EXCL: i64 = 4;

pub const ACCESS_EXCL: i64 = 8;

pub const NAMESPACE_RELATION_ID: u64 = 2615;

pub const BRIN_AM_OID: u32 = 3580;

pub const AST_ALTER_TABLE: u64 = 1;

pub const AST_ALTER_SCHEMA: u64 = 2;

pub const AST_DISCARD: u64 = 4;

pub const AST_DROP: u64 = 5;

pub const AST_INDEX: u64 = 6;

pub const AST_REINDEX: u64 = 7;

pub const AST_TRUNCATE: u64 = 8;

pub const AST_VACUUM: u64 = 9;

pub const AST_CLUSTER_OR_REPACK: u64 = 10;

pub const AST_RENAME: u64 = 11;

pub const AT_ADD_COL: u64 = 1;

pub const AT_REMOVE_COL: u64 = 2;

pub const AT_ALTER_COL_TYPE: u64 = 3;

pub const AT_REMOVE_NOT_NULL: u64 = 4;

pub const AT_REMOVE_CONSTRAINT: u64 = 5;

pub const AT_SET_RELOPTS: u64 = 6;

pub const AT_RESET_RELOPTS: u64 = 7;

pub const AT_SET_AM: u64 = 8;
