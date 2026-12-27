pub(crate) use crate::common::sift_f2agg_mcxt_create;
pub use crate::consts::{SIFT_CD_ATT_TID_REMAP, SIFT_PAR_PART_L0_SLAB};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
pub use sift_pg_f2_storage::consts::RELKIND_INDEX;
use sift_pg_f2_storage::manifest::col_delta_overlay::{
    CSiftColDeltaGranMap, CSiftColDeltaPatchIter,
};
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
pub use sift_pg_f2_storage::storage::abi::consts::{SIFT_CHUNK_HAS_OVERFLOW, SIFT_COL_TID_IDX};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
const CD_MAP_LAYERS: usize = 4;
/// Verified C-ABI mirror of `F2AggGran` (`col/f2/agg/ffi.h`, 32 bytes).
pub use crate::scan::batch::bridge::CF2AggGran;
/// Verified C-ABI mirror of `SiftPlanPartList` (`col/f2/cache.h`, 32 bytes).
pub use sift_pg_base::abi::sift_types::SiftPlanPartList as CSiftPlanPartList;
pub use sift_pg_f2_storage::host::CF2Batch;
pub use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftLazyGranule;
/// Verified C-ABI mirror of `F2AggGranState` (`col/f2/agg/ffi.h`, 224 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2AggGranState {
    pub p: *const c_void,
    pub g: u32,
    pub _pad0: u32,
    pub lg: CSiftLazyGranule,
    pub v: [u8; 64],
    pub gm: *const CSiftColDeltaGranMap,
    pub gran: CF2AggGran,
}
pub use sift_abi::ffi::CSiftTidIndexEntry;
/// Prefix of `SiftPendDelIndex` (`col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPendDelIndexPrefix {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *mut u64,
}
pub use sift_pg_f2_storage::storage::store::types_scan::CSiftStoreScanOpts;
const _: () = {
    assert!(size_of::<CSiftLazyGranule>() == 104);
    assert!(size_of::<CF2Batch>() == 88);
    assert!(size_of::<CSiftPlanPartList>() == 32);
    assert!(size_of::<CF2AggGran>() == 32);
    assert!(size_of::<CF2AggGranState>() == 224);
    assert!(size_of::<CSiftTidIndexEntry>() == 24);
    assert!(size_of::<CSiftStoreScanOpts>() == 280);
};
pub const OFF_PLAN_MVER: usize = 16;
pub const OFF_PLAN_NPARTITIONS: usize = 84;
pub const OFF_PLAN_PARTITIONS: usize = 88;
pub use crate::consts::OFF_PLAN_PARTLISTS;
pub const OFF_PLAN_TAILS: usize = 104;
pub const OFF_GV_HDR: usize = 16;
pub const OFF_GHDR_NCHUNKS: usize = 6;
pub const OFF_GHDR_CHUNKS: usize = 16;
pub const CHUNK_REF_SIZE: usize = 16;
pub const OFF_CREF_FLAGS: usize = 10;
#[inline]
pub unsafe fn rd_off<T: Copy>(base: *const impl Sized, off: usize) -> T {
    unsafe { ptr::read(base.byte_add(off).cast::<T>()) }
}
#[inline]
pub unsafe fn wr_off<T>(base: *mut impl Sized, off: usize, val: T) {
    unsafe { ptr::write(base.byte_add(off).cast::<T>(), val) }
}
pub(crate) use sift_pg_f2_storage::manifest::col_delta::cd_att_bit;
#[inline]
pub unsafe fn cdi_gran_remaps(gm: *const CSiftColDeltaGranMap) -> bool {
    !gm.is_null() && (unsafe { (*gm).attnum_bloom } & cd_att_bit(SIFT_CD_ATT_TID_REMAP)) != 0
}
#[inline]
pub const fn dvd_part_takes(d: &CSiftPartDesc) -> bool {
    d.dv_blk != u32::MAX && (d.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0 && d.ndead > 0
}
#[inline]
pub unsafe fn pdel_may_hit(
    px: *const sift_abi::HostPendingIndex,
    ix: *const CSiftTidIndexEntry,
) -> bool {
    let (p, e) = unsafe { (&*px.cast::<CSiftPendDelIndexPrefix>(), &*ix) };
    e.tid_max >= p.tid_min && e.tid_min <= p.tid_max && (e.blk_bloom & p.blk_bloom) != 0
}
#[inline]
pub unsafe fn cd_patch_next(it: &mut CSiftColDeltaPatchIter) -> *const CSiftColDeltaPatch {
    while it.n > 0 {
        let i = (it.n - 1) as usize;
        if it.at[i] < it.end[i] {
            let p = it.at[i];
            it.at[i] = unsafe { p.add(1) };
            return p;
        }
        it.n -= 1;
    }
    ptr::null()
}
#[inline]
pub const fn cd_patch_iter_empty() -> CSiftColDeltaPatchIter {
    CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); CD_MAP_LAYERS],
        end: [ptr::null(); CD_MAP_LAYERS],
    }
}
pub use sift_pg_f2_storage::storage::granule::enc::sift_key_row_present as key_row_present;
pub(crate) const _PG_LEAF_OK: SiftStatus = SiftStatus::Ok;
pub use crate::leaf::scan_api::*;
