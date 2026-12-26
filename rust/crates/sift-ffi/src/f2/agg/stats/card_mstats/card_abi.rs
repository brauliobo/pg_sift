//! C-ABI layout mirrors for Format 2 cardinality statistics (`card.rs`).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::ffi::CSiftCardZone;

use super::{CSiftCardJoint, SIFT_CARD_JOINT_MAX};
use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::agg_plan_ffi::cost::SiftCardStatsView;
use crate::f2::agg::consts::SIFT_AGG_CARD_PARTS;
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2e_f2agg_ffi::card_shm::CCardShmKey;
use crate::f2e_f2agg_ffi::colstat::CRelFileLocator;

/// C-ABI mirror of `CardRel` (`src/col/f2/agg/card_int.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CCardRel {
    pub ncols: c_int,
    pub timed: bool,
    pub schema_hash: u32,
    pub store: *const c_void,
}

/// C-ABI mirror of `F2CardPart` (`src/col/f2/agg/card_int.h`, 352 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CF2CardPart {
    pub d: CSiftPartDesc,
    pub part_id: u64,
    pub rows: u64,
    pub ng: u32,
    pub gnrows: *mut u32,
    pub phys: *mut i16,
}

/// C-ABI mirror of `F2CardView` (`src/col/f2/agg/card_int.h`, 6040 bytes).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CF2CardView {
    pub view: SiftCardStatsView,
    pub cx: *mut c_void,
    pub relid: u32,
    pub is_table: bool,
    pub all_parts: bool,
    pub needs_chosen: bool,
    pub has_shm_key: bool,
    pub sample_stale: bool,
    pub nchosen: u32,
    pub granules: u32,
    pub stride: u32,
    pub live: u64,
    pub represented_rows: u64,
    pub col_loaded: *mut u8,
    pub col_zones: *mut *const CSiftCardZone,
    pub shm_key: CCardShmKey,
    pub joints: [CSiftCardJoint; SIFT_CARD_JOINT_MAX],
    pub(super) chosen: [CF2CardPart; SIFT_AGG_CARD_PARTS],
}

/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/cache.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanPartList {
    pub part_id: u64,
    pub manifest_gen: u64,
    pub nparts: c_int,
    pub parts: *mut CSiftPartDesc,
}

/// C-ABI mirror of `SiftPlanSnapshot` prefix/fields (`src/col/f2/cache.h`, 608 bytes).
#[repr(C)]
#[allow(missing_debug_implementations)]
pub struct CSiftPlanSnapshot {
    pub locator: CRelFileLocator,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub tail_appends: u64,
    pub _tail_stats: [u8; 20],
    pub npartitions: c_int,
    pub partitions: *mut CSiftPartitionEntry,
    pub partlists: *mut CSiftPlanPartList,
    pub tails: *mut c_void,
    pub _mid: [u8; 392],
    pub checked_plan: u64,
    pub _tail: [u8; 96],
}

/// C-ABI mirror of `SiftVariantExcSummary` (`src/col/f2/part/format.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CSiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub(super) _pad: u16,
    pub n_entries: u32,
    pub(super) _pad2: u32,
}

const _: () = {
    assert!(size_of::<CCardRel>() == 24);
    assert!(size_of::<CF2CardPart>() == 352);
    assert!(size_of::<CF2CardView>() == 6040);
    assert!(offset_of!(CF2CardView, cx) == 136);
    assert!(offset_of!(CF2CardView, nchosen) == 156);
    assert!(offset_of!(CF2CardView, col_loaded) == 184);
    assert!(offset_of!(CF2CardView, shm_key) == 200);
    assert!(offset_of!(CF2CardView, joints) == 280);
    assert!(offset_of!(CF2CardView, chosen) == 408);
    assert!(size_of::<CSiftPlanPartList>() == 32);
    assert!(size_of::<CSiftPlanSnapshot>() == 608);
    assert!(offset_of!(CSiftPlanSnapshot, npartitions) == 84);
    assert!(offset_of!(CSiftPlanSnapshot, partitions) == 88);
    assert!(offset_of!(CSiftPlanSnapshot, partlists) == 96);
    assert!(offset_of!(CSiftPlanSnapshot, tails) == 104);
    assert!(offset_of!(CSiftPlanSnapshot, checked_plan) == 504);
    assert!(size_of::<CSiftVariantExcSummary>() == 16);
};
