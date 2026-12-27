pub mod btree_reuse;
pub mod choices;
pub mod choices_driver;
pub mod choices_orch;
pub mod choose;
pub mod driver;
pub mod open_orch;
pub mod orch;
pub mod pg;
pub mod ranges;
pub mod run;
pub mod spill_orch;
use core::ffi::{c_int, c_void};
use core::sync::atomic::AtomicI32;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64};
pub const SIFT_BUILD_SOURCE_AUTO: c_int = 0;
pub const SIFT_BUILD_SOURCE_HEAP: c_int = 1;
pub const COLB_HEAP: c_int = 0;
pub const COLB_BTREE: c_int = 1;
pub const COLB_OLD: c_int = 2;
pub const COLB_HEAP_ROW_US: f64 = 8.4;
pub const COLB_BTREE_ROW_US: f64 = 4.8;
pub const COLB_OLD_ROW_US: f64 = 2.3;
pub const SIFT_COL_PHASE_SCAN: i64 = 2;
pub const SIFT_COL_PHASE_WRITE: i64 = 3;
pub const PROGRESS_CREATEIDX_SUBPHASE_INITIALIZE: i64 = 1;
pub const SIFT_CHOICE_AUTO: c_int = 1;
pub const SIFT_CHOICE_ADVICE: c_int = 2;
pub const SIFT_CHOICE_CAP: c_int = 4;
pub const SIFT_CHOICE_ALL: c_int = 15;
#[unsafe(no_mangle)]
pub static sift_col_build_source: AtomicI32 = AtomicI32::new(SIFT_BUILD_SOURCE_AUTO);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_source_used: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_spill_said: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_choose_mutant: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_btree: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_btree_entries: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_btree_visible: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_btree_blocks: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_btree_gate_open: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_cache_blocks: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_entries: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_blocks: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_reads: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_random: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_spool_bytes: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_walk_bytes: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_random_us: AtomicU64 = AtomicU64::new(80.0_f64.to_bits());
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_pick_seq_us: AtomicU64 = AtomicU64::new(10.0_f64.to_bits());
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_stats: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
/// C-ABI mirror of `BtCosts` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct BtCostsC {
    pub random_us: f64,
    pub seq_us: f64,
    pub measured: bool,
    pub _pad: [u8; 7],
}
/// C-ABI mirror of `ColRanges` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ColRangesC {
    pub n: c_int,
    pub leaf: c_int,
    pub def: *const c_void,
    pub bound: *mut i64,
    pub single: *mut bool,
}
pub(crate) use crate::build::pg::ops::{sift_r3_bld_init_meta, sift_r3_bld_publish_dir};
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_build: sift_pg_base::FnTable<5> = sift_pg_base::FnTable([
    pg::ops::sift_scope_refuse as *const ::core::ffi::c_void,
    pg::ops::sift_scope_report as *const ::core::ffi::c_void,
    pg::choices_par::sift_col_choices_say as *const ::core::ffi::c_void,
    pg::choices_par::sift_col_final_name as *const ::core::ffi::c_void,
    pg::choices_par::sift_col_index_ref as *const ::core::ffi::c_void,
]);

#[cfg(feature = "testing")]
pub use sift_pg_col::test::gucs::{
    SIFT_TEST_COL_BUILD_PEAK_KB, SIFT_TEST_COL_BUILD_PEAK_LOG, SIFT_TEST_COL_BUILD_RUNS,
    SIFT_TEST_COL_BUILD_RUNS_OVERLAP, SIFT_TEST_COL_BUILD_TABLE_BUFFERS, SIFT_TEST_COL_FAIL_SB,
    SIFT_TEST_COL_FROM_INDEX_FORCED, SIFT_TEST_COL_FROM_INDEX_MUTANT, SIFT_TEST_COL_FROM_INDEX_OFF,
    SIFT_TEST_COL_FROM_INDEX_USED, SIFT_TEST_COL_GAP_BLOCKS, SIFT_TEST_COL_MERGE_PAR_KB,
    SIFT_TEST_COL_MERGE_SLICES, SIFT_TEST_COL_OPEN, SIFT_TEST_COL_OPEN_KB,
    SIFT_TEST_COL_OPEN_MUTANT, SIFT_TEST_COL_OPEN_SINGLE, SIFT_TEST_COL_PARALLEL_ALWAYS,
    SIFT_TEST_COL_SEGMENT_KB, SIFT_TEST_COL_SPILL_BYTES, SIFT_TEST_COL_SPILL_ROWS,
    SIFT_TEST_COL_SPILL_RUN_KB, SIFT_TEST_COL_TEMP_FREE_KB, sift_test_col_merge_workers,
};
