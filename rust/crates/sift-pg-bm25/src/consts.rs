#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]
#[cfg(feature = "host-pg")]
pub(crate) use sift_bm25::SIFT_MAX_TF;
pub use sift_bm25::abi_consts::*;
pub(crate) use sift_bm25::dict::{
    SIFT_TERM_ALL_TF1, SIFT_TERM_INLINE, SIFT_TERM_POS, SIFT_TERM_SPARSE,
};
pub(crate) use sift_bm25::posting::posblk_stream::BLK_RAW;
pub(crate) use sift_bm25::{
    SIFT_FIELD_BASE, SIFT_FIELD_SEP, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES, SIFT_PREFIX_SEP,
};
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::abi::consts::ERR_FEATURE_NOT_SUPPORTED;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::abi::consts::ERR_INVALID_PARAM;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::abi::consts::INDEX_MAX_KEYS;
pub(crate) use sift_pg_base::abi::consts::MAX_MERGE_FANIN;
#[cfg(feature = "testing")]
pub(crate) const PG_BLCKSZ_U64: u64 = sift_abi::pg::BLCKSZ as u64;
pub(crate) use sift_pg_base::abi::consts::SIFT_BIND_SCORE;
pub use sift_pg_base::abi::consts::SIFT_SEG_WBUF_OPEN;
pub(crate) use sift_pg_base::abi::consts::SIFT_SIMD_ALIGN;
pub use sift_pg_base::abi::consts_shared::SIFT_BLKS_PER_SB;
pub(crate) use sift_pg_base::abi::engine::SIFT_SB_SHIFT;
pub(crate) use sift_pg_core::sys::root::{SIFT_BLK_PAGES, SIFT_BLK_SHIFT};
#[cfg(feature = "testing")]
pub(crate) const SIFT_TBR_EXACT: u32 = 3;
pub(crate) use sift_pg_base::abi::consts::SQ_FUZZY;
pub(crate) use sift_pg_base::abi::consts::SQ_REGEX;
