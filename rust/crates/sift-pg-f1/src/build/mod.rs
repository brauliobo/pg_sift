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
pub static sift_test_col_fail_sb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_gap_blocks: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_workers: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_parallel_always: AtomicBool = AtomicBool::new(true);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_par_kb: AtomicI32 = AtomicI32::new(12288);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_merge_slices: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_peak_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_peak_log: AtomicBool = AtomicBool::new(false);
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
pub static sift_test_col_from_index_off: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_forced: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_mutant: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_from_index_used: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_table_buffers: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_segment_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_runs: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_single: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_mutant: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_open_stats: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_build_runs_overlap: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_temp_free_kb: AtomicI32 = AtomicI32::new(-1);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_spill_run_kb: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_spill_bytes: AtomicI32 = AtomicI32::new(0);
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_spill_rows: AtomicI32 = AtomicI32::new(0);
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
