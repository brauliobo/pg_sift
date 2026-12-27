//! C-ABI layout mirrors for Format 2 cardinality statistics (`card.rs`).

use core::ffi::c_int;
use core::mem::{offset_of, size_of};
use sift_abi::HostMemCtx;

use sift_abi::ffi::CSiftCardZone;

use super::{CSiftCardJoint, SIFT_CARD_JOINT_MAX};
use crate::consts::SIFT_AGG_CARD_PARTS;
use crate::stats::card_shm::CCardShmKey;
use sift_pg_agg_exec::f2_proj::CSiftPartDesc;
use sift_pg_agg_plan::plan::cost::model::SiftCardStatsView;

/// C-ABI mirror of `CardRel` (`src/col/f2/agg/card_int.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CCardRel {
    pub ncols: c_int,
    pub timed: bool,
    pub schema_hash: u32,
    pub store: *const sift_pg_table::types::CSiftF2Store,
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
    pub cx: *mut HostMemCtx,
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

/// C-ABI mirror of `SiftPlanPartList` (`src/col/f2/meta.h`, 32 bytes).
pub use sift_pg_base::abi::sift_types::SiftPlanPartList as CSiftPlanPartList;

pub use sift_pg_f2_storage::storage::root::cache::CSiftPlanSnapshot;

/// C-ABI mirror of `SiftVariantExcSummary` (`src/col/f2/part/format.h`, 16 bytes).
pub(super) use sift_pg_f2_storage::manifest::col_delta_idx::CSiftVariantExcSummary;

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
