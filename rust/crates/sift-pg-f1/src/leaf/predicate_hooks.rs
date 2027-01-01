use crate::abi::ws::{SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC};
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::leaf::pg;
use crate::leaf::reader_vtables::SiftF1ReaderOpsC;
use core::ffi::{c_int, c_void};
use sift_abi::bits::RowMask;
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
sift_pg_base::pg_try_res_fns! {
    pub(crate) rd_begin_try(rd: &SiftF1ReaderOpsC, src: *mut u8, sb_lo: u32, sb_hi: u32, prune: *const SiftSrcPruneC, nprune: c_int) -> () => (rd.begin)(src.cast(), sb_lo, sb_hi, prune, nprune);
    pub(crate) rd_filter_types_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, types: u32, bits: &mut RowMask<'_>, known: *mut bool) -> () => { (rd.filter_types)(src.cast(), unit, leaf, types, bits.as_mut_ptr(), known); };
    pub(crate) rd_open_try(rd: &SiftF1ReaderOpsC, heap: *mut HostRel, index: *mut HostRel, snap: *mut sift_abi::HostSnap, cx: *mut HostMemCtx, view: *const c_void) -> *mut c_void => (rd.open)(heap, index, snap, cx, view);
    pub(crate) rd_close_try(rd: &SiftF1ReaderOpsC, src: *mut u8) -> () => (rd.close)(src.cast());
    pub(crate) rd_next_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *mut SiftSrcUnitC) -> bool => (rd.next)(src.cast(), unit);
    pub(crate) rd_zone_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, z: *mut SiftSrcZoneC) -> () => { if let Some(zone) = rd.zone { zone(src.cast(), unit, leaf, z); } };
    pub(crate) rd_layout_try(rd: &SiftF1ReaderOpsC, rel: *mut HostRel) -> *const SiftSrcLayoutC => (rd.layout)(rel).cast_const();
    pub(crate) rd_stats_try(rd: &SiftF1ReaderOpsC, rel: *mut HostRel, st_out: *mut SiftSrcStatsC) -> () => (rd.stats)(rel, st_out);
    pub(crate) rd_split_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC) -> () => { if let Some(split) = rd.split { split(src.cast(), unit); } };
    pub(crate) rd_vet_needed_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC) -> bool => (rd.vet_needed)(src.cast(), unit);
    pub(crate) rd_read_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, leaf: c_int, vec: *mut SiftSrcVecC) -> () => (rd.read)(src.cast(), unit, leaf, vec);
    pub(crate) rd_tids_try(rd: &SiftF1ReaderOpsC, src: *mut u8, unit: *const SiftSrcUnitC, ords: *const u32, n: c_int, tids: *mut CItemPointerData) -> () => (rd.tids)(src.cast(), unit, ords, n, tids);
}
pub(crate) fn collation_is_det_try(collid: u32) -> Result<bool, sift_host::SiftError> {
    let c = pg::get_collation_isdeterministic(u64::from(collid))?;
    Ok(c != 0)
}
pub(crate) use crate::leaf::expression_hooks::*;
