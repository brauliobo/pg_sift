//! C-ABI data shared by aggregate execution and `sift-ffi` (plan expr coalesce).

use sift_abi::HostMemCtx;

/// C-ABI mirror of `SiftValSlot` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftValSlot {
    pub hash: u64,
    pub ikey: i64,
    pub sptr: *const u8,
    pub slen: u32,
    pub isnull: bool,
    pub val: usize,
}

/// C-ABI mirror of `SiftValCache` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftValCache {
    pub cache_cx: *mut HostMemCtx,
    pub slots: *mut CSiftValSlot,
    pub cap: u32,
    pub n_entries: u32,
    pub mem_bytes: usize,
    pub probes: u32,
    pub hits: u32,
    pub is_text: bool,
    pub null_valid: bool,
    pub null_isnull: bool,
    pub null_val: usize,
    pub frozen: bool,
    pub disabled: bool,
}
