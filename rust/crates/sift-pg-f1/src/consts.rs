//! Canonical Format 1 constants shared across `f1/*`.
//!
//! Re-exports canonical PostgreSQL and Sift constants from `crate::abi::consts`
//! and `sift_abi` so zero constants are redeclared inside `f1/`.

#![allow(unused_imports)]

use core::ffi::{c_char, c_int, c_uint};

pub use crate::abi::consts::{
    MAX_BLOCK_NUMBER, SIFT_COL_MAX_COLS, SIFT_LANES, SIFT_PAGE_DATA_OFFSET, SIFT_PAGEMASK_WORDS,
    SIFT_SB_PAGES, SIFT_SEG_SCOPE,
};
pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_SEG_IMMUTABLE};
pub use sift_abi::pg::{BLCKSZ, BLCKSZ as SIFT_BLCKSZ};

pub use sift_f1_store::wire::SIFT_MAX_EXTENTS;
pub const SIFT_PAGE_SPECIAL_SIZE: usize = 16;

pub const MAX_HEAP_TUPLES_PER_PAGE: u32 = 291;
pub const SIFT_COL_UNIT_MAX_ROWS: u32 = (SIFT_SB_PAGES as u32) * MAX_HEAP_TUPLES_PER_PAGE;
pub use crate::abi::consts_shared::SIFT_VEC_PAD as SIFT_COL_PAD;
pub use sift_pg_col::host::types::{
    MAINT_HALF, SIFT_CGORD_CAP, SIFT_COL_CUT_MAX, SIFT_COL_DICT_MAX_ENTRY,
    SIFT_CONN_MAX_CONNECTIONS, SIFT_PAGG_MAX_DIMS, SIFT_PAGG_MAX_MEAS, SIFT_PAGG_MAX_RDIMS,
    SIFT_PAGG_MAX_ROLLUPS,
};
pub const SIFT_SCAN_INLINE: i32 = 0;

pub const COLU_MAGIC: u32 = 0x554C_4F43;
pub const COLK_MAGIC: u32 = 0x4B4C_4F43;
pub const COLK_TABFIRST: u32 = 1u32 << 24;

pub const SIFT_COLENC_CONST: u8 = 0;
pub const SIFT_COLENC_FOR: u8 = 1;
pub const SIFT_COLENC_PACK: u8 = 2;
pub const SIFT_COLENC_CC: u8 = 4;
pub const SIFT_COLENC_STRS: u8 = 5;
pub const SIFT_COLENC_ISTR: u8 = 6;

pub const SIFT_COLC_NULLS: u8 = 0x01;
pub const SIFT_COLC_OVF: u8 = 0x02;
pub const SIFT_COLC_TAGS: u8 = 0x04;
pub const SIFT_COLC_KINDS: u8 = 0x08;

pub const SIFT_COLZ_NOSUM: u32 = 0x01;
pub const SIFT_COLZ_NAN: u32 = 0x02;
pub const SIFT_COLZ_CONST: u32 = 0x04;
pub const SIFT_COLZ_OVERFLOW: u32 = 0x08;
pub const SIFT_COLZ_INLINE: u32 = 0x10;
pub const SIFT_COLZ_JNULL: u32 = 0x20;
/// Size in bytes of C `SiftAggVexpr` (`src/agg/vexpr.h`).
pub const SIFT_AGG_VEXPR_BYTES: usize = 41_616;

