use core::sync::atomic::{AtomicBool, AtomicI32};
/* ---- Global GUCs exported to C (originally in store.c and am.c) ---- */
#[unsafe(no_mangle)]
pub static sift_tbl_write_buffer_limit: AtomicI32 = AtomicI32::new(4096);
#[unsafe(no_mangle)]
pub static sift_tbl_wide_rows: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_vblock_floor: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_max_segments: AtomicI32 = AtomicI32::new(1024);
#[unsafe(no_mangle)]
pub static sift_tbl_init_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_seal_gate: AtomicI32 = AtomicI32::new(0);
#[unsafe(no_mangle)]
pub static sift_tbl_inline_promote: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_hot_update: AtomicBool = AtomicBool::new(true);
#[unsafe(no_mangle)]
pub static sift_tbl_backpressure: AtomicI32 = AtomicI32::new(0);
