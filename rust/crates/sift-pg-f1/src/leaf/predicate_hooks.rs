use crate::abi::ws::{SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC};
use crate::core::src_zone::SiftSrcPruneC;
use crate::core::store_card::{SiftSrcLayoutC, SiftSrcStatsC};
use crate::leaf::pg;
use crate::store_run::F1Reader;
use core::ffi::c_int;
use sift_abi::bits::RowMask;
pub(crate) use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
};
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::pg::borrow::PgRef;
fn opaque(src: PgRef<'_, u8>) -> PgRef<'_, core::ffi::c_void> {
    // SAFETY: `src` is a non-null `PgRef`.
    unsafe { PgRef::from_non_null(core::ptr::NonNull::new_unchecked(src.as_ptr().cast())) }
}
sift_pg_base::pg_try_res_fns! {
    pub(crate) rd_begin_try(rd: F1Reader, src: PgRef<'_, u8>, sb_lo: u32, sb_hi: u32, prune: &[SiftSrcPruneC]) -> () => (rd.ops().begin)(opaque(src), sb_lo, sb_hi, if prune.is_empty() { None } else { PgRef::from_raw(prune.as_ptr()) }, prune.len() as c_int);
    pub(crate) rd_filter_types_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC, leaf: c_int, types: u32, bits: &mut RowMask<'_>, known: &mut bool) -> () => { (rd.ops().filter_types)(opaque(src), unit, leaf, types, PgRef::from_raw(bits.as_mut_ptr()), known); };
    pub(crate) rd_close_try(rd: F1Reader, src: PgRef<'_, u8>) -> () => (rd.ops().close)(opaque(src));
    pub(crate) rd_next_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &mut SiftSrcUnitC) -> bool => (rd.ops().next)(opaque(src), unit);
    pub(crate) rd_zone_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC, leaf: c_int, z: &mut SiftSrcZoneC) -> () => { if let Some(zone) = rd.ops().zone { zone(opaque(src), unit, leaf, z); } };
    pub(crate) rd_split_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC) -> () => { if let Some(split) = rd.ops().split { split(opaque(src), unit); } };
    pub(crate) rd_vet_needed_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC) -> bool => (rd.ops().vet_needed)(opaque(src), unit);
    pub(crate) rd_read_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC, leaf: c_int, vec: &mut SiftSrcVecC) -> () => (rd.ops().read)(opaque(src), unit, leaf, vec);
    pub(crate) rd_tids_try(rd: F1Reader, src: PgRef<'_, u8>, unit: &SiftSrcUnitC, ords: &[u32], tids: &mut [CItemPointerData]) -> () => (rd.ops().tids)(opaque(src), unit, PgRef::from_raw(ords.as_ptr()), ords.len() as c_int, PgRef::from_raw(tids[..ords.len()].as_mut_ptr()));
}
pub(crate) fn rd_layout_try(
    rd: F1Reader,
    rel: &HostRel,
) -> Result<sift_pg_base::pg::borrow::PgRef<'_, SiftSrcLayoutC>, sift_host::SiftError> {
    match rd {
        F1Reader::Table => crate::dml::reader_exec::table_layout(rel),
        F1Reader::Index => crate::reader::meta::f1_idx_layout_impl(rel),
    }
}
pub(crate) fn rd_stats_try<'a>(
    rd: F1Reader,
    rel: &HostRel,
    out: &'a mut core::mem::MaybeUninit<SiftSrcStatsC>,
) -> Result<&'a SiftSrcStatsC, sift_host::SiftError> {
    match rd {
        F1Reader::Table => crate::dml::reader_io::table_stats(rel, out),
        F1Reader::Index => crate::reader::meta::f1_idx_stats_impl(rel, out),
    }
}
pub(crate) fn rd_idx_open_try<'a>(
    heap: &HostRel,
    index: &HostRel,
    snap: &sift_abi::HostSnap,
    cx: &'a HostMemCtx,
    view: Option<PgRef<'_, crate::scan::view_mem::ColViewHdrC>>,
) -> Result<PgRef<'a, u8>, sift_host::SiftError> {
    unsafe {
        let src = crate::reader::f1_idx_open_keys_impl(heap, index, Some(snap), cx, view, None)?;
        PgRef::from_raw(core::ptr::from_mut(src).cast())
            .ok_or_else(|| sift_host::SiftError::invariant("an index reader open returned no source"))
    }
}
pub(crate) fn rd_tbl_open_try<'a>(
    heap: &HostRel,
    snap: &sift_abi::HostSnap,
    cx: &'a HostMemCtx,
    view: Option<PgRef<'_, crate::dml::reader_exec::TblViewHdr>>,
) -> Result<PgRef<'a, u8>, sift_host::SiftError> {
    unsafe {
        let reader = crate::dml::reader_exec::open_reader(heap, snap, cx, view)?;
        PgRef::from_raw(core::ptr::from_mut(reader).cast())
            .ok_or_else(|| sift_host::SiftError::invariant("a table reader open returned no source"))
    }
}
pub(crate) fn collation_is_det_try(collid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::get_collation_isdeterministic(u64::from(collid))? };
    Ok(c != 0)
}
pub(crate) use crate::leaf::expression_hooks::*;
