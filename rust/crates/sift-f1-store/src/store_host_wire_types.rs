//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const PG_BUF_SHARE: u32 = 1;

pub const PG_BUF_EXCL: u32 = 2;

pub const PG_BUF_COND: u32 = 3;

pub const PG_ELEVEL_DEBUG2: i64 = 13;

pub const PG_ELEVEL_LOG: i64 = 15;

pub const PG_ELEVEL_WARNING: i64 = 19;

pub const PG_ELEVEL_ERROR: i64 = 21;

pub const fn make_sqlstate(c: [u8; 5]) -> u32 {
    (((c[0].wrapping_sub(b'0')) & 0x3F) as u32)
        | ((((c[1].wrapping_sub(b'0')) & 0x3F) as u32) << 6)
        | ((((c[2].wrapping_sub(b'0')) & 0x3F) as u32) << 12)
        | ((((c[3].wrapping_sub(b'0')) & 0x3F) as u32) << 18)
        | ((((c[4].wrapping_sub(b'0')) & 0x3F) as u32) << 24)
}

pub const PG_ERRCODE_PROGRAM_LIMIT_EXCEEDED: u32 = make_sqlstate(*b"54000");

pub const PG_ERRCODE_FEATURE_NOT_SUPPORTED: u32 = make_sqlstate(*b"0A000");

pub const PG_ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE: u32 = make_sqlstate(*b"55000");

pub const SIFT_TOMB_LOCK_BLKNO: u32 = 4;

pub const SIFT_PT_DIRECTORY: u32 = 2;

pub const SIFT_PT_LIVE: u32 = 5;

pub const SIFT_PT_FREELIST: u32 = 8;

pub const SIFT_WBUFPAGE_SEALED: u16 = 0x0001;

#[derive(Copy, Clone, Debug, Default)]
pub struct StoreRelationInfo {
    pub oid: u32,
    pub rel_file: u32,
    pub spc_oid: u32,
    pub db_oid: u32,
    pub is_index: bool,
    pub file_is_new: bool,
    pub is_partitioned_index: bool,
    pub is_bm25_am: bool,
    pub indrelid: u32,
    pub is_temp: bool,
    pub indisready_false: bool,
}
