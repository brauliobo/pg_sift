//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct CSiftXsCache {
    pub hit: u64,
    pub miss: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParBgPolicyEnv {
    pub standalone: bool,
    pub blocked: bool,
    pub paced: bool,
    pub max_parallel_maint: i32,
    pub max_parallel: i32,
    pub rel_pw: i32,
    pub maint_async_enabled: bool,
    pub diag_configured_max: i32,
    pub diag_effective_max: i32,
}
