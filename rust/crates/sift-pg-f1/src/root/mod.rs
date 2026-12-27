pub mod acct;
pub mod am;
pub mod c_logic_exports;
pub mod choices_cube_exports;
pub mod chunk_spool;
pub mod cluster;
pub mod pg_callbacks;
pub mod pg_verify;
pub mod rel;
pub mod rel_cache;
pub mod rel_cache_api;
pub mod relation_access;
pub mod rollup_driver;
pub mod rollup_orch;
pub mod rowfile;
pub mod rowkey;
pub mod rowkey_checks;
pub mod scan_sample_exports;
pub mod supersede;
#[cfg(feature = "testing")]
pub mod test_scope_sql;
#[cfg(feature = "testing")]
pub mod test_sql;
pub mod tomblog;
pub mod tombstone_vacuum;
pub mod verify;
pub mod verify_orch;
use core::ffi::c_char;
use core::mem::size_of;
/// C-ABI mirror of `SiftClusterZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftClusterZoneC {
    pub order: u64,
    pub lo: f64,
    pub hi: f64,
}
/// C-ABI mirror of `SiftLeafClust` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLeafClustC {
    pub n: i64,
    pub useful_pct: f64,
    pub point: f64,
    pub range: f64,
    pub ideal: f64,
    pub depth: f64,
    pub corr: f64,
    pub has_range: bool,
    pub has_corr: bool,
    pub _pad: [u8; 6],
    pub verdict: *const c_char,
}
impl Default for SiftLeafClustC {
    fn default() -> Self {
        Self {
            n: 0,
            useful_pct: 0.0,
            point: 0.0,
            range: 0.0,
            ideal: 0.0,
            depth: 0.0,
            corr: 0.0,
            has_range: false,
            has_corr: false,
            _pad: [0; 6],
            verdict: core::ptr::null(),
        }
    }
}
const _: () = assert!(size_of::<SiftClusterZoneC>() == 24);
const _: () = assert!(size_of::<SiftLeafClustC>() == 72);
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_root: sift_pg_base::FnTable<21> = sift_pg_base::FnTable([
    am::sift_col_stmt_cid as *const ::core::ffi::c_void,
    am::sift_col_stmt_finish as *const ::core::ffi::c_void,
    am::sift_col_stmt_loaded as *const ::core::ffi::c_void,
    am::sift_col_stmt_start as *const ::core::ffi::c_void,
    am::sift_col_updates_supersede as *const ::core::ffi::c_void,
    rel_cache_api::sift_col_index_meta as *const ::core::ffi::c_void,
    rel_cache_api::sift_col_leaf_stats as *const ::core::ffi::c_void,
    rel_cache_api::sift_col_zones as *const ::core::ffi::c_void,
    rowkey::sift_col_index_attno_in as *const ::core::ffi::c_void,
    rowkey::sift_col_primary_key as *const ::core::ffi::c_void,
    rowkey::sift_col_row_key_attno as *const ::core::ffi::c_void,
    rowkey::sift_col_row_key_notnull as *const ::core::ffi::c_void,
    rowkey::sift_col_row_key_on as *const ::core::ffi::c_void,
    rowkey::sift_col_row_key_unique as *const ::core::ffi::c_void,
    rowkey::sift_col_track_old_keys as *const ::core::ffi::c_void,
    rowkey::sift_col_unique_key_att as *const ::core::ffi::c_void,
    tomblog::maint_bulkdelete_tomb as *const ::core::ffi::c_void,
    tomblog::sift_col_log as *const ::core::ffi::c_void,
    tomblog::sift_col_log_appender as *const ::core::ffi::c_void,
    tomblog::sift_col_log_create as *const ::core::ffi::c_void,
    tomblog::sift_col_log_header as *const ::core::ffi::c_void,
]);
