//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

pub const Q_REL_NAME: u32 = 1;

pub const Q_REL_NS: u32 = 2;

pub const Q_REL_OID: u32 = 3;

pub const Q_WAL_NEWLEN: u32 = 4;

pub const Q_WAL_OLDLEN: u32 = 5;

pub const Q_OPT_F2_GUCS: u32 = 12;

pub const Q_OPT_F1_STR_GUC: u32 = 13;

pub const Q_OPT_IS_BIN_UPGRADE: u32 = 14;

pub const Q_ROW_SCAN_REL: u32 = 17;

pub const Q_ROW_SCAN_SNAP: u32 = 18;

pub const Q_UTIL_REINDEX_CB: u32 = 24;

pub const Q_UTIL_VAL_NOTE: u32 = 26;

pub const Q_UTIL_GET_VAC_WK: u32 = 27;

pub const Q_UTIL_SET_VAC_WK: u32 = 28;

pub const Q_UTIL_ALTER_SET_CMDS: u32 = 29;

pub const Q_UTIL_LIST_LEN: u32 = 30;

pub const Q_UTIL_LIST_NTH_OID: u32 = 31;

pub const Q_UTIL_LIST_NTH_PTR: u32 = 32;

pub const Q_UTIL_NODE_TAG: u32 = 34;
