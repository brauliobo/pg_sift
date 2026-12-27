//! Shared C-ABI constants for `bm25`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code, unused_imports))]

use core::ffi::c_int;

pub(crate) use sift_bm25::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
pub(crate) use sift_bm25::posting::posblk_stream::BLK_RAW;
pub(crate) use sift_bm25::{
    SIFT_FIELD_BASE, SIFT_FIELD_SEP, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_MAX_TF,
    SIFT_PREFIX_SEP,
};

#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::ERR_FEATURE_NOT_SUPPORTED;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::ERR_INVALID_PARAM;
pub(crate) const ERR_PROGRAM_LIMIT: c_int = 3;
pub(crate) const ERR_INSUFFICIENT_RESOURCES: c_int = 5;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::INDEX_MAX_KEYS;
pub(crate) const KNOB_RANGE_BYTES: c_int = 2;
pub(crate) const KNOB_TESTING_ENABLED: c_int = 8;
pub(crate) const LIMIT_FACET_CHUNK_SBS: c_int = 9;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::MAX_MERGE_FANIN;
pub(crate) const MAX_RANGES: usize = 64;
#[cfg(feature = "testing")]
pub(crate) const PG_BLCKSZ_U64: u64 = sift_abi::pg::BLCKSZ as u64;
pub(crate) const PHASE_SCAN: c_int = 2;
pub(crate) const PHASE_SPILL: c_int = 3;
pub(crate) const PHASE_MERGE: c_int = 4;
pub(crate) const PHASE_WRITE: c_int = 5;
pub(crate) const PROGRESS_DOCS: u64 = 1024;
pub(crate) const RANGES_PER_PARTICIPANT: c_int = 4;
pub(crate) const RANGE_QUEUE_BYTES: usize = 8 * 1024;
pub(crate) const SIFT_ANALYZER_KEYWORD: c_int = 1;
pub(crate) const SIFT_ATTR_MAXCOLS: usize = 8;
pub(crate) use sift_pg_base::abi::consts::SIFT_BIND_SCORE;
pub(crate) const SIFT_BIND_CAPPED: c_int = 0x02;
pub(crate) use sift_pg_base::abi::engine::SIFT_SB_SHIFT;
pub(crate) use sift_pg_core::sys::root::SIFT_BLK_PAGES;
pub(crate) use sift_pg_core::sys::root::SIFT_BLK_SHIFT;
pub const SIFT_BLKS_PER_SB: usize = sift_pg_base::abi::consts::SIFT_SB_PAGES / SIFT_BLK_PAGES;
pub(crate) const SIFT_CUR_BUF: usize = 32768;
pub(crate) const SIFT_DF_CLASSES: usize = 9;
pub(crate) const SIFT_FST_MAGIC: u32 = 0x4653_5431;
pub(crate) const SIFT_FST_VERSION: u32 = 1;
pub(crate) const SIFT_GRP_MAXTIDS: usize = 256 * 512;
pub(crate) const SIFT_KERN_PAD: usize = 64;
pub(crate) const SIFT_LIVE2_BOUNDS_MAX: u32 = 2048;
pub(crate) const SIFT_MAX_OFFSET: usize = 291;
pub(crate) const SIFT_MODE_UNORDERED: c_int = 0;
pub(crate) const SIFT_MODE_RANKED: c_int = 1;
pub(crate) const SIFT_MODE_COUNT: c_int = 2;
pub(crate) const SIFT_PREFIX_KEY_MAX: usize = SIFT_MAX_TERM_BYTES + 2;
pub const SIFT_PT_WBUFHEADER: u16 = 6;
pub const SIFT_SEC_DICT: usize = 2;
pub const SIFT_SEC_DICTIDX: usize = 3;
pub const SIFT_SEG_DIRTY: u16 = 0x0001;
pub(crate) const SIFT_SEG_POSITIONS: u16 = 0x0002;
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts::SIFT_SEG_WBUF_OPEN;
pub const SIFT_SEG_WBUF_SEALED: u8 = 3;
pub(crate) const SIFT_SEMI_MAX_SET: u64 = 65536;
pub(crate) const SIFT_SEMI_OVER: c_int = -1;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::SIFT_SIMD_ALIGN;
pub const SIFT_STEM_NONE: u8 = 0;
pub const SIFT_STEM_TS: u8 = 2;
#[cfg(feature = "testing")]
pub(crate) const SIFT_TBR_EXACT: u32 = 3;
pub(crate) const SIFT_TERM_FMT11: u8 = 0x80;
pub(crate) const SIFT_UNIQUE_TERM_BYTES: usize = 9;
pub(crate) const SIFT_WBUFPAGE_DELETED: u16 = 0x0020;
pub const SIFT_STEP_IDLE: core::ffi::c_int = 0;
pub const SIFT_WBUFPAGE_SPANS: u16 = 0x0002;
pub(crate) const SIFT_WBUFPAGE_WIDE: u16 = 0x0004;
pub(crate) const SIFT_WBUF_FORMAT_WIDE: u16 = 6;
pub(crate) const SIFT_WBUF_FORMAT_FIELDS: u16 = 8;
pub(crate) const SIFT_WBUF_FORMAT_POS: u16 = 10;
pub const SIFT_WBUF_SUMMARY_MAGIC: u32 = 0x5357_4253;
pub const SIFT_WBUF_SUMMARY_OFF: usize = 104;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::SQ_FUZZY;
#[allow(unused_imports)]
pub(crate) use sift_pg_base::abi::consts::SQ_REGEX;
pub(crate) const WAIT_RANGE_FIN: c_int = 3;
