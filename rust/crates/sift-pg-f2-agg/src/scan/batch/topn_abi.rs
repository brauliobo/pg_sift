//! C-ABI layout mirrors for Format 2 Top-N tournament sources (`topn.rs`).

use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;

use sift_abi::format::SIFT_KEY_ORDER_MAX;

use super::bridge::{
    CF2AggCtx, CF2AggPart, CF2Src, F2_MAX_SCAN_BOUNDS, SIFT_AGG_MAX_COLS, SIFT_AGG_MAX_MASKS,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

pub(super) use sift_pg_agg_exec::abi::par::SIFT_TOURN_MAX_KEYS;

/// C-ABI mirror of `SiftTopNSchedTok` (`src/agg/topn/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftTopNSchedTok {
    pub best_val: i64,
    pub best_tie: i64,
    pub part_slot: u32,
    pub local_g: u32,
    pub part_idx: u32,
    pub kind: u8,
    pub null_prio: u8,
    pub tie_prio: u8,
    pub pad: u8,
}

pub(super) use sift_pg_agg_exec::abi::win_topn::CSiftTournOps;

pub(super) use sift_pg_agg_exec::abi::win_topn::CSiftTournStats;

pub(super) use sift_pg_agg_exec::gpu::scan::CSiftGpuCand;

pub(super) use sift_pg_agg_exec::gpu::scan_api::CSiftAggTopNDevice;

pub use sift_pg_agg_exec::abi::win_topn::CSiftAggTopNSpec;

pub use sift_pg_agg_exec::abi::win_topn::CSiftAggTopNSource;

const _: () = {
    assert!(size_of::<CSiftTopNSchedTok>() == 32);
    assert!(size_of::<CSiftTournOps>() == 24);
    assert!(size_of::<CSiftTournStats>() == 144);
    assert!(offset_of!(CSiftTournStats, source_bytes) == 40);
    assert!(offset_of!(CSiftTournStats, secondary_rows_decoded) == 88);
    assert!(size_of::<CSiftGpuCand>() == 32);
    assert!(size_of::<CSiftAggTopNDevice>() == 32);
    assert!(size_of::<CSiftAggTopNSpec>() == 320);
    assert!(offset_of!(CSiftAggTopNSpec, key) == 16);
    assert!(offset_of!(CSiftAggTopNSpec, order) == 192);
    assert!(offset_of!(CSiftAggTopNSpec, with_ties) == 296);
    assert!(size_of::<CSiftAggTopNSource>() == 96);
};

#[repr(C)]
pub(super) struct TopPart {
    pub part: *mut CF2AggPart,
    pub keyz: [*mut SiftZone; 2],
    pub boundz: [*mut SiftZone; F2_MAX_SCAN_BOUNDS],
    pub r#match: u32,
}

#[repr(C)]
pub(super) struct TopSrc {
    pub cx: *mut HostMemCtx,
    pub gcx: *mut HostMemCtx,
    pub c: *mut CF2AggCtx,
    pub ev: *mut CF2Src,
    pub spec: CSiftAggTopNSpec,
    pub key_leaf: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_not_null: [bool; SIFT_TOURN_MAX_KEYS],
    pub(super) dev: CSiftAggTopNDevice,
    pub(super) lead_key: bool,
    pub(super) lead_flags: u32,
    pub pcx: *mut HostMemCtx,
    pub metadata: usize,
    pub px: *const sift_abi::HostPendingIndex,
    pub current: TopPart,
    pub part_page: u32,
    pub partition_page: u32,
    pub granules: u32,
    pub n_eval_leaves: c_int,
    pub nleaves: c_int,
    pub leaves: [c_int;
        SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + 2 * SIFT_KEY_ORDER_MAX + SIFT_TOURN_MAX_KEYS],
}
