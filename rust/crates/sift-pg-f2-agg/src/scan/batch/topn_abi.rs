//! C-ABI layout mirrors for Format 2 Top-N tournament sources (`topn.rs`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::format::SIFT_KEY_ORDER_MAX;

use super::bridge::{
    CF2AggCtx, CF2AggPart, CF2Src, CSiftAggSkipStats, SIFT_AGG_MAX_BOUNDS, SIFT_AGG_MAX_COLS,
    SIFT_AGG_MAX_MASKS,
};
use sift_pg_agg_exec::compat::r3_aex_ffi::win_plan_ffi::CSiftTopNWinRow;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftZone;

pub(super) const SIFT_TOURN_MAX_KEYS: usize = 4;

/// C-ABI mirror of `SiftTournKey` (`src/agg/topn/tourn.h`, 2 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct CSiftTournKey {
    pub desc: bool,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftTopNSchedTok` (`src/agg/topn/tourn.h`, 32 bytes).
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

/// C-ABI mirror of `SiftTournOps` (`src/agg/topn/tourn.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftTournOps {
    pub expand: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
    pub frontier_next: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
    pub scan: unsafe extern "C" fn(*mut c_void, *mut c_void, *const CSiftTopNSchedTok),
}

/// C-ABI mirror of `SiftTournStats` (`src/agg/topn/tourn.h`, 144 bytes).
#[repr(C)]
pub(super) struct CSiftTournStats {
    pub _head: [u8; 40],
    pub source_bytes: usize,
    pub source_live: usize,
    pub _tie: usize,
    pub unsorted_granules: u64,
    pub key_rows: u64,
    pub simd_pruned_rows: u64,
    pub secondary_rows_decoded: u64,
    pub _tail: [u8; 48],
}

/// C-ABI mirror of `SiftGpuCand` (`src/agg/gpu/scan.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftGpuCand {
    pub key: i64,
    pub isnull: bool,
    pub part_id: u32,
    pub part_gen: u64,
    pub granule: u32,
    pub row: u32,
}

/// C-ABI mirror of `SiftAggTopNDevice` (`src/agg/topn/topn.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftAggTopNDevice {
    pub cand: *const CSiftGpuCand,
    pub ncand: u32,
    pub skip: *const u64,
    pub nskip: c_int,
}

/// C-ABI mirror of `SiftAggTopNSpec` (`src/agg/topn/topn.h`, 320 bytes).
#[repr(C, align(8))]
#[derive(Copy, Clone)]
#[allow(missing_debug_implementations)]
pub struct CSiftAggTopNSpec {
    pub indexoid: u32,
    pub is_table: bool,
    pub rti: u32,
    pub nkeys: c_int,
    pub key: [CSiftAggCol; SIFT_TOURN_MAX_KEYS],
    pub(super) order: [CSiftTournKey; SIFT_TOURN_MAX_KEYS],
    pub(super) _mid: [u8; 96],
    pub(super) with_ties: bool,
    pub(super) _tail: [u8; 23],
}

/// C-ABI mirror of `SiftAggTopNSource` (`src/agg/topn/topn.h`, 96 bytes).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftAggTopNSource {
    pub(super) ops: CSiftTournOps,
    pub(super) src: *mut c_void,
    pub(super) device: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggTopNDevice)>,
    pub(super) seed: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub(super) fetch: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftTopNWinRow,
            *const i16,
            c_int,
            *mut u64,
            *mut bool,
        ) -> bool,
    >,
    pub(super) close: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(super) fetches: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub(super) skips: *const CSiftAggSkipStats,
    pub(super) skipped: u64,
    pub(super) unsorted_f2: bool,
    pub(super) global_order: bool,
}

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
    pub boundz: [*mut SiftZone; SIFT_AGG_MAX_BOUNDS],
    pub r#match: u32,
}

#[repr(C)]
pub(super) struct TopSrc {
    pub cx: *mut c_void,
    pub gcx: *mut c_void,
    pub c: *mut CF2AggCtx,
    pub ev: *mut CF2Src,
    pub spec: CSiftAggTopNSpec,
    pub key_leaf: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_slot: [c_int; SIFT_TOURN_MAX_KEYS],
    pub time_not_null: [bool; SIFT_TOURN_MAX_KEYS],
    pub(super) dev: CSiftAggTopNDevice,
    pub(super) lead_key: bool,
    pub(super) lead_flags: u32,
    pub pcx: *mut c_void,
    pub metadata: usize,
    pub px: *const c_void,
    pub current: TopPart,
    pub part_page: u32,
    pub partition_page: u32,
    pub granules: u32,
    pub n_eval_leaves: c_int,
    pub nleaves: c_int,
    pub leaves: [c_int;
        SIFT_AGG_MAX_COLS + SIFT_AGG_MAX_MASKS + 2 * SIFT_KEY_ORDER_MAX + SIFT_TOURN_MAX_KEYS],
}
