//! C-ABI data shared by aggregate execution and `sift-ffi` (plan scope route cache).

use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;

/// C-ABI mirror of `SiftAggScopeRoute` (`src/agg/scope/route.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScopeRoute {
    pub summary_oid: u32,
    pub ord: c_int,
    pub keys: *mut c_void,
    pub dim: c_int,
    pub joined: bool,
    pub once: bool,
    pub _pad0: [u8; 2],
    pub member_col: c_int,
    pub _pad1: c_int,
    pub share: f64,
    pub why: *const c_char,
    pub router: *const c_void,
    pub active_summary_oid: u32,
    pub active_ord: c_int,
    pub kept: i64,
    pub total: i64,
    pub next: *mut CSiftAggScopeRoute,
}
