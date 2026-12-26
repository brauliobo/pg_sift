//! Format 1 root modules (`src/col/f1/{acct,cluster,rel_ops,supersede,rowkey,am,rel_cache,tomblog,verify}.c` cutover).

pub mod a3_ops;
pub mod a3_rel_am;
pub mod a3_rk_ops;
pub mod a3_rk_tl;
pub mod a3_vfy_pg;
pub mod acct;
pub mod am;
pub mod c_logic_ffi;
pub mod choices_cube_ffi;
pub mod cluster;
pub mod rel_cache;
pub mod rel_cache_api;
pub mod rel_ops;
pub mod rollup_driver;
pub mod rollup_orch;
pub mod rowfile_driver_ffi;
pub mod rowkey;
pub mod scan_sample_ffi;
pub mod spool_driver_ffi;
pub mod supersede;
#[cfg(feature = "testing")]
pub mod test_scope_sql;
#[cfg(feature = "testing")]
pub mod test_sql;
pub mod tomblog;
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
