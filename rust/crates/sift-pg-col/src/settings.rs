use core::sync::atomic::{AtomicI32, AtomicI64, AtomicU64};
pub const SIFT_COL_FORMAT_MINOR: i32 = 15;
#[unsafe(no_mangle)]
pub static sift_col_format_minor: AtomicI32 = AtomicI32::new(SIFT_COL_FORMAT_MINOR);
#[unsafe(no_mangle)]
pub static sift_col_auto_merge_fragmentation: AtomicU64 = AtomicU64::new(2.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_auto_merge_buffer_pct: AtomicU64 = AtomicU64::new(1.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_auto_merge_wal_pct: AtomicU64 = AtomicU64::new(5.0_f64.to_bits());
#[unsafe(no_mangle)]
pub static sift_col_unit_floor: AtomicI32 = AtomicI32::new(2048);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_col_fold_counts: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_col_hf_block_hits: AtomicI64 = AtomicI64::new(0);
#[unsafe(no_mangle)]
pub static sift_catalog_memo_hits: AtomicU64 = AtomicU64::new(0);
#[unsafe(no_mangle)]
pub static sift_col_dead_segments: AtomicI64 = AtomicI64::new(0);