// ---- Deduplicated Format 1 constants ----
pub const BT_EQUAL: c_int = 3;
pub const BT_GREATER: c_int = 5;
pub const BT_LESS: c_int = 1;
pub const MONEY_TYPE_OID: u32 = 790;
pub use crate::abi::consts_shared::INDEX_MAX_KEYS;
pub(crate) use crate::table::col::dict_ser::{DICT_BLOCKS, DICT_LOOKUP, DICT_LOOKUP_COUNT};
pub use MONEY_TYPE_OID as CASHOID;
pub use sift_pg_table::types::MAX_GENERIC_XLOG_PAGES;
pub const MIRROR_MAGIC: u32 = 0x3152_524D;
pub use crate::abi::consts_shared::PG_ERROR;
pub const ROLL_PIECES: usize = 8;
pub const SCL_SCALAR: c_int = 0;
pub const SCV_F64: c_int = 2;
pub const SEG_CUT_MAGIC: u32 = 0x5455_4343;
pub const SEG_STAMPS_JOURNALS_MAGIC: u32 = 0x4A54_5343;
pub const SEG_STAMPS_MAGIC: u32 = 0x5054_5343;
pub const SF1P_NULL: c_int = 0;
pub const SF1V_SOME: c_int = 1;
pub use crate::abi::consts_shared::{SIFT_AGG_MAX_COLS, SIFT_AGG_SCORE_ATTNO};
pub const SIFT_CAGG_SUMSQ_OVF: u32 = 1;
pub use crate::table::col::gorder::read::{SIFT_CGORD_COMPACT, SIFT_CGORD_STR_MAX};
pub use crate::table::col::gorder::seek::{SIFT_CGORD_POS, SIFT_CGORD_SEEK};
pub const SIFT_COLL_CODE: c_int = 3;
pub const SIFT_COLL_F64: c_int = 2;
pub const SIFT_COLL_I32: c_int = 0;
pub const SIFT_COLL_I64: c_int = 1;
pub const SIFT_COLO_NOACL: u32 = 8;
pub const SIFT_COLO_POINTS: u32 = 16;
pub const SIFT_COLO_POINT_ROWS: u32 = 64;
pub const SIFT_COLSRC_MAX_LEAVES: usize = 128;
pub const SIFT_COL_FORMAT_KEYED: u8 = 17;
pub const SIFT_COL_FORMAT_KINDS: u16 = 6;
pub const SIFT_COL_FORMAT_PRESENCE: c_int = 15;
pub const SIFT_COL_FORMAT_TAGS: c_int = 4;
pub const SIFT_COL_IDXPAD: usize = 16;
pub const SIFT_COL_META_FLAG: u32 = 65536;
pub use crate::abi::consts_shared::SIFT_CONN_OK;
pub(crate) use crate::table::col::gorder::seek::SIFT_CPOINT_TID_MAXOFF;
pub(crate) use crate::table::col::point::{SIFT_CPOINT_DENSE, SIFT_CPOINT_EMPTY, SIFT_CPOINT_LIST};
pub(crate) use crate::table::col::runs::{SIFT_CRUN_HDR, SIFT_CRUN_ORD};
pub const COL_TEST_IS_NULL: u32 = sift_col_api::ColTestKind::IsNull as u32;
pub const COL_TEST_LUT: u32 = sift_col_api::ColTestKind::Lut as u32;
pub const COL_TEST_NONE: u32 = sift_col_api::ColTestKind::None as u32;
pub const COL_TEST_NON_NULL: u32 = sift_col_api::ColTestKind::NonNull as u32;
pub const COL_TEST_NOT_RANGE: u32 = sift_col_api::ColTestKind::NRange as u32;
pub const COL_TEST_NOT_SET: u32 = sift_col_api::ColTestKind::NSet as u32;
pub const COL_TEST_RANGE: u32 = sift_col_api::ColTestKind::Range as u32;
pub const COL_TEST_SET: u32 = sift_col_api::ColTestKind::Set as u32;
pub const SIFT_CUNIT_UNKNOWN: u32 = u32::MAX;
pub use sift_f1_store::wire::SIFT_DIR_WIDE_MAX;
pub const SIFT_F1_MAX_ELEM_COLS: usize = 16;
pub const SIFT_GORD_EXACT: c_int = 1;
pub const SIFT_MERGE_FANIN: c_int = 8;
pub const SIFT_META_OFF_ANALYZER_HASH: usize = 16;
pub const SIFT_META_OFF_FLAGS: usize = 20;
pub const SIFT_PAGG_CAL: c_int = 128;
pub const SIFT_ROWFILE_BLOCK_MAX: usize = 32768;
pub const SIFT_ROWFILE_BLOCK_MIN: usize = 1024;
pub const SIFT_ROWS_FILE: c_int = 1;
pub const SIFT_ROWS_MEMORY: c_int = 2;
pub use crate::abi::consts_shared::SIFT_SCOPE_MAX;
pub const SIFT_SEG_BYKEY: u16 = 0x0020;
pub const SIFT_SEG_BYTID: u16 = 0x0010;
pub const SIFT_SEG_KEYED: u16 = 0x0800;
pub const SIFT_SEG_LSTATS: u16 = 0x1000;
pub const SIFT_SEG_ROOTS: u16 = 4;
pub use crate::abi::consts_shared::SIFT_SEG_TOMB;
pub const SIFT_SEG_UNIT: u16 = 0x8000;
pub const SIFT_SEG_VERS: u16 = 0x0400;
pub const SIFT_SEG_XPENDING: u16 = 64;
pub const SIFT_SEG_XSTAMP: u16 = 0x4000;
pub const SHRINK_BLOCKED_BY_LOCK: u16 = 2;
pub const SIFT_SLICE_SLACK_PCT: u32 = 12;
pub const SIFT_SRCZONE_MAX: usize = 256;
pub const SIFT_SRC_CAL: c_int = 128;
pub const SIFT_SRC_MAX_MEAS: usize = 8;
pub const SIFT_SRC_MAX_RDIMS: usize = 6;
pub const SIFT_SRC_PAD: usize = 64;
pub(crate) use crate::bm25::consts::SIFT_STEP_IDLE;
pub const SIFT_SUPER_MAX_FAN: usize = 256;
pub const SIFT_SUPER_MIN_FAN: u32 = 2;
pub const SIFT_TBL_SEG_TOMB: u16 = 0x0200;
pub const SIFT_TBL_SEG_WBUF: u16 = 0x0100;
pub const SIFT_TOMB_LOCK: u16 = 3;
pub const SKIP_FALLBACK: i32 = 3;
pub const SKIP_LOCK: i32 = 1;
pub const SKIP_SNAPSHOT: i32 = 2;
pub const SKIP_STANDBY: i32 = 0;
pub const SSN_ISNULL: c_int = 1;
pub const XST_ABORTED: u8 = 3;
pub const XST_COMMITTED: u8 = 1;
pub const XST_NONE: u8 = 0;
pub const XST_OPEN: u8 = 2;
pub const LOAD_SBS: i32 = 8;
pub const SIFT_CAL_DAY: i32 = 1;
pub const SIFT_CAL_MONTH: i32 = 2;

pub const BT_LESS_EQUAL: c_int = 2;
pub const BT_GREATER_EQUAL: c_int = 4;
