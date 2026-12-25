#![forbid(unsafe_code)]

//! `sift_values` epoch-based scope key store (`sift-keystore`).
//!
//! Mirrors `src/col/keystore/{keystore.h,am.c,rel.c,run.c,view.c}` over
//! `sift_f1_store::dir_substrate` only (strict zero-`tomb` boundary).

pub mod am;
pub mod rel;
pub mod run;
pub mod run_ops;
pub mod view;

pub use am::*;
pub use rel::*;
pub use run::*;
pub use view::*;

/// Table access method name for scope key stores.
pub const SIFT_KEYSTORE_AM_NAME: &str = "sift_values";
/// Relation name suffix label (`<table>_<col>_sift_values`).
pub const SIFT_KEYSTORE_LABEL: &str = "sift_values";
/// Metapage flag marking a `sift_values` relation (`SIFT_KEYSTORE_META_FLAG`).
pub const SIFT_KEYSTORE_META_FLAG: u32 =
    sift_f1_store::dir_substrate::wire::SIFT_KEYSTORE_META_FLAG;
/// Merge lock block number (`SIFT_KEYSTORE_MERGE_LOCK_BLKNO = 6`).
pub const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 =
    sift_f1_store::dir_substrate::wire::SIFT_KEYSTORE_MERGE_LOCK_BLKNO;
/// Maximum distinct keys in a single scope key store (`1 << 30`).
pub const SIFT_KEYSTORE_MAX_CODES: u64 = 1u64 << 30;
/// Maximum byte length of a single scope key (`SIFT_COL_DICT_MAX_ENTRY`).
pub const SIFT_KEYSTORE_MAX_KEY_BYTES: usize = 255;
/// `SIFT_SEG_VALRUN` column format minor (`SIFT_COL_FORMAT_VSTORE = 46`).
pub const SIFT_KEYSTORE_FORMAT_MINOR: u8 = 46;
/// `VRunHead` magic (`"VRUN"`).
pub const VRUN_MAGIC: u32 = 0x4E55_5256;
/// Run count threshold above which adjacent runs are merged (`VRUN_MERGE_ABOVE`).
pub const VRUN_MERGE_ABOVE: usize = 12;
/// Maximum adjacent runs merged in one pass (`VRUN_MERGE_WIDTH`).
pub const VRUN_MERGE_WIDTH: usize = 4;
/// Bounded single-run byte ceiling (`256 MiB`).
pub const VRUN_MAX_BYTES: u64 = 256 << 20;
