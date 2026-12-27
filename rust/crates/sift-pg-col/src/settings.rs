use core::sync::atomic::{AtomicI32, AtomicI64, AtomicU64};
pub const SIFT_COL_FORMAT_MINOR: i32 = 15;
#[unsafe(no_mangle)]
pub static sift_col_format_minor: AtomicI32 = AtomicI32::new(SIFT_COL_FORMAT_MINOR);
pub static SIFT_COL_AUTO_MERGE_FRAGMENTATION: AtomicU64 = AtomicU64::new(2.0_f64.to_bits());
pub static SIFT_COL_AUTO_MERGE_BUFFER_PCT: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
pub static SIFT_COL_AUTO_MERGE_WAL_PCT: AtomicU64 = AtomicU64::new(5.0_f64.to_bits());
pub static SIFT_COL_UNIT_FLOOR: AtomicI32 = AtomicI32::new(2048);
#[cfg(feature = "testing")]
pub static SIFT_COL_FOLD_COUNTS: AtomicI64 = AtomicI64::new(0);
pub static SIFT_COL_HF_BLOCK_HITS: AtomicI64 = AtomicI64::new(0);
pub static SIFT_CATALOG_MEMO_HITS: AtomicU64 = AtomicU64::new(0);
pub static SIFT_COL_DEAD_SEGMENTS: AtomicI64 = AtomicI64::new(0);
