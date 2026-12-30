//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::size_of;

pub const LOCK_TUPLE_EXCLUSIVE: c_int = 3;

pub const LW_EXCLUSIVE: c_int = 0;

pub const LW_SHARED: c_int = 1;

pub const SIFT_BLOB_FLAG_INLINE: u16 = 1 << 1;

pub const SIFT_BLOB_FLAG_LZ4: u16 = 1 << 0;

pub const SIFT_CDC_FOLD: c_int = 1;

pub const SIFT_COL_DELTA_PAGE_ROOM: u32 = 8088;

pub const SIFT_COL_DELTA_RUN_OUT_BYTES: usize = 8192;

pub const SIFT_PAGE_HDR_SIZE: usize = 24;

pub const SIFT_PT_COL_DELTA: u16 = 42;

pub const SIFT_PT_COL_DELTA_DIR: u16 = 47;

pub const SIFT_SPEC_ACTIVE: c_int = 1;

pub const SIFT_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;

pub const SIFT_TBL_WIDE_THRESHOLD: u32 = 4096;

pub const TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS: u8 = 1 << 0;

pub const XACT_EVENT_PARALLEL_PRE_COMMIT: c_int = 6;

pub const LOCK_WAIT_BLOCK: c_int = 0;

pub const LOCK_WAIT_SKIP: c_int = 1;

pub const SIFT_CDDIR_CHAIN_MASK: u16 = 1;

pub const SIFT_CDDIR_MAGIC: u32 = 0x4344_4452;

pub const SIFT_CDDIR_VER: u16 = 1;

pub const TABLE_ERR_INTERNAL: c_int = 0;

pub const TABLE_ERR_INVALID_PARAM: c_int = 1;

pub const TABLE_ERR_FEATURE_NOT_SUPPORTED: c_int = 2;

pub const TABLE_ERR_PROGRAM_LIMIT_EXCEEDED: c_int = 3;

pub const TABLE_ERR_LOCK_NOT_AVAILABLE: c_int = 4;

pub const TABLE_ERR_UNDEFINED_COLUMN: c_int = 5;

pub const TABLE_ERR_UNDEFINED_OBJECT: c_int = 6;

pub const TABLE_ERR_EVENT_TRIGGER_PROTOCOL: c_int = 7;

pub const TABLE_ERR_WRONG_OBJECT_TYPE: c_int = 8;

pub const TABLE_ERR_SERIALIZATION_FAILURE: c_int = 9;

pub const TABLE_ERR_TOO_MANY_COLUMNS: c_int = 10;

pub const TABLE_ERR_OBJ_NOT_PREREQ: c_int = 11;

pub const TABLE_ERR_DEPENDENT_OBJECTS: c_int = 12;

pub const TABLE_ERR_DUPLICATE_COLUMN: c_int = 13;

pub const TABLE_ERR_DATATYPE_MISMATCH: c_int = 14;

pub const TABLE_ERR_DATA_CORRUPTED: c_int = 15;

pub const TABLE_ERR_UNDEFINED_TABLE: c_int = 16;

/// C-ABI layout matching `SiftRowLockPeek` (`table/f2/lock/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftRowLockPeek {
    pub locker: u32,
    pub delta_xid: u32,
    pub delta_cid: u32,
}

const _: () = assert!(size_of::<CSiftRowLockPeek>() == 12);

/// C-ABI layout matching PG `MultiXactMember` (`access/multixact.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CMultiXactMember {
    pub xid: u32,
    pub status: u32,
}

const _: () = assert!(size_of::<CMultiXactMember>() == 8);
